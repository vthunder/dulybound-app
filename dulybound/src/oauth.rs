//! Dulybound as an OAuth authorization server, for the hosted connector.
//!
//! An MCP client (Claude Code, claude.ai) adds dulybound-mcp by its address;
//! dulybound-mcp names this server as its authorization server, and the
//! client signs the person in here with the standard MCP authorization flow:
//!
//!   * `GET /.well-known/oauth-authorization-server`: the metadata (RFC 8414).
//!   * `POST /oauth/register`: a client registers itself (RFC 7591). Public
//!     clients only: no client secret, PKCE instead.
//!   * `GET /oauth/authorize`: the connect page. Signing in, choosing a
//!     handle and allowing Dulybound come first, each on its own page and
//!     back here. The page says where the answer goes: anyone may register,
//!     under any name. Then the person allows; `POST /oauth/authorize` issues
//!     a code and sends the browser back to the client. Until the person
//!     answers, nothing here sends a browser to an app's address.
//!     `resource` must name dulybound-mcp (RFC 8707): a token asked for
//!     another server would be sent to that server, which could use it here.
//!   * `POST /oauth/token`: a code (with its PKCE verifier) or a refresh
//!     token for an access token (an hour) and a refresh token (90 days, used
//!     once). A code or refresh token that comes a second time is in two
//!     hands, so the connection ends; it also ends a year after its Allow. A token is the person's: each session of the app picks which of
//!     their agents to act as, or makes one (dulybound-mcp, `hosted.rs`).
//!
//! Codes and tokens are random, kept only as their sha-256. dulybound-mcp
//! turns an access token into the person's agents with `hosted.rs`'s
//! internal calls.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::{Form, Json};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tower_cookies::Cookies;
use url::Url;

use crate::error::AppError;
use crate::hosted;
use crate::routes::{check_csrf, current_session, encode_query_value, nav_for, redirect, with_next, AppState, Shared};
use crate::store::{HandleOutcome, NewTokens, OAuthCode, Session};

/// A code works for this long, once.
const CODE_TTL_SECS: i64 = 10 * 60;
pub const ACCESS_TTL_SECS: i64 = 60 * 60;
const REFRESH_TTL_SECS: i64 = 90 * 24 * 60 * 60;
/// However often it is renewed, a connection is allowed again after this.
const CONNECTION_SECS: i64 = 365 * 24 * 60 * 60;
/// A refresh token that comes again this soon is an app asking twice (two of
/// its windows, or an answer that was lost): refused, but not taken for theft.
const ASKED_TWICE_SECS: i64 = 10;
const REGISTRATIONS_PER_MINUTE: u32 = 10;
const TOKENS_PER_MINUTE: u32 = 60;
const MAX_REDIRECT_URIS: usize = 10;
const SCOPE: &str = "agent";

/// sha-256, hex: how codes and tokens are kept.
pub fn hash(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// 256 random bits, base64url.
pub(crate) fn new_secret() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (status, Json(json!({ "error": error, "error_description": description }))).into_response()
}

