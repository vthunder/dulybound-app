//! The identity provider for `handle@<handle domain>`.
//!
//! The device-cert model, as mingo's identity provider implements it, using
//! the `browserid_core::device` types directly:
//!
//!   * `GET /.well-known/browserid`: the support document. It carries the
//!     issuer key; the handle domain's `_browserid` DNS record holds only
//!     that key's hash, and is the root of trust.
//!   * `POST /device_cert`: for a ticket (`tickets.rs`). Issues the two device certs for
//!     the person's handle identity: the authentication device cert (mints
//!     access certs) and the authorization config cert (signs what the
//!     person allows).
//!   * `POST /access/mint`: headless, no session; the device cert is the
//!     credential. Checks the device cert and the device-signed access
//!     request, then mints a short-lived access cert over the fresh key.
//!   * `GET /device-authorize`: the page the broker's sign-in window opens to
//!     get the two certs first-party.
//!
//! Agent identities (`handle+name@<handle domain>`) are issued when a
//! person allows an agent on the connect screen ([`agent_device_cert`]): one
//! authentication device cert, for a key the agent made. An agent mints its
//! access certs at the same `/access/mint`, for as long as it is connected
//! and not paused.
//!
//! Every cert says where it can be revoked: `GET /.well-known/browserid-status`,
//! the list this server publishes ([`status_list`]). A person's certs end when
//! they remove the browser or their account; an agent's and a service's follow
//! their own rows (`store/issued.rs`).
//!
//! A service's own address has the same form. Its owner approves it at the
//! broker, whose window asks `POST /device_cert` for it: the one case where
//! that call certifies another address than the handle.

use axum::extract::State;
use axum::http::{header, HeaderMap};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use browserid_core::device::{
    AccessCert, AccessRequest, DeviceCert, Holder, Purpose, ACCESS_CERT_VALIDITY_HOURS, DEVICE_CERT_VALIDITY_DAYS,
};
use browserid_core::discovery::SupportDocument;
use browserid_core::{PublicKey, StatusList, StatusListToken, StatusRef, STATUS_LIST_HEADROOM};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{ApiError, AppError};
use crate::manager::Standing;
use crate::routes::{AppState, Shared};
use crate::store::{Agent, NewIssue, AGENT_CONNECTED, ISSUED_AGENT, ISSUED_BROWSER, ISSUED_SERVICE};

/// The value the handle domain's `_browserid` TXT record must hold for this key.
pub fn browserid_record(key: &PublicKey) -> String {
    format!("v=browserid2; key={}", key.key_hash())
}

// --------------------------------------------------------------------------
// GET /.well-known/browserid
// --------------------------------------------------------------------------
pub async fn well_known(State(st): State<Shared>) -> Json<Value> {
    let mut doc = SupportDocument::new().with_keys(vec![st.keypair.public_key()]);
    if let Some(contact) = &st.config.idp_contact {
        doc = doc.with_contact(contact.clone());
    }
    let doc = doc
        .with_device_cert("/device_cert")
        .with_access_cert("/access/mint")
        .with_device_authorization("/device-authorize")
        .with_wallet_origins(st.config.wallet_origins());
    Json(serde_json::to_value(&doc).unwrap_or_else(|_| serde_json::json!({})))
}

// --------------------------------------------------------------------------
// GET /.well-known/browserid-status
// --------------------------------------------------------------------------

/// How long one signed list is given out while nothing on it changes. (Who
/// checks a cert keeps the list for up to five minutes.)
const LIST_SECS: i64 = 60;
/// The least the list is sized for: its length says little about how many
/// certs there are.
const LIST_SIZE: u64 = 8 * 1024;

/// The list last signed: what it revokes, when, and the token.
pub type SignedList = std::sync::Mutex<Option<(Vec<u64>, i64, String)>>;

fn status_uri(st: &AppState) -> String {
    format!("{}/.well-known/browserid-status", st.config.handle_origin())
}

fn status_ref(st: &AppState, idx: u64) -> Option<StatusRef> {
    Some(StatusRef { uri: status_uri(st), idx })
}

/// What has been revoked of the certs this server issued.
pub async fn status_list(State(st): State<Shared>) -> Result<Response, AppError> {
    let now = chrono::Utc::now().timestamp();
    let (revoked, last) = st.store.revoked([&st.config.record_audience, &st.config.relay_audience], now)?;
    let mut signed = st.signed_list.lock().unwrap();
    let token = match &*signed {
        Some((same, at, token)) if *same == revoked && (0..LIST_SECS).contains(&(now - at)) => token.clone(),
        _ => {
            let list = StatusList::from_revoked(revoked.iter().copied(), (last + STATUS_LIST_HEADROOM).max(LIST_SIZE));
            let token = StatusListToken::create(&st.config.handle_domain, &status_uri(&st), &list, &st.keypair)
                .map_err(|e| AppError::Internal(format!("status list: {e}")))?
                .encoded()
                .to_string();
            *signed = Some((revoked, now, token.clone()));
            token
        }
    };
    Ok(([(header::CONTENT_TYPE, "application/jwt")], token).into_response())
}

