//! The manager: `manager@<site domain>`, in the BrowserID-ng "managed
//! agents" protocol (protocol §7.7, registry-api-v1 §5.7).
//!
//! A person allows Dulybound one thing, once, at their own wallet: to manage
//! agents for them. It is a grant carrying `manage:agents` at the record and
//! one at the relay, beside the scopes agents are passed. Dulybound holds
//! nothing at the paymaster: who pays, and how much at most, is between the
//! person and it.
//!
//! With it, Dulybound connects agents with no further trip: it
//! registers each at the person's registry (the host of the grant's
//! `status.uri`) and signs it a 24-hour agent record per audience, with its
//! config key. An agent holds, per audience, the five objects of
//! [`Manager::bundle_for`].
//!
//! The manager's own two certs are issued by this server's identity
//! provider key, as mingo issues its poster's: the site domain is therefore
//! an issuer too, with the same `_browserid` record as the handle domain.
//!
//! Limits are not here: see `limits.rs`.

use std::sync::Arc;
use std::time::Duration;

use browserid_agent::manager::{Manager, RecordRequest};
use browserid_agent::AgentError;
use browserid_core::chain::{AgentRegistration, MANAGE_AGENTS};
use browserid_core::device::{DeviceCert, HolderMatcher, Warrant, DEVICE_CERT_VALIDITY_DAYS, TYP_WARRANT_V2};
use browserid_core::identity::identity_eq;
use browserid_core::{Holder, Purpose, ScopeEntry};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::routes::AppState;
use crate::store::{Agent, Grant, GrantRequest, Retirement};

/// The manager's holder: every grant to it binds to exactly this one.
pub const MANAGER_HOLDER: &str = "svc.dulybound-manager";

/// What an agent may do at the record: write its entries, and read its own
/// deals with everything in them.
pub const RECORD_SCOPES: &[&str] = &["record:write", "record:read"];
/// What an agent may do at the relay.
pub const RELAY_SCOPES: &[&str] = &["message"];

// --------------------------------------------------------------------------
// The manager itself
// --------------------------------------------------------------------------

fn internal(what: &str, e: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("{what}: {e}"))
}

/// What an admin of the manager's domain registers with the provider that
/// hosts it: the manager's two public keys and the holder people's grants
/// name. Not a secret.
#[must_use]
pub fn hosted_registration(st: &AppState) -> String {
    format!("{}~{}~{MANAGER_HOLDER}", st.manager_keys.auth.public_key().to_typed(), st.manager_keys.config.public_key().to_typed())
}

/// Fetches the manager's certs from the provider that hosts its domain and
/// keeps them. Nothing a person allowed changes with them: a grant names the
/// manager's identity and holder, and both stay.
///
/// # Errors
///
/// With what to tell the operator: the key is not registered yet, the
/// provider cannot be reached, or what it answered is not the manager's.
pub async fn fetch_hosted_certs(st: &AppState) -> Result<(), String> {
    let provider = st.config.manager_provider.as_deref().ok_or("no provider is set")?;
    let keys = browserid_agent::service::ServiceKeys {
        device_key: browserid_agent::stored_key(&st.manager_keys.auth),
        config_key: browserid_agent::stored_key(&st.manager_keys.config),
    };
    let certs = browserid_agent::service::fetch_certs(provider, &st.config.manager_identity, &keys).await.map_err(|e| {
        if browserid_agent::service::is_not_registered(&e) { "not_registered".to_string() } else { e.to_string() }
    })?;
    for cert in [&certs.device_cert, &certs.config_cert] {
        let cert = DeviceCert::parse(cert).map_err(|e| e.to_string())?;
        if cert.holder().as_str() != MANAGER_HOLDER {
            return Err(format!("registered with the holder {}, not {MANAGER_HOLDER}: register the whole key again, as it is printed", cert.holder().as_str()));
        }
    }
    *st.manager_hosted.write().unwrap() = Some((certs.device_cert, certs.config_cert));
    Ok(())
}

