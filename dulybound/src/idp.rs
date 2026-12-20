//! The identity provider for `handle@<handle domain>`.
//!
//! The device-cert model, as mingo's identity provider implements it, using
//! the `browserid_core::device` types directly:
//!
//!   * `GET /.well-known/browserid`: the support document. It carries the
//!     issuer key; the handle domain's `_browserid` DNS record holds only
//!     that key's hash, and is the root of trust.
//!   * `POST /device_cert`: session-gated. Issues the two device certs for
//!     the session's handle identity: the authentication device cert (mints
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
//! access certs at the same `/access/mint`, for as long as it is connected.
//!
//! A service's own address has the same form. Its owner approves it at the
//! broker, whose window asks `POST /device_cert` for it: the one case where
//! that call certifies another address than the handle.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Html;
use axum::Json;
use browserid_core::device::{
    AccessCert, AccessRequest, DeviceCert, Holder, Purpose, ACCESS_CERT_VALIDITY_HOURS, DEVICE_CERT_VALIDITY_DAYS,
};
use browserid_core::discovery::SupportDocument;
use browserid_core::PublicKey;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tower_cookies::Cookies;

use crate::error::{ApiError, AppError};
use crate::routes::{check_csrf, csrf_header, current_session, AppState, Shared};
use crate::store::AGENT_CONNECTED;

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
// GET /device-authorize
// --------------------------------------------------------------------------
pub async fn device_authorize(State(st): State<Shared>) -> Result<Html<String>, AppError> {
    Ok(Html(st.views.page(
        "pages/device-authorize.html",
        "Your handle on this browser",
        Value::Null,
        &st.config.origin,
        Map::new(),
    )?))
}

// --------------------------------------------------------------------------
// POST /device_cert  (session, CSRF header)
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

/// The authentication device cert for an agent identity, over the key the
/// agent sent when it asked to connect, and the holder it names. The holder
/// comes from the key, so the same key always gets the same one.
pub fn agent_device_cert(st: &AppState, identity: &str, agent_key: &PublicKey) -> Result<(String, String), AppError> {
    let id = agent_key.key_id();
    let holder = format!("ag{}.{}", &id[..6], &id[6..]);
    let cert = DeviceCert::create(
        &st.config.handle_domain,
        agent_key,
        Purpose::Authentication,
        Holder::new(holder.clone()).map_err(|e| AppError::Internal(format!("agent holder: {e}")))?,
        vec![identity.to_string()],
        chrono::Duration::days(DEVICE_CERT_VALIDITY_DAYS),
        &st.keypair,
        None,
    )
    .map_err(|e| AppError::Internal(format!("agent device cert: {e}")))?;
    Ok((cert.encoded().to_string(), holder))
}

fn parse_pubkey(p: &str) -> Result<PublicKey, AppError> {
    PublicKey::parse(p).map_err(|e| AppError::BadRequest(format!("invalid public key: {e}")))
}

pub async fn device_cert(
    State(st): State<Shared>,
    cookies: Cookies,
    headers: HeaderMap,
    Json(req): Json<DeviceCertReq>,
) -> Result<Json<DeviceCertResp>, ApiError> {
    let session = current_session(&st, &cookies)?.ok_or(AppError::NotAuthenticated)?;
    check_csrf(&session, csrf_header(&headers))?;
    let handle = session
        .account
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
        if !st.store.set_service_address(service, session.account.id, &device_pub.to_typed())? {
            return Err(AppError::BadRequest(format!("{service} is an agent's address. A name is not used twice.")).into());
        }
    }
    let certified = asked.unwrap_or_else(|| identity.clone());

    let device_cert = DeviceCert::create(
        domain,
        &device_pub,
        Purpose::Authentication,
        holder.clone(),
        vec![certified.clone()],
        validity,
        &st.keypair,
        None,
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
        None,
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

    // An agent identity (`handle+name@…`) is one this server connected, and
    // mints only while it stays connected: cut off or removed is final here
    // too. (A paused agent is still itself; it gets no fresh agent records.)
    if ar.identity.split('@').next().is_some_and(|local| local.contains('+')) {
        match st.store.agent_by_identity(&ar.identity)? {
            Some(agent) if agent.state == AGENT_CONNECTED => {}
            Some(_) => return Err(AppError::Forbidden.into()),
            // A service's own address: only the key last approved for it.
            None if st.store.service_key(&ar.identity)?.as_deref() == Some(device_cert.public_key().to_typed().as_str()) => {}
            None => return Err(AppError::Forbidden.into()),
        }
    }

    // 4. Mint the access cert over the fresh access key, with the device
    //    cert's holder copied as it is.
    let access_cert = AccessCert::create(
        domain,
        &ar.identity,
        device_cert.holder().clone(),
        &ar.access_key,
        chrono::Duration::hours(ACCESS_CERT_VALIDITY_HOURS),
        &st.keypair,
        None,
    )
    .map_err(|e| AppError::Internal(format!("access cert: {e}")))?;

    Ok(Json(AccessMintResp { success: true, access_cert: access_cert.encoded().to_string() }))
}