// --------------------------------------------------------------------------
// GET /device-authorize
// --------------------------------------------------------------------------
pub async fn device_authorize(State(st): State<Shared>) -> Result<Html<String>, AppError> {
    let mut vars = Map::new();
    // The only windows the page answers.
    vars.insert("brokers".into(), serde_json::json!(st.config.wallet_origins().join(" ")));
    Ok(Html(st.views.page(
        "pages/device-authorize.html",
        "Your handle on this browser",
        Value::Null,
        &st.config.origin,
        vars,
    )?))
}

// --------------------------------------------------------------------------
// POST /device_cert  (the ticket, in its header)
//   { device_pubkey, config_pubkey, return_origin, holder?, identity? }
//   -> { success, device_cert, config_cert, identity }
// --------------------------------------------------------------------------

/// The two public keys the browser generated, as typed key strings
/// (`<algorithm>:<base64url>`): the device (authentication) key and the
/// config (authorization) key. Both are certified together.
#[derive(Deserialize)]
pub struct DeviceCertReq {
    pub device_pubkey: String,
    pub config_pubkey: String,
    /// The broker's stable holder for this browser: opaque, signed as given.
    /// Absent: one is derived from the device key.
    #[serde(default)]
    pub holder: Option<String>,
    /// A service's own address, `handle+name@<handle domain>`: the device
    /// cert is for it. Absent, or the handle itself: for the handle.
    #[serde(default)]
    pub identity: Option<String>,
    /// Where the page hands the certs. It must be a broker this server
    /// accepts: any page can open ours with a key of its own. For a service's
    /// address, a broker that approves services.
    #[serde(default)]
    pub return_origin: Option<String>,
}

#[derive(Serialize)]
pub struct DeviceCertResp {
    pub success: bool,
    /// The authentication device cert.
    pub device_cert: String,
    /// The authorization config cert.
    pub config_cert: String,
    /// What the device cert is for. The config cert is always the handle's.
    pub identity: String,
}

/// A stable, opaque holder for a device slot, from its device key: the same
/// key gives the same holder, and the dot lets the browser form a
/// `<prefix>.*` matcher.
fn holder_for_device(device_pub: &PublicKey) -> String {
    let id = device_pub.key_id();
    format!("br{}.{}", &id[..6], &id[6..])
}

/// The holder of an agent's device slot. It comes from the key, so the same
/// key always gets the same one, and another key another.
pub fn agent_holder(agent_key: &PublicKey) -> String {
    let id = agent_key.key_id();
    format!("ag{}.{}", &id[..6], &id[6..])
}

/// The authentication device cert for a connected agent, over the key the
/// agent sent when it asked to connect.
pub fn agent_device_cert(st: &AppState, agent: &Agent) -> Result<String, AppError> {
    let key = PublicKey::parse(&agent.public_key).map_err(|e| AppError::Internal(format!("stored key: {e}")))?;
    let idx = agent_idx(st, agent)?.ok_or(AppError::Forbidden)?;
    let cert = DeviceCert::create(
        &st.config.handle_domain,
        &key,
        Purpose::Authentication,
        Holder::new(agent.holder.clone()).map_err(|e| AppError::Internal(format!("agent holder: {e}")))?,
        vec![agent.identity.clone()],
        chrono::Duration::days(DEVICE_CERT_VALIDITY_DAYS),
        &st.keypair,
        status_ref(st, idx),
    )
    .map_err(|e| AppError::Internal(format!("agent device cert: {e}")))?;
    Ok(cert.encoded().to_string())
}

fn agent_idx(st: &AppState, agent: &Agent) -> Result<Option<u64>, AppError> {
    Ok(st.store.issue(&NewIssue {
        identity: &agent.identity,
        public_key: &agent.public_key,
        config_key: None,
        holder: &agent.holder,
        kind: ISSUED_AGENT,
        account_id: agent.account_id,
        label: &agent.display,
    })?)
}