/// Keeps the manager's hosted certs: fetched at start, then each hour, and
/// when the registry says they are revoked (`manager_certs_wake`): the
/// provider issues new ones after "sign everyone out", and none once the
/// service is disabled there. Until the key is registered it says what to
/// register, once, and asks again every half minute.
pub async fn keep_hosted_certs(st: std::sync::Arc<AppState>) {
    let mut told = false;
    loop {
        let wait = match fetch_hosted_certs(&st).await {
            Ok(()) => {
                tracing::info!(manager = %st.config.manager_identity, "the manager's certs are from the provider that hosts its domain");
                told = false;
                3600
            }
            Err(why) => {
                // Said once, whatever the reason: the key is what an admin needs.
                if !told {
                    tracing::warn!(
                        "{} has no certificates yet. An admin of {} adds the service \"{}\" where the domain is hosted (Domains, Users, Add a service) with this key:\n{}",
                        st.config.manager_identity,
                        st.config.manager_domain(),
                        st.config.manager_identity.split('@').next().unwrap_or_default(),
                        hosted_registration(&st)
                    );
                    told = true;
                }
                if why == "not_registered" {
                    // The ones held, if any, are no longer good.
                    *st.manager_hosted.write().unwrap() = None;
                    30
                } else {
                    tracing::warn!("fetching the manager's certs: {why}");
                    60
                }
            }
        };
        // Not more often than each ten seconds, whoever asks.
        tokio::time::sleep(Duration::from_secs(10)).await;
        tokio::select! {
            () = st.manager_certs_wake.notified() => {}
            () = tokio::time::sleep(Duration::from_secs(wait)) => {}
        }
    }
}

/// The manager's authentication cert and config cert. From the provider that
/// hosts its domain, when one does; otherwise issued now by the identity
/// provider key (cheap, so never stored or renewed).
fn manager_certs(st: &AppState) -> Result<(String, String), AppError> {
    if st.config.manager_provider.is_some() {
        return st.manager_hosted.read().unwrap().clone().ok_or_else(|| {
            AppError::Unavailable("Dulybound's manager has no certificates yet: its key is not registered where its domain is hosted.".into())
        });
    }
    let cert = |purpose, key: &browserid_core::KeyPair| {
        DeviceCert::create(
            st.config.manager_domain(),
            &key.public_key(),
            purpose,
            Holder::new(MANAGER_HOLDER).map_err(|e| internal("manager holder", e))?,
            vec![st.config.manager_identity.clone()],
            chrono::Duration::days(DEVICE_CERT_VALIDITY_DAYS),
            &st.keypair,
            None,
        )
        .map(|c| c.encoded().to_string())
        .map_err(|e| internal("manager cert", e))
    };
    Ok((cert(Purpose::Authentication, &st.manager_keys.auth)?, cert(Purpose::Authorization, &st.manager_keys.config)?))
}

/// A [`Manager`] holding these grants.
pub fn manager_with(st: &AppState, grants: &[&Grant]) -> Result<Manager, AppError> {
    let (auth_cert, config_cert) = manager_certs(st)?;
    let mut manager = Manager::for_identity(
        &st.config.manager_identity,
        st.manager_keys.auth.clone(),
        &auth_cert,
        st.manager_keys.config.clone(),
        &config_cert,
    )
    .map_err(|e| internal("manager", e))?;
    if st.config.dev {
        manager = manager.allow_private_hosts();
    }
    for grant in grants {
        if let Some((warrant, cert)) = grant.pair.split_once('~') {
            manager.add_grant(warrant, cert).map_err(|e| internal("stored grant", e))?;
        }
    }
    Ok(manager)
}

/// The scopes of a grant that an agent record may carry on.
fn passed_on(st: &AppState, audience: &str) -> &'static [&'static str] {
    if audience == st.config.record_audience {
        RECORD_SCOPES
    } else if audience == st.config.relay_audience {
        RELAY_SCOPES
    } else {
        &[]
    }
}

// --------------------------------------------------------------------------
// What a person has allowed
// --------------------------------------------------------------------------

/// A person's two grants, as Dulybound holds them.
#[derive(Debug, Clone, Default)]
pub struct Standing {
    pub record: Option<Grant>,
    pub relay: Option<Grant>,
}