// --------------------------------------------------------------------------
// GET /.well-known/oauth-authorization-server
// --------------------------------------------------------------------------
pub async fn metadata(State(st): State<Shared>) -> Json<Value> {
    let o = &st.config.origin;
    Json(json!({
        "issuer": o,
        "authorization_endpoint": format!("{o}/oauth/authorize"),
        "token_endpoint": format!("{o}/oauth/token"),
        "registration_endpoint": format!("{o}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": [SCOPE],
        "service_documentation": crate::routes::HOW_IT_WORKS,
    }))
}

// --------------------------------------------------------------------------
// POST /oauth/register  (RFC 7591)
// --------------------------------------------------------------------------

/// A redirect a client may register: https, http to this machine (RFC 8252
/// loopback), or an app's own scheme. Never a scheme that runs in a page, nor
/// an address with a user name in it: it reads as another place than it is.
fn redirect_ok(uri: &str) -> bool {
    if uri.contains('#') || uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(u) = Url::parse(uri) else { return false };
    if !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match u.scheme() {
        "https" => u.host_str().is_some_and(|h| !h.is_empty()),
        "http" => loopback(uri).is_some(),
        "javascript" | "data" | "file" | "vbscript" | "blob" | "about" => false,
        _ => true,
    }
}

/// An http loopback redirect without its port: `http://127.0.0.1/callback`.
/// Read as a browser reads it: `http://localhost:1@evil.example` is evil.example.
fn loopback(uri: &str) -> Option<String> {
    let u = Url::parse(uri).ok()?;
    let host = u.host_str().filter(|h| matches!(*h, "127.0.0.1" | "localhost" | "[::1]"))?;
    if u.scheme() != "http" || !u.username().is_empty() || u.password().is_some() || uri.contains('@') || uri.contains('\\') {
        return None;
    }
    Some(format!("http://{host}{}{}", u.path(), u.query().map(|q| format!("?{q}")).unwrap_or_default()))
}

/// A redirect the client registered: the same, or a loopback one on another
/// port (a native app's port is picked when it runs).
fn registered(client_uris: &[String], uri: &str) -> bool {
    client_uris.iter().any(|r| r == uri || (loopback(r).is_some() && loopback(r) == loopback(uri)))
}

/// Characters that show as nothing, or turn the text after them around: a
/// name may not hold any.
fn unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

pub async fn register(State(st): State<Shared>, headers: axum::http::HeaderMap, Json(req): Json<Value>) -> Response {
    if crate::connect::limited(&st, &headers, "oauth-register", REGISTRATIONS_PER_MINUTE).is_err() {
        return oauth_error(StatusCode::TOO_MANY_REQUESTS, "too_many_requests", "Too many registrations. Try again in a minute.");
    }
    let uris: Vec<String> = req["redirect_uris"].as_array().map(|a| a.iter().filter_map(|u| u.as_str().map(str::to_string)).collect()).unwrap_or_default();
    if uris.is_empty() || uris.len() > MAX_REDIRECT_URIS || uris.iter().any(|u| u.len() > 500 || !redirect_ok(u)) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", "redirect_uris: one to ten https, loopback http or app-scheme addresses.");
    }
    let method = req["token_endpoint_auth_method"].as_str().unwrap_or("none");
    if method != "none" {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata", "Only public clients: token_endpoint_auth_method none, with PKCE.");
    }
    let name: String = req["client_name"].as_str().unwrap_or("An app").chars().filter(|c| !c.is_control() && !unseen(*c)).take(60).collect::<String>().trim().to_string();
    let name = if name.is_empty() { "An app".to_string() } else { name };
    let client_id = format!("dbc_{}", uuid::Uuid::new_v4().simple());
    if let Err(e) = st.store.add_oauth_client(&client_id, &name, &uris, st.config.caps.unused_clients) {
        return AppError::from(e).into_response();
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": client_id,
            "client_id_issued_at": st.now(),
            "client_name": name,
            "redirect_uris": uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "scope": SCOPE,
        })),
    )
        .into_response()
}

// --------------------------------------------------------------------------
// GET /oauth/authorize
// --------------------------------------------------------------------------

/// The request's parameters, carried through the page as hidden fields.
const CARRIED: [&str; 7] = ["response_type", "client_id", "redirect_uri", "code_challenge", "code_challenge_method", "state", "resource"];

/// A checked authorize request: the client, and where its answer goes.
struct Asked {
    client_name: String,
    redirect_uri: String,
    challenge: String,
    state: Option<String>,
    params: BTreeMap<String, String>,
}