/// A browser by its `User-Agent`, as a person would name it.
fn browser_name(headers: &HeaderMap) -> String {
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let first = |names: &[(&str, &'static str)]| names.iter().find(|(mark, _)| ua.contains(mark)).map(|(_, name)| *name);
    // In this order: each names the ones after it too.
    let browser = first(&[("Edg", "Edge"), ("OPR/", "Opera"), ("Firefox/", "Firefox"), ("FxiOS", "Firefox"), ("CriOS", "Chrome"), ("Chrome/", "Chrome"), ("Safari/", "Safari")]);
    let system = first(&[("iPhone", "iPhone"), ("iPad", "iPad"), ("Android", "Android"), ("Mac OS X", "Mac"), ("Windows", "Windows"), ("CrOS", "ChromeOS"), ("Linux", "Linux")]);
    match (browser, system) {
        (Some(b), Some(s)) => format!("{b} on {s}"),
        (Some(b), None) => b.into(),
        (None, Some(s)) => format!("A browser on {s}"),
        (None, None) => "A browser".into(),
    }
}

fn parse_pubkey(p: &str) -> Result<PublicKey, AppError> {
    PublicKey::parse(p).map_err(|e| AppError::BadRequest(format!("invalid public key: {e}")))
}

pub async fn device_cert(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<DeviceCertReq>,
) -> Result<Json<DeviceCertResp>, ApiError> {
    let account = crate::tickets::ticket_account(&st, &headers)?;
    let handle = account
        .handle
        .ok_or_else(|| AppError::BadRequest("Choose a handle first.".into()))?;
    let domain = &st.config.handle_domain;
    let identity = format!("{handle}@{domain}");

    // The page hands the certs to the window that opened it, and says here
    // where that window is. Certs over keys that window chose let it sign in
    // as this person anywhere, so only a broker's window gets them.
    if !req.return_origin.as_deref().is_some_and(|o| st.config.accepts_wallet(o)) {
        return Err(AppError::Forbidden.into());
    }
    let device_pub = parse_pubkey(&req.device_pubkey)?;
    let config_pub = parse_pubkey(&req.config_pubkey)?;
    let asked = req.identity.map(|i| i.trim().to_lowercase()).filter(|i| *i != identity);
    if let Some(service) = &asked {
        let name = service.strip_suffix(&format!("@{domain}")).and_then(|local| local.strip_prefix(&format!("{handle}+")));
        if !name.is_some_and(|n| crate::connect::agent_name(n).is_ok_and(|normal| normal == n)) {
            return Err(AppError::Forbidden.into());
        }
        if !req.return_origin.as_deref().is_some_and(|o| st.config.approves_services(o)) {
            return Err(AppError::Forbidden.into());
        }
    }
    let validity = chrono::Duration::days(DEVICE_CERT_VALIDITY_DAYS);

    // One holder per device slot, carried by both certs.
    let holder = match req.holder.as_deref() {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => holder_for_device(&device_pub),
    };
    let holder = Holder::new(holder).map_err(|e| AppError::BadRequest(format!("holder: {e}")))?;

    if let Some(service) = &asked {
        if !st.store.set_service_address(service, account.id, &device_pub.to_typed())? {
            return Err(AppError::BadRequest(format!("{service} is an agent's address. A name is not used twice.")).into());
        }
    }
    // Each cert has its bit in the list. A browser's two share one. A
    // service's cert is its own, and the config cert that comes with it is
    // the handle's: it is listed among the person's browsers.
    let issue = |identity: &str, key: &PublicKey, config: Option<&PublicKey>, kind: &str, label: &str| -> Result<Option<StatusRef>, AppError> {
        let idx = st.store.issue(&NewIssue {
            identity,
            public_key: &key.to_typed(),
            config_key: config.map(PublicKey::to_typed).as_deref(),
            holder: holder.as_str(),
            kind,
            account_id: account.id,
            label,
        })?;
        let idx = idx.ok_or_else(|| AppError::BadRequest("That key was removed. Start again with a new one.".into()))?;
        Ok(status_ref(&st, idx))
    };
    let (device_status, config_status) = match &asked {
        None => {
            let status = issue(&identity, &device_pub, Some(&config_pub), ISSUED_BROWSER, &browser_name(&headers))?;
            (status.clone(), status)
        }
        Some(service) => (
            issue(service, &device_pub, None, ISSUED_SERVICE, service)?,
            issue(&identity, &config_pub, Some(&config_pub), ISSUED_BROWSER, &format!("Approved {service}"))?,
        ),
    };
    let certified = asked.unwrap_or_else(|| identity.clone());

    let device_cert = DeviceCert::create(
        domain,
        &device_pub,
        Purpose::Authentication,
        holder.clone(),
        vec![certified.clone()],
        validity,
        &st.keypair,
        device_status,
    )
    .map_err(|e| AppError::Internal(format!("device cert: {e}")))?;

    // The handle identity only. A config cert for `handle@domain` already
    // vouches for the handle's `+name` addresses as a grantor (protocol
    // §4.6), so nothing wider is listed (mingo lists `handle+*@domain` too).
    let config_cert = DeviceCert::create(
        domain,
        &config_pub,
        Purpose::Authorization,
        holder,
        vec![identity.clone()],
        validity,
        &st.keypair,
        config_status,
    )
    .map_err(|e| AppError::Internal(format!("config cert: {e}")))?;

    Ok(Json(DeviceCertResp {
        success: true,
        device_cert: device_cert.encoded().to_string(),
        config_cert: config_cert.encoded().to_string(),
        identity: certified,
    }))
}

// --------------------------------------------------------------------------
// POST /access/mint  (headless)  { device_cert, access_request }
//   -> { success, access_cert }
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct AccessMintReq {
    pub device_cert: String,
    pub access_request: String,
}

#[derive(Serialize)]
pub struct AccessMintResp {
    pub success: bool,
    pub access_cert: String,
}

pub async fn access_mint(
    State(st): State<Shared>,
    Json(req): Json<AccessMintReq>,
) -> Result<Json<AccessMintResp>, ApiError> {
    let domain = &st.config.handle_domain;
    let bad = |m: &str| AppError::BadRequest(m.to_string());

    // 1. The device cert must be signed by this identity provider, name it as
    //    issuer, be an authentication cert, and be unexpired.
    let device_cert =
        DeviceCert::parse(&req.device_cert).map_err(|e| AppError::BadRequest(format!("device cert: {e}")))?;
    device_cert
        .verify(&st.keypair.public_key())
        .map_err(|_| bad("device cert: bad signature"))?;
    if device_cert.iss() != domain {
        return Err(bad("device cert: wrong issuer").into());
    }
    if device_cert.purpose() != Purpose::Authentication {
        return Err(bad("device cert: not an authentication cert").into());
    }
    if device_cert.is_expired() {
        return Err(bad("device cert: expired").into());
    }

    // 2. The access request must be signed by the device key.
    let access_request = AccessRequest::parse(&req.access_request)
        .map_err(|e| AppError::BadRequest(format!("access request: {e}")))?;
    access_request
        .verify(device_cert.public_key())
        .map_err(|_| bad("access request: bad signature"))?;
    if access_request.is_expired() {
        return Err(bad("access request: expired").into());
    }
    let ar = access_request.claims();
    if ar.domain != *domain {
        return Err(bad("access request: wrong domain").into());
    }

    // 3. The device cert must cover the identity, and the request's holder
    //    must be the device cert's: the requester never chooses another.
    if !device_cert.authorizes_identity(&ar.identity) {
        return Err(AppError::Forbidden.into());
    }
    if ar.holder != *device_cert.holder() {
        return Err(bad("access request: holder mismatch").into());
    }

    // 4. It must still stand, by this server's own books. An agent
    //    (`handle+name@…`) mints while it is connected, not paused, allowed by
    //    its owner, and with the key it has now; a service with the key last
    //    approved for it; a person's browser until they remove it, and only
    //    for the account that has the handle.
    let key = device_cert.public_key().to_typed();
    let local = ar.identity.split('@').next().unwrap_or_default();
    let idx = if local.contains('+') {
        match st.store.agent_by_identity(&ar.identity)? {
            Some(agent) if agent.state == AGENT_CONNECTED && !agent.paused && agent.public_key == key && Standing::load(&st, agent.account_id)?.manages() => {
                agent_idx(&st, &agent)?
            }
            Some(_) => None,
            None => match st.store.service_address(&ar.identity)? {
                Some((account_id, current)) if current == key => st.store.issue(&NewIssue {
                    identity: &ar.identity,
                    public_key: &key,
                    config_key: None,
                    holder: device_cert.holder().as_str(),
                    kind: ISSUED_SERVICE,
                    account_id,
                    label: &ar.identity,
                })?,
                _ => None,
            },
        }
    } else {
        st.store.use_browser(&ar.identity, &key, &local.to_lowercase())?
    };
    let idx = idx.ok_or(AppError::Forbidden)?;

    // 5. Mint the access cert over the fresh access key, with the device
    //    cert's holder copied as it is, and the same bit in the list.
    let access_cert = AccessCert::create(
        domain,
        &ar.identity,
        device_cert.holder().clone(),
        &ar.access_key,
        chrono::Duration::hours(ACCESS_CERT_VALIDITY_HOURS),
        &st.keypair,
        status_ref(&st, idx),
    )
    .map_err(|e| AppError::Internal(format!("access cert: {e}")))?;

    Ok(Json(AccessMintResp { success: true, access_cert: access_cert.encoded().to_string() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_is_named_as_a_person_would() {
        let named = |ua: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::USER_AGENT, ua.parse().unwrap());
            browser_name(&headers)
        };
        assert_eq!(named("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36"), "Chrome on Mac");
        assert_eq!(named("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0"), "Edge on Windows");
        assert_eq!(named("Mozilla/5.0 (iPhone; CPU iPhone OS 19_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.1 Mobile/15E148 Safari/604.1"), "Safari on iPhone");
        assert_eq!(named("<script>alert(1)</script>"), "A browser");
    }
}