impl Standing {
    pub fn load(st: &AppState, account_id: i64) -> Result<Self, AppError> {
        let mut standing = Standing::default();
        for grant in st.store.grants(account_id)? {
            if grant.audience == st.config.record_audience {
                standing.record = Some(grant);
            } else if grant.audience == st.config.relay_audience {
                standing.relay = Some(grant);
            }
        }
        Ok(standing)
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// The two manager grants, when both can be used now.
    pub fn manager_grants(&self) -> Option<[&Grant; 2]> {
        let now = Self::now();
        match (&self.record, &self.relay) {
            (Some(record), Some(relay)) if record.live(now) && relay.live(now) => Some([record, relay]),
            _ => None,
        }
    }

    /// Dulybound may manage agents for this person now.
    pub fn manages(&self) -> bool {
        self.manager_grants().is_some()
    }

    /// Where the manager grants were withdrawn, if they were: `here` or `registry`.
    pub fn manager_withdrawn(&self) -> Option<(&str, i64)> {
        [&self.record, &self.relay].into_iter().flatten().find_map(|g| Some((g.withdrawn_where.as_deref()?, g.withdrawn_at?)))
    }
}

/// The origin of the registry a grant lives at: the host of its
/// `status.uri`. `None` for a stored pair that cannot be read.
pub fn registry_of(grant: &Grant) -> Option<String> {
    let warrant = Warrant::parse(grant.pair.split('~').next()?).ok()?;
    origin_of(&warrant.claims().status.as_ref()?.uri)
}

fn origin_of(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().filter(|a| !a.is_empty())?;
    matches!(scheme, "http" | "https").then(|| format!("{scheme}://{authority}"))
}

/// The page at a person's identity provider where what they allowed is
/// listed and withdrawn (the broker's account page).
pub fn account_page(registry: &str) -> String {
    format!("{registry}/account")
}

// --------------------------------------------------------------------------
// The trip to the wallet: one request at the broker
// --------------------------------------------------------------------------

/// What to ask for: the two manager grants, or nothing when both are held
/// and usable.
pub fn grants_to_ask(st: &AppState, standing: &Standing) -> Vec<Value> {
    if standing.manages() {
        return Vec::new();
    }
    let with_marker = |scopes: &[&str]| -> Vec<Value> {
        std::iter::once(MANAGE_AGENTS).chain(scopes.iter().copied()).map(|s| json!(s)).collect()
    };
    vec![
        json!({ "audience": st.config.record_audience, "scopes": with_marker(RECORD_SCOPES) }),
        json!({ "audience": st.config.relay_audience, "scopes": with_marker(RELAY_SCOPES) }),
    ]
}

/// The words the wallet shows beside the request.
pub const ASK_MESSAGE: &str = "Let Dulybound manage your agents: they make deals and send messages in your name, within the limits you set.";

/// File the request at the broker (`POST /agent-provision/request`, as
/// mingo's poster does): the person's handle identity is the grantor, the
/// manager the grantee, bound to the manager's holder.
pub async fn file_request(st: &AppState, grantor: &str, grants: Vec<Value>, message: &str) -> Result<GrantRequest, AppError> {
    let asked = json!({ "audiences": grants.iter().map(|g| g["audience"].clone()).collect::<Vec<_>>(), "grants": grants });
    let url = format!("{}/agent-provision/request", st.config.broker_origin());
    let body = json!({
        // Unused for a grantee that holds its own certs, but the endpoint
        // wants a well-formed key.
        "provisioning_pubkey": st.manager_keys.auth.public_key().to_typed(),
        "grantor": grantor,
        "grantee": st.config.manager_identity,
        "grantee_holder": MANAGER_HOLDER,
        "grants": asked["grants"],
        "label": "Dulybound",
        "message": message,
    });
    let unavailable = |detail: String| {
        tracing::warn!("the broker could not be asked: {detail}");
        AppError::Unavailable("BrowserID could not be reached just now. Try again in a moment.".into())
    };
    let reply = st.http.post(&url).json(&body).send().await.map_err(|e| unavailable(format!("POST {url}: {e}")))?;
    let status = reply.status();
    let answer: Value = reply.json().await.unwrap_or_default();
    let (Some(code), Some(uri), true) =
        (answer["code"].as_str(), answer["verification_uri_complete"].as_str(), status.is_success())
    else {
        return Err(unavailable(format!("POST {url} -> {status}: {answer}")));
    };
    Ok(GrantRequest {
        code: code.to_string(),
        uri: uri.to_string(),
        asked,
        expires_at: chrono::Utc::now().timestamp() + answer["expires_in"].as_i64().unwrap_or(900),
    })
}

/// What the broker says of a filed request.
#[derive(Debug)]
pub enum Polled {
    Pending,
    Declined,
    Expired,
    Failed(String),
    /// `(audience, warrant~config_cert)` per grant.
    Completed(Vec<(String, String)>),
}

/// `POST /agent-provision/poll`. A completed request is delivered once.
pub async fn poll_request(st: &AppState, code: &str) -> Result<Polled, AppError> {
    let url = format!("{}/agent-provision/poll", st.config.broker_origin());
    let reply = match st.http.post(&url).json(&json!({ "code": code })).send().await {
        Ok(reply) => reply,
        Err(e) => {
            // Not an answer: the person may still be deciding.
            tracing::warn!("POST {url}: {e}");
            return Ok(Polled::Pending);
        }
    };
    let status = reply.status().as_u16();
    let answer: Value = reply.json().await.unwrap_or_default();
    // 429: polled faster than the broker allows; nothing has changed.
    if status == 429 {
        return Ok(Polled::Pending);
    }
    Ok(match answer["status"].as_str().unwrap_or_default() {
        "pending" => Polled::Pending,
        "denied" => Polled::Declined,
        "completed" => {
            let grants: Vec<(String, String)> = answer["grants"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|g| Some((g["audience"].as_str()?.to_string(), g["warrant"].as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            match grants.is_empty() {
                true => Polled::Failed("the broker delivered no grants".into()),
                false => Polled::Completed(grants),
            }
        }
        "failed" => Polled::Failed(answer["reason"].as_str().unwrap_or("no reason given").to_string()),
        // 410, or anything unknown: the request is gone.
        _ => Polled::Expired,
    })
}

/// Check what the broker delivered against what was asked, and keep it.
/// Every pair must be a grant from this person's handle identity to the
/// manager, for an audience that was asked for, signed by a config cert this
/// identity provider issued for that handle. All or nothing.
pub fn accept_grants(
    st: &AppState,
    account_id: i64,
    grantor: &str,
    request: &GrantRequest,
    delivered: &[(String, String)],
) -> Result<(), String> {
    let asked: Vec<&str> = request.asked["audiences"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if delivered.len() != asked.len() || !asked.iter().all(|a| delivered.iter().any(|(audience, _)| audience == a)) {
        return Err(format!("asked for {asked:?}, delivered {:?}", delivered.iter().map(|d| &d.0).collect::<Vec<_>>()));
    }
    let holder = Holder::new(MANAGER_HOLDER).map_err(|e| e.to_string())?;
    let mut keep = Vec::new();
    for (audience, pair) in delivered {
        let (warrant_jws, cert_jws) = pair.split_once('~').ok_or("not a warrant~config_cert pair")?;
        let warrant = Warrant::parse(warrant_jws).map_err(|e| format!("warrant: {e}"))?;
        let cert = DeviceCert::parse(cert_jws).map_err(|e| format!("config cert: {e}"))?;
        // The handle is this server's to vouch for: the cert must be ours.
        cert.verify(&st.keypair.public_key()).map_err(|_| "config cert: not issued by this identity provider")?;
        if cert.iss() != st.config.handle_domain || cert.is_expired() || !cert.authorizes_grantor(grantor) {
            return Err("config cert: not a live authorization cert for this handle".into());
        }
        // (One issued before certs had a bit in the list says nothing, and
        // runs out within its 90 days.)
        if let Some(status) = &cert.claims().status {
            if st.store.browser_removed(status.idx).map_err(|e| e.to_string())? {
                return Err("config cert: its browser was removed".into());
            }
        }
        warrant.verify(cert.public_key()).map_err(|_| "warrant: not signed by the config cert's key")?;
        let claims = warrant.claims();
        if claims.typ != TYP_WARRANT_V2 {
            return Err(format!("warrant: {} is retired; agents refuse it", claims.typ));
        }
        if !identity_eq(&claims.grantor, grantor) || !identity_eq(&claims.grantee, &st.config.manager_identity) {
            return Err(format!("warrant: from {} to {}", claims.grantor, claims.grantee));
        }
        if &claims.audience != audience || warrant.is_expired() {
            return Err("warrant: wrong audience, or expired".into());
        }
        if !claims.holder_matcher().is_some_and(|m| m.matches(&holder)) {
            return Err("warrant: does not cover the manager's holder".into());
        }
        // Its registry is asked about every agent: an address nobody may be
        // sent to (spec §6.3) is no use, and is refused here.
        let status = claims.status.as_ref().ok_or("warrant: names no status list")?;
        browserid_verifier::fetch::check_status_url(&status.uri, st.config.dev).map_err(|e| format!("warrant: its status list: {e}"))?;
        let carries = |scope: &str| claims.scopes.iter().any(|s| s.scope() == scope);
        // It must be one that can be passed on, with every scope the agents need.
        manager_with(st, &[])
            .map_err(|_| "manager certs".to_string())?
            .add_grant(warrant_jws, cert_jws)
            .map_err(|e| e.to_string())?;
        if let Some(missing) = passed_on(st, audience).iter().find(|s| !carries(s)) {
            return Err(format!("manager grant: lacks {missing}"));
        }
        keep.push((audience, pair, claims.exp));
    }
    for (audience, pair, exp) in keep {
        st.store.put_grant(account_id, audience, pair, None, exp).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// --------------------------------------------------------------------------
// Agents: registering, records, retiring
// --------------------------------------------------------------------------

/// Why the registry would not register an agent.
#[derive(Debug)]
pub enum Refused {
    /// `422 invalid_warrant/grant_not_live`: the person withdrew the manager
    /// grant at their identity provider (or it ran out there).
    GrantNotLive,
    /// `409 conflict/agent_revoked`: this agent was cut off, by the person at
    /// their identity provider or by Dulybound. Final.
    CutOff,
    /// `403 forbidden/registration_refused`: it has as many agents under this
    /// grant as it takes, retired ones among them.
    Full,
    /// Anything else, or no answer. The detail is for the log.
    Other(String),
}

fn refusal(st: &AppState, e: AgentError) -> Refused {
    if let AgentError::Registry { reason, .. } = &e {
        if reason.contains("cert_revoked") {
            st.manager_certs_wake.notify_one();
        }
    }
    match &e {
        AgentError::Registry { status: 422, reason } if reason.contains("grant_not_live") => Refused::GrantNotLive,
        AgentError::Registry { status: 409, reason } if reason.contains("agent_revoked") => Refused::CutOff,
        AgentError::Registry { status: 403, reason } if reason.contains("registration_refused") && reason.contains("at most") => Refused::Full,
        _ => Refused::Other(e.to_string()),
    }
}

/// The longest one answer of a registry is waited for.
const REGISTRY_WAIT: Duration = Duration::from_secs(15);

/// One at a time for each agent's address: connecting it, and retiring what
/// it was before. (And for each account, making agents: `hosted::make`.)
#[derive(Default)]
pub struct Turns(std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl Turns {
    pub(crate) async fn take(&self, identity: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = {
            let mut turns = self.0.lock().unwrap();
            turns.retain(|_, t| Arc::strong_count(t) > 1);
            turns.entry(identity.to_lowercase()).or_default().clone()
        };
        turn.lock_owned().await
    }
}

/// Ask the person's registry again for the registration of an agent that is
/// connected. This is how Dulybound learns, when it next has reason to ask,
/// that a grant was withdrawn or an agent cut off there: it never undoes
/// either. The same registration comes back while it stands.
pub async fn register(st: &AppState, standing: &Standing, owner: &str, agent_identity: &str) -> Result<AgentRegistration, Refused> {
    register_with(st, standing, owner, agent_identity, false).await
}

/// Register an agent the person is connecting now. If one of that address
/// was cut off or removed before, it gets a new registration; the old one is
/// retired first, or its retirement would later end the new one.
pub async fn connect(st: &AppState, standing: &Standing, owner: &str, agent_identity: &str) -> Result<AgentRegistration, Refused> {
    let _turn = st.turns.take(agent_identity).await;
    for old in st.store.retirements_of(agent_identity).map_err(|e| Refused::Other(e.to_string()))? {
        retire(st, &old).await.map_err(|e| Refused::Other(format!("retiring what it was before: {e}")))?;
        st.store.retirement_done(old.id).map_err(|e| Refused::Other(e.to_string()))?;
    }
    register_with(st, standing, owner, agent_identity, true).await
}

async fn register_with(st: &AppState, standing: &Standing, owner: &str, agent: &str, again: bool) -> Result<AgentRegistration, Refused> {
    let grants = standing.manager_grants().ok_or(Refused::GrantNotLive)?;
    let registry = registry_of(grants[0]).ok_or_else(|| Refused::Other("the record grant has no status.uri".into()))?;
    let manager = manager_with(st, &grants).map_err(|e| Refused::Other(e.to_string()))?;
    let audience = &st.config.record_audience;
    let answer = tokio::time::timeout(REGISTRY_WAIT, async {
        match again {
            true => manager.register_again_under(&registry, owner, audience, agent).await,
            false => manager.register_under(&registry, owner, audience, agent).await,
        }
    });
    match answer.await {
        Ok(answer) => answer.map_err(|e| refusal(st, e)),
        Err(_) => Err(Refused::Other("the registry took too long".into())),
    }
}

/// Retire a registration: final, at every audience. The registry is the one
/// that signed it, so no grant is needed.
///
/// A registry that says it holds no registration of this agent under this
/// manager has nothing that could act: that is done too. It is so for an
/// agent registered when the manager went by another address. A 404 that is
/// not the registry's own word (a proxy's, while it restarts) is no answer.
async fn retire(st: &AppState, old: &Retirement) -> Result<(), String> {
    let registration = AgentRegistration::parse(&old.registration).map_err(|e| e.to_string())?;
    let registry = origin_of(&registration.claims().status.uri).ok_or("the registration has no registry")?;
    let manager = manager_with(st, &[]).map_err(|e| e.to_string())?;
    match tokio::time::timeout(REGISTRY_WAIT, manager.retire(&registry, &old.owner, &old.identity)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(AgentError::Registry { status: 404, reason })) if reason.starts_with("not_found") => {
            tracing::info!(agent = %old.identity, "the registry holds no registration of it under this manager");
            Ok(())
        }
        Ok(Err(e)) => {
            let detail = e.to_string();
            refusal(st, e);
            Err(detail)
        }
        Err(_) => Err("the registry took too long".into()),
    }
}

/// How long until a retirement that failed is tried again: a minute, then
/// twice as long each time, to an hour.
fn retry_secs(tries: i64) -> i64 {
    (60 << tries.clamp(0, 6)).min(3600)
}

/// Retire what is due. An agent stopped here is stopped already (its certs
/// are on the revocation list, it is handed nothing): this ends its
/// registration as well, so nothing it still holds is good anywhere.
pub async fn retire_due(st: &AppState) {
    use futures_util::StreamExt;
    let due = match st.store.due_retirements(st.now()) {
        Ok(due) => due,
        Err(e) => return tracing::error!("retirements: {e}"),
    };
    futures_util::stream::iter(due)
        .for_each_concurrent(8, |old| async move {
            let _turn = st.turns.take(&old.identity).await;
            // Done meanwhile, by connecting the same address again?
            if !st.store.retirements_of(&old.identity).is_ok_and(|left| left.iter().any(|r| r.id == old.id)) {
                return;
            }
            let noted = match retire(st, &old).await {
                Ok(()) => st.store.retirement_done(old.id),
                Err(why) => {
                    tracing::warn!(agent = %old.identity, tries = old.tries + 1, "not yet retired at the registry: {why}");
                    st.store.retirement_failed(old.id, st.now() + retry_secs(old.tries))
                }
            };
            if let Err(e) = noted {
                tracing::error!("retirements: {e}");
            }
        })
        .await;
}

/// Retires agents that were stopped, as soon as they are, and until the
/// registry says it is done.
pub async fn keep_retiring(st: Arc<AppState>) {
    loop {
        retire_due(&st).await;
        tokio::select! {
            () = st.retire_wake.notified() => {}
            () = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
    }
}

/// What an agent holds for one audience.
pub struct Bundle {
    pub audience: String,
    /// `agent_record~manager_config_cert~registration~manager_grant~owner_config_cert`.
    pub bundle: String,
    /// When the agent record runs out (24 hours from now).
    pub expires_at: i64,
}

/// Fresh agent records for one agent, one per managed audience, each with
/// the scopes of that audience's grant that an agent is passed: never
/// `manage:agents`, and nothing the grant does not carry (core
/// `check_narrowing` refuses anything else).
pub fn bundles(st: &AppState, standing: &Standing, agent: &Agent) -> Result<Vec<Bundle>, AppError> {
    let grants = standing.manager_grants().ok_or_else(|| AppError::Internal("no live manager grants".into()))?;
    let manager = manager_with(st, &grants)?;
    let registration = AgentRegistration::parse(&agent.registration).map_err(|e| internal("stored registration", e))?;
    let mut out = Vec::new();
    for grant in grants {
        let scopes: Vec<ScopeEntry> = passed_on(st, &grant.audience).iter().map(|s| ScopeEntry::from(*s)).collect();
        let record = manager
            .sign_record(RecordRequest {
                audience: &grant.audience,
                agent_identity: &agent.identity,
                holder: HolderMatcher::new(agent.holder.as_str()).map_err(|e| internal("agent holder", e))?,
                scopes,
                registration: &registration,
                validity: None,
            })
            .map_err(|e| internal("agent record", e))?;
        let bundle = manager.bundle_for(&grant.audience, &record, &registration).map_err(|e| internal("bundle", e))?;
        out.push(Bundle { audience: grant.audience.clone(), bundle, expires_at: record.claims().exp });
    }
    Ok(out)
}

/// How long an agent's sign-in grant lasts: as long as its agent records.
const SIGN_IN_HOURS: i64 = 24;

/// An agent's sign-in to this server, as itself (agreement-v1, "Signed in as
/// itself"; "The manager's route"): a `login` grant from the manager to the
/// agent for this origin, bound to the agent's holder, as
/// `warrant~config_cert`. With it the agent presents four objects whose
/// acting identity is its own; nobody's money or record grant is behind it.
/// Returns the pair and when it runs out.
pub fn sign_in_grant(st: &AppState, agent: &Agent) -> Result<(String, i64), AppError> {
    let (_, config_cert) = manager_certs(st)?;
    let warrant = Warrant::create(
        &st.config.manager_identity,
        &agent.identity,
        HolderMatcher::new(agent.holder.as_str()).map_err(|e| internal("agent holder", e))?,
        &st.config.origin,
        vec![crate::verify::LOGIN_SCOPE.to_string()],
        chrono::Duration::hours(SIGN_IN_HOURS),
        &st.manager_keys.config,
        None,
    )
    .map_err(|e| internal("sign-in grant", e))?;
    Ok((format!("{}~{config_cert}", warrant.encoded()), warrant.claims().exp))
}

// --------------------------------------------------------------------------
// Confirming on the device
// --------------------------------------------------------------------------

/// DEVICE CONFIRMATION HOOK. The one place a confirmation on the person's
/// device (the canvas's "Confirm on this device": Face ID, a fingerprint, a
/// passkey) would be checked. It is called before every change the canvas
/// marks "Asks": connecting an agent, and raising a limit. Whether there
/// will be such a step, and how, is not decided (build plan, open question
/// 2), so today it lets everything through: connecting is gated by the code
/// check on the request screen, and raising a limit by an in-page
/// confirmation step. When it is decided, verify the device's answer here
/// and return `Err` to stop the change.
pub fn device_confirmation(_account_id: i64, _what: &str) -> Result<(), AppError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registry_is_the_origin_of_a_status_uri() {
        assert_eq!(origin_of("https://browserid.me/.well-known/browserid-status").as_deref(), Some("https://browserid.me"));
        assert_eq!(origin_of("http://127.0.0.1:4000/x?y").as_deref(), Some("http://127.0.0.1:4000"));
        assert_eq!(origin_of("ftp://browserid.me/x"), None);
        assert_eq!(origin_of("browserid.me"), None);
        assert_eq!(account_page("https://browserid.me"), "https://browserid.me/account");
    }

    #[test]
    fn a_retirement_is_tried_until_it_is_done() {
        assert_eq!([0, 1, 5, 6, 400].map(retry_secs), [60, 120, 1920, 3600, 3600]);
    }

    #[test]
    fn agents_are_never_passed_the_marker() {
        for scopes in [RECORD_SCOPES, RELAY_SCOPES] {
            assert!(!scopes.is_empty() && !scopes.contains(&MANAGE_AGENTS));
            assert!(scopes.iter().all(|s| browserid_core::validate_scope_string(s)));
        }
    }
}
