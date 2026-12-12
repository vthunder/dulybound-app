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
//! Agent identities (`handle+name@…`) are not issued yet; that comes with
//! connecting an agent.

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
use crate::routes::{check_csrf, csrf_header, current_session, Shared};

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
        .with_device_authorization("/device-authorize");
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
// POST /device_cert  (session, CSRF header)  { device_pubkey, config_pubkey, holder? }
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
}

#[derive(Serialize)]
pub struct DeviceCertResp {
    pub success: bool,
    /// The authentication device cert.
    pub device_cert: String,
    /// The authorization config cert.
    pub config_cert: String,
    /// The `handle@<handle domain>` identity both certs are for.
    pub identity: String,
}

/// A stable, opaque holder for a device slot, from its device key: the same
/// key gives the same holder, and the dot lets the browser form a
/// `<prefix>.*` matcher.
fn holder_for_device(device_pub: &PublicKey) -> String {
    let id = device_pub.key_id();
    format!("br{}.{}", &id[..6], &id[6..])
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

    let device_pub = parse_pubkey(&req.device_pubkey)?;
    let config_pub = parse_pubkey(&req.config_pubkey)?;
    let validity = chrono::Duration::days(DEVICE_CERT_VALIDITY_DAYS);

    // One holder per device slot, carried by both certs.
    let holder = match req.holder.as_deref() {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => holder_for_device(&device_pub),
    };
    let holder = Holder::new(holder).map_err(|e| AppError::BadRequest(format!("holder: {e}")))?;

    let device_cert = DeviceCert::create(
        domain,
        &device_pub,
        Purpose::Authentication,
        holder.clone(),
        vec![identity.clone()],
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
        identity,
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
