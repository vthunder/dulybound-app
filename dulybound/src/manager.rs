//! The manager: `manager@<site domain>`, in the BrowserID-ng "managed
//! agents" protocol (protocol §7.7, registry-api-v1 §5.7).
//!
//! A person allows Dulybound two things, once, at their own wallet:
//!
//!   * to manage agents for them: a grant carrying `manage:agents` at the
//!     record and one at the relay, beside the scopes agents are passed;
//!   * to pay for their deals when the work is done, never more than their
//!     ceiling a month: a plain grant at the paymaster (`pay:charge` with the
//!     ceiling as its cap, `pay:read`, and `pay:fund` where the paymaster
//!     offers test credit; agreement-v2, "The grant"). This one is not
//!     passed on: the manager presents it itself.
//!
//! With the first, Dulybound connects agents with no further trip: it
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

use browserid_agent::manager::{Manager, RecordRequest};
use browserid_agent::AgentError;
use browserid_core::chain::{AgentRegistration, MANAGE_AGENTS};
use browserid_core::device::{AccessCert, AccessPresentation, DeviceCert, HolderMatcher, Warrant, DEVICE_CERT_VALIDITY_DAYS, TYP_WARRANT_V2};
use browserid_core::identity::identity_eq;
use browserid_core::{Assertion, Cap, Holder, KeyPair, Purpose, ScopeEntry, ScopeParams};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::limits;
use crate::routes::AppState;
use crate::store::{Agent, Grant, GrantRequest};

/// The manager's holder: every grant to it binds to exactly this one.
pub const MANAGER_HOLDER: &str = "svc.dulybound-manager";

/// Ask for approvals, place holds, charge on completion (agreement-v2). Its
/// cap is the person's ceiling: a backstop at the paymaster.
pub const PAY_CHARGE: &str = "pay:charge";
/// The account's status: balance, what needs the person, the cap's use.
pub const PAY_READ: &str = "pay:read";
/// Add test credit, on a paymaster that offers it.
pub const PAY_FUND: &str = "pay:fund";
/// The ceiling counts by the calendar month.
pub const CEILING_WINDOW: &str = "P1M";
pub const CURRENCY: &str = "USD";
/// The ceiling the lead-in proposes.
pub const DEFAULT_CEILING_CENTS: u64 = 100_00;

/// What an agent may write to the record, as browserid-pay's SDK asks for it
/// today (`sdk/agreements/src/agreements.mjs`, `CHAIN_SCOPES`; agreement-v1
/// "The grant"), with one difference: the SDK asks for `path:/u/<agent>/**`,
/// its own namespace. An agent record may carry only scope strings its
/// manager grant carries (core `check_narrowing`), and the grant is signed
/// before any agent has a name, so the grant carries `path:/u/**` and so does
/// every agent record. The record's own policy still keeps each writer to
/// its own `/u/<identity>/`.
pub const RECORD_SCOPES: &[&str] = &["action:post", "path:/agreements/**", "path:/u/**", "path:/communities/**"];
/// What an agent may do at the relay (`sdk/agreements-mcp/server.mjs`).
pub const RELAY_SCOPES: &[&str] = &["message"];

// The paymaster's client lives in `paymaster.rs`; these names stay here for
// the code that came before it.
pub use crate::paymaster::{HttpPaymaster, ListingFuture, Paymaster, PaymasterListing};

// --------------------------------------------------------------------------
// The manager itself
// --------------------------------------------------------------------------

fn internal(what: &str, e: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("{what}: {e}"))
}