/// An authorize request that cannot even be answered at its redirect: shown
/// on the page instead (RFC 6749 4.1.2.1).
fn error_page(st: &AppState, session: Option<&Session>, message: &str) -> Response {
    let mut vars = Map::new();
    vars.insert("view".into(), json!("error"));
    vars.insert("error".into(), json!(message));
    match st.views.page("pages/authorize.html", "Connect to Dulybound", nav_for(st, "agents", session), &st.config.origin, vars) {
        Ok(body) => (StatusCode::BAD_REQUEST, Html(body)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `redirect_uri?error=…&state=…` or `?code=…&state=…`.
fn back_to(redirect_uri: &str, pairs: &[(&str, &str)], state: Option<&str>) -> Response {
    let mut to = redirect_uri.to_string();
    let mut sep = if to.contains('?') { '&' } else { '?' };
    for (k, v) in pairs.iter().copied().chain(state.map(|s| ("state", s))) {
        to.push(sep);
        to.push_str(&format!("{k}={}", encode_query_value(v)));
        sep = '&';
    }
    redirect(&to)
}

/// Check what every authorize request must carry. `Err` is the response.
fn asked(st: &AppState, session: Option<&Session>, q: &HashMap<String, String>) -> Result<Asked, Response> {
    let get = |k: &str| q.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
    let client = match get("client_id").map(|id| st.store.oauth_client(id)) {
        Some(Ok(Some(c))) => c,
        Some(Err(e)) => return Err(AppError::from(e).into_response()),
        _ => return Err(error_page(st, session, "Dulybound does not know the app that asked: its registration here is gone. In that app, clear its saved sign-in for Dulybound and connect again. In Claude Code: /mcp, dulybound, Clear authentication, then Authenticate.")),
    };
    let redirect_uri = match get("redirect_uri") {
        Some(uri) if registered(&client.redirect_uris, uri) => uri.to_string(),
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        _ => return Err(error_page(st, session, "The app asked to be answered at an address it did not register. Connect again from the app that asked.")),
    };
    let state = get("state").map(str::to_string);
    // On the page, not at the app's address: nobody has answered yet, and a
    // link must not carry a visitor from here to a place of its choosing.
    let fail = |description: &str| Err(error_page(st, session, description));
    if get("response_type") != Some("code") {
        return fail("The app asked for something Dulybound does not do (only response_type=code). Nothing was connected.");
    }
    let challenge = match (get("code_challenge"), get("code_challenge_method")) {
        (Some(c), Some("S256")) if (43..=128).contains(&c.len()) => c.to_string(),
        _ => return fail("The app's request is not safe to answer: it lacks a code_challenge with code_challenge_method=S256 (PKCE). Nothing was connected."),
    };
    match get("resource") {
        Some(r) if for_our_mcp(st, r) => {}
        Some(r) => {
            let host = Url::parse(r).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| "another server".into());
            return fail(&format!("The app asked for access to give to {host}, which is not Dulybound's. That server could then act as your agents, so nothing was connected. Dulybound's own address for apps is {}", st.config.mcp_origin));
        }
        None => return fail("The app did not say which server the access is for (resource), so nothing was connected. An app that speaks the current MCP protocol says it."),
    }
    let mut params = BTreeMap::new();
    for k in CARRIED {
        if let Some(v) = get(k) {
            params.insert(k.to_string(), v.to_string());
        }
    }
    params.insert("redirect_uri".into(), redirect_uri.clone());
    Ok(Asked { client_name: client.name, redirect_uri, challenge, state, params })
}

/// Whether `resource` is dulybound-mcp: its origin, whatever the path.
fn for_our_mcp(st: &AppState, resource: &str) -> bool {
    match (Url::parse(resource), Url::parse(&st.config.mcp_origin)) {
        (Ok(r), Ok(ours)) => r.origin() == ours.origin() && r.origin().is_tuple() && r.username().is_empty() && r.password().is_none(),
        _ => false,
    }
}

/// This request's own address, to come back to after signing in.
fn here(params: &BTreeMap<String, String>) -> String {
    let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode_query_value(v))).collect();
    format!("/oauth/authorize?{}", query.join("&"))
}

fn new_handle(st: &AppState, session: &Session) -> Result<Option<String>, AppError> {
    match session.account.handle {
        Some(_) => Ok(None),
        None => hosted::suggest_handle(st, &session.account).map(Some),
    }
}

pub async fn authorize(State(st): State<Shared>, cookies: Cookies, Query(q): Query<HashMap<String, String>>) -> Response {
    let session = match current_session(&st, &cookies) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let asked = match asked(&st, session.as_ref(), &q) {
        Ok(a) => a,
        Err(away) => return away,
    };
    let back = here(&asked.params);
    let Some(session) = session else { return redirect(&with_next("/sign-in", &back)) };
    // No screen for names: a new person's handle is suggested from their
    // address, and shown. Opening a page chooses nothing.
    match new_handle(&st, &session) {
        Ok(new) => choose_page(&st, &session, &asked, new.as_deref(), "", StatusCode::OK),
        Err(e) => e.into_response(),
    }
}

/// Where the answer goes, for a person to read: what kind of place it is, and
/// its name. A code sent there is their agents, so it is the address the
/// browser will go to, not what the app calls itself.
fn answered_at(redirect_uri: &str) -> Value {
    if loopback(redirect_uri).is_some() {
        return json!({ "kind": "here" });
    }
    match Url::parse(redirect_uri) {
        Ok(u) if u.scheme() == "https" => json!({ "kind": "site", "name": u.host_str().unwrap_or_default() }),
        Ok(u) => json!({ "kind": "app", "name": u.scheme() }),
        Err(_) => json!({ "kind": "app", "name": "unknown" }),
    }
}