/// The manager's authentication cert and config cert, issued now by the
/// identity provider key. Cheap, so they are never stored or renewed.
fn manager_certs(st: &AppState) -> Result<(String, String), AppError> {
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

/// A [`Manager`] holding these grants (the ones at the record and the relay;
/// any other is skipped: the paymaster's is not one a manager passes on).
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

/// A person's three grants, as Dulybound holds them.
#[derive(Debug, Clone, Default)]
pub struct Standing {
    pub record: Option<Grant>,
    pub relay: Option<Grant>,
    pub paymaster: Option<Grant>,
}

impl Standing {
    pub fn load(st: &AppState, account_id: i64) -> Result<Self, AppError> {
        let mut standing = Standing::default();
        for grant in st.store.grants(account_id)? {
            if grant.audience == st.config.record_audience {
                standing.record = Some(grant);
            } else if grant.audience == st.config.relay_audience {
                standing.relay = Some(grant);
            } else if grant.audience == st.config.paymaster {
                standing.paymaster = Some(grant);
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

    /// The paymaster grant, when it can be used now. One with the retired
    /// escrow scopes (`pay:setup`, `pay:commit`) cannot: the paymaster
    /// refuses them, and the person is asked again.
    pub fn money(&self) -> Option<&Grant> {
        self.paymaster.as_ref().filter(|g| g.live(Self::now()) && g.carries(PAY_CHARGE))
    }

    /// Dulybound holds a paymaster grant in the retired escrow scopes.
    pub fn money_retired(&self) -> bool {
        self.paymaster.as_ref().is_some_and(|g| g.live(Self::now()) && !g.carries(PAY_CHARGE))
    }

    /// The cap of the grant, in cents, when Dulybound may pay now: the most
    /// the person's ceiling may be without a new trip to the wallet.
    pub fn ceiling(&self) -> Option<u64> {
        self.money().and_then(|g| g.cap.as_ref()).and_then(|c| c["amount"].as_str()).and_then(limits::parse_money)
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

/// What to ask for: the manager grants (unless held and usable), and the
/// paymaster grant with this ceiling. `fund`: the paymaster may offer test
/// credit, so `pay:fund` is asked for too.
pub fn grants_to_ask(st: &AppState, standing: &Standing, ceiling_cents: u64, fund: bool) -> Vec<Value> {
    let with_marker = |scopes: &[&str]| -> Vec<Value> {
        std::iter::once(MANAGE_AGENTS).chain(scopes.iter().copied()).map(|s| json!(s)).collect()
    };
    let mut grants = Vec::new();
    if !standing.manages() {
        grants.push(json!({ "audience": st.config.record_audience, "scopes": with_marker(RECORD_SCOPES) }));
        grants.push(json!({ "audience": st.config.relay_audience, "scopes": with_marker(RELAY_SCOPES) }));
    }
    let mut pay = vec![
        json!({ "scope": PAY_CHARGE, "cap": { "amount": limits::decimal(ceiling_cents), "currency": CURRENCY, "window": CEILING_WINDOW } }),
        json!(PAY_READ),
    ];
    if fund {
        pay.push(json!(PAY_FUND));
    }
    grants.push(json!({ "audience": st.config.paymaster, "scopes": pay }));
    grants
}

/// The words the wallet shows beside the request.
pub fn ask_message(paymaster: &str, ceiling_cents: u64) -> String {
    format!(
        "Let Dulybound manage your agents and pay for your deals through {paymaster} when the work is done, never more than {} a month.",
        limits::dollars(ceiling_cents)
    )
}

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
        AppError::Unavailable("Your identity provider could not be reached just now. Try again in a moment.".into())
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
        let carries = |scope: &str| claims.scopes.iter().any(|s| s.scope() == scope);
        let cap = if audience == &st.config.paymaster {
            // The ceiling is what the wallet signed, not what was typed here.
            let cap = claims.scopes.iter().find(|s| s.scope() == PAY_CHARGE).and_then(|s| s.params()).and_then(|p| p.cap.clone());
            let cap = cap.ok_or("paymaster grant: no ceiling")?;
            if !carries(PAY_READ) || carries(MANAGE_AGENTS) {
                return Err("paymaster grant: not the scopes asked for".into());
            }
            Some(json!({ "amount": cap.amount, "currency": cap.currency, "window": cap.window }))
        } else {
            // A manager grant must be one that can be passed on, with every
            // scope the agents need.
            manager_with(st, &[])
                .map_err(|_| "manager certs".to_string())?
                .add_grant(warrant_jws, cert_jws)
                .map_err(|e| e.to_string())?;
            if let Some(missing) = passed_on(st, audience).iter().find(|s| !carries(s)) {
                return Err(format!("manager grant: lacks {missing}"));
            }
            None
        };
        keep.push((audience, pair, cap, claims.exp));
    }
    for (audience, pair, cap, exp) in keep {
        st.store.put_grant(account_id, audience, pair, cap.as_ref(), exp).map_err(|e| e.to_string())?;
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
    /// Anything else, or no answer. The detail is for the log.
    Other(String),
}

fn refusal(e: AgentError) -> Refused {
    match &e {
        AgentError::Registry { status: 422, reason } if reason.contains("grant_not_live") => Refused::GrantNotLive,
        AgentError::Registry { status: 409, reason } if reason.contains("agent_revoked") => Refused::CutOff,
        _ => Refused::Other(e.to_string()),
    }
}

/// Register `agent_identity` at the person's registry, under their manager
/// grants. Registering an agent that is registered already answers with the
/// same registration, so this is also how Dulybound learns, when it next
/// has reason to ask, that a grant or an agent was cut off there.
pub async fn register(st: &AppState, standing: &Standing, owner: &str, agent_identity: &str) -> Result<AgentRegistration, Refused> {
    let grants = standing.manager_grants().ok_or(Refused::GrantNotLive)?;
    let registry = registry_of(grants[0]).ok_or_else(|| Refused::Other("the record grant has no status.uri".into()))?;
    let manager = manager_with(st, &grants).map_err(|e| Refused::Other(e.to_string()))?;
    manager.register_under(&registry, owner, &st.config.record_audience, agent_identity).await.map_err(refusal)
}

/// Retire an agent's registration: final, at every audience. The registry
/// is the one that signed the registration, so no grant is needed.
pub async fn retire(st: &AppState, owner: &str, agent: &Agent) -> Result<(), String> {
    let registration = AgentRegistration::parse(&agent.registration).map_err(|e| e.to_string())?;
    let registry = origin_of(&registration.claims().status.uri).ok_or("the registration has no registry")?;
    let manager = manager_with(st, &[]).map_err(|e| e.to_string())?;
    manager.retire(&registry, owner, &agent.identity).await.map_err(|e| e.to_string())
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
// Presenting the person's grant at the paymaster
// --------------------------------------------------------------------------

/// How long the access cert of one presentation lasts. It is made for one
/// call and thrown away.
const PRESENTATION_ACCESS_MINUTES: i64 = 10;
const PRESENTATION_ASSERTION_MINUTES: i64 = 5;

/// The person's grant at the paymaster, presented by the manager: the four
/// objects `access_cert~assertion~grant~config_cert` (agreement-v1, "The
/// grant"), the assertion addressed to the paymaster's origin.
///
/// The access cert is over a key made for this one presentation, issued here
/// by the identity provider key, as the manager's two device certs are: this
/// server is the manager's own issuer, so nothing is minted over the network.
pub fn paymaster_presentation(st: &AppState, grant: &Grant) -> Result<String, AppError> {
    let (grant_jws, cert_jws) = grant.pair.split_once('~').ok_or_else(|| AppError::Internal("stored grant is not a pair".into()))?;
    let access_key = KeyPair::generate();
    let access_cert = AccessCert::create(
        st.config.manager_domain(),
        &st.config.manager_identity,
        Holder::new(MANAGER_HOLDER).map_err(|e| internal("manager holder", e))?,
        &access_key.public_key(),
        chrono::Duration::minutes(PRESENTATION_ACCESS_MINUTES),
        &st.keypair,
        None,
    )
    .map_err(|e| internal("access cert", e))?;
    let assertion = Assertion::create(&grant.audience, chrono::Duration::minutes(PRESENTATION_ASSERTION_MINUTES), &access_key)
        .map_err(|e| internal("assertion", e))?;
    Ok(AccessPresentation {
        access_cert,
        assertion,
        warrant: Warrant::parse(grant_jws).map_err(|e| internal("stored grant", e))?,
        config_cert: DeviceCert::parse(cert_jws).map_err(|e| internal("stored config cert", e))?,
    }
    .encode())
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

/// A `pay:charge` entry, as a grant carries the ceiling (tests).
pub fn ceiling_scope(cents: u64) -> ScopeEntry {
    ScopeEntry::Parameterized(ScopeParams {
        scope: PAY_CHARGE.into(),
        mode: None,
        cap: Some(Cap { amount: limits::decimal(cents), currency: CURRENCY.into(), window: Some(CEILING_WINDOW.into()) }),
        counterparties: None,
        max_duration: None,
        min_reputation: None,
    })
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
    fn agents_are_never_passed_the_marker() {
        for scopes in [RECORD_SCOPES, RELAY_SCOPES] {
            assert!(!scopes.is_empty() && !scopes.contains(&MANAGE_AGENTS));
            assert!(scopes.iter().all(|s| browserid_core::validate_scope_string(s)));
        }
    }
}