/// `new_handle`: for someone without one, the handle Allow will give them.
fn choose_page(st: &AppState, session: &Session, asked: &Asked, new_handle: Option<&str>, error: &str, status: StatusCode) -> Response {
    let mut vars = Map::new();
    vars.insert("view".into(), json!("choose"));
    vars.insert("csrf".into(), json!(session.csrf));
    vars.insert("params".into(), json!(asked.params));
    vars.insert("client".into(), json!(asked.client_name));
    vars.insert("to".into(), answered_at(&asked.redirect_uri));
    vars.insert("new_handle".into(), json!(new_handle));
    vars.insert("choose_handle".into(), json!(with_next("/welcome/handle", &here(&asked.params))));
    vars.insert("error".into(), json!(error));
    let title = format!("Connect {}", asked.client_name);
    match st.views.page("pages/authorize.html", &title, nav_for(st, "agents", Some(session)), &st.config.origin, vars) {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /oauth/authorize   (form: the carried parameters, csrf, answer)
// --------------------------------------------------------------------------
pub async fn answer(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match current_session(&st, &cookies) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let asked = match asked(&st, session.as_ref(), &form) {
        Ok(a) => a,
        Err(away) => return away,
    };
    let Some(session) = session else {
        return redirect(&with_next("/sign-in", &here(&asked.params)));
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    if form.get("answer").map(String::as_str) != Some("allow") {
        return back_to(&asked.redirect_uri, &[("error", "access_denied"), ("error_description", "The person did not allow it.")], asked.state.as_deref());
    }
    // The handle the page showed, and no other.
    match new_handle(&st, &session) {
        Err(e) => return e.into_response(),
        Ok(None) => {}
        Ok(Some(new)) => {
            let again = |new: &str| choose_page(&st, &session, &asked, Some(new), "Your handle would be another one now. Look again, then allow.", StatusCode::CONFLICT);
            if form.get("handle").map(String::as_str) != Some(new.as_str()) {
                return again(&new);
            }
            match st.store.choose_handle(session.account.id, &new, false) {
                Ok(HandleOutcome::Set | HandleOutcome::AlreadyChosen) => {}
                Ok(HandleOutcome::Taken) => return hosted::suggest_handle(&st, &session.account).map_or_else(IntoResponse::into_response, |n| again(&n)),
                Err(e) => return AppError::from(e).into_response(),
            }
        }
    }
    let code = new_secret();
    let issued = OAuthCode {
        client_id: form.get("client_id").cloned().unwrap_or_default(),
        account_id: session.account.id,
        redirect_uri: asked.redirect_uri.clone(),
        challenge: asked.challenge.clone(),
        expires_at: st.now() + CODE_TTL_SECS,
    };
    if let Err(e) = st.store.add_oauth_code(&hash(&code), &issued) {
        return AppError::from(e).into_response();
    }
    back_to(&asked.redirect_uri, &[("code", &code)], asked.state.as_deref())
}

// --------------------------------------------------------------------------
// POST /oauth/token   (form)
// --------------------------------------------------------------------------

fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    (43..=128).contains(&verifier.len()) && URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge
}

/// A new pair of tokens of the connection `grant`, allowed at `allowed_at`;
/// `renews`: the refresh token they replace. `None`: that one had ended.
fn issue(st: &AppState, client_id: &str, account_id: i64, grant: &str, allowed_at: i64, renews: Option<&str>) -> Result<Option<Response>, AppError> {
    let now = st.now();
    let (access, refresh) = (new_secret(), new_secret());
    let kept = st.store.add_oauth_tokens(
        &NewTokens {
            access: &hash(&access),
            refresh: &hash(&refresh),
            client_id,
            account_id,
            grant_id: grant,
            now,
            access_until: now + ACCESS_TTL_SECS,
            refresh_until: (now + REFRESH_TTL_SECS).min(allowed_at + CONNECTION_SECS),
            allowed_at,
        },
        renews,
    )?;
    if !kept {
        return Ok(None);
    }
    Ok(Some(
        (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "access_token": access,
                "token_type": "Bearer",
                "expires_in": ACCESS_TTL_SECS,
                "refresh_token": refresh,
                "scope": SCOPE,
            })),
        )
            .into_response(),
    ))
}

pub async fn token(State(st): State<Shared>, headers: axum::http::HeaderMap, Form(form): Form<HashMap<String, String>>) -> Response {
    if crate::connect::limited(&st, &headers, "oauth-token", TOKENS_PER_MINUTE).is_err() {
        return oauth_error(StatusCode::TOO_MANY_REQUESTS, "too_many_requests", "Too many requests. Try again in a minute.");
    }
    match token_inner(&st, &form) {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

fn token_inner(st: &AppState, form: &HashMap<String, String>) -> Result<Response, AppError> {
    let get = |k: &str| form.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
    let invalid_grant = |d: &str| Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", d));
    let Some(client_id) = get("client_id") else {
        return Ok(oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", "client_id is required."));
    };
    if st.store.oauth_client(client_id)?.is_none() {
        return Ok(oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", "The client is not registered here."));
    }
    // A renewal need not name it, but may not name another.
    if get("resource").is_some_and(|r| !for_our_mcp(st, r)) {
        return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_target", "Tokens from here are for Dulybound's own MCP server."));
    }
    let now = st.now();
    match get("grant_type") {
        Some("authorization_code") => {
            let (Some(code), Some(verifier)) = (get("code"), get("code_verifier")) else {
                return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "code and code_verifier are required."));
            };
            let grant = hash(&new_secret())[..32].to_owned();
            let Some(issued) = st.store.use_oauth_code(&hash(code), now, &grant)? else {
                return invalid_grant("The code is not live: it was used, or ran out.");
            };
            if issued.client_id != client_id || get("redirect_uri").is_some_and(|r| r != issued.redirect_uri) {
                return invalid_grant("The code was issued to another client or redirect.");
            }
            if !pkce_ok(verifier, &issued.challenge) {
                return invalid_grant("The code_verifier does not match the code_challenge.");
            }
            Ok(issue(st, client_id, issued.account_id, &grant, now, None)?.expect("a new connection replaces nothing"))
        }
        Some("refresh_token") => {
            let Some(refresh) = get("refresh_token") else {
                return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "refresh_token is required."));
            };
            let h = hash(refresh);
            let Some(live) = st.store.oauth_token(&h, "refresh", now)? else {
                // One that was used comes again: it is in two hands, and
                // which of them is the person's cannot be told.
                if let Some(old) = st.store.any_oauth_token(&h, "refresh")?.filter(|t| t.revoked_at.is_some_and(|at| now - at > ASKED_TWICE_SECS)) {
                    if st.store.revoke_connection(&old.grant_id, now)? > 0 {
                        tracing::warn!(account = old.account_id, client = %old.client_id, "a refresh token was used twice: the connection is ended");
                    }
                }
                return invalid_grant("The refresh token is not live: it was used, withdrawn or ran out.");
            };
            if live.client_id != client_id {
                return invalid_grant("The refresh token was issued to another client.");
            }
            // One from before connections had names gets one now.
            let grant = Some(live.grant_id).filter(|g| !g.is_empty()).unwrap_or_else(|| hash(&new_secret())[..32].to_owned());
            if live.allowed_at + CONNECTION_SECS <= now {
                return invalid_grant("This connection is a year old. The person allows it again.");
            }
            match issue(st, client_id, live.account_id, &grant, live.allowed_at, Some(&h))? {
                Some(tokens) => Ok(tokens),
                None => invalid_grant("The refresh token was used meanwhile."),
            }
        }
        _ => Ok(oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", "authorization_code or refresh_token.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_a_client_may_register() {
        assert!(redirect_ok("https://claude.ai/api/mcp/auth_callback"));
        assert!(redirect_ok("http://localhost:33418/callback"));
        assert!(redirect_ok("http://127.0.0.1/callback"));
        assert!(redirect_ok("cursor://anysphere.cursor-retrieval/oauth/callback"));
        assert!(!redirect_ok("http://example.com/callback"));
        assert!(!redirect_ok("javascript:alert(1)"));
        assert!(!redirect_ok("https://x.example/cb#frag"));
        assert!(!redirect_ok("https:"));
        assert!(!redirect_ok("http://localhost:1@evil.example/callback"));
        assert!(!redirect_ok("https://claude.ai@evil.example/cb"));
        assert!(!redirect_ok("http://localhost\\@evil.example/cb"));
    }

    #[test]
    fn a_loopback_redirect_matches_on_any_port() {
        let uris = vec!["http://localhost:4000/callback".to_string(), "https://app.example/cb".to_string()];
        assert!(registered(&uris, "http://localhost:51234/callback"));
        assert!(!registered(&uris, "http://localhost:51234/other"));
        assert!(!registered(&uris, "http://127.0.0.1:4000/callback"));
        for evil in ["http://localhost:1@evil.example/callback", "http://[::1]@evil.example/callback", "http://localhost\\@evil.example/callback"] {
            assert!(!registered(&uris, evil), "{evil}");
        }
        assert!(registered(&uris, "https://app.example/cb"));
        assert!(!registered(&uris, "https://app.example/cb2"));
    }

    #[test]
    fn pkce_is_checked() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert!(pkce_ok(verifier, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!pkce_ok(verifier, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cX"));
    }
}
