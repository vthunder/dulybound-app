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
//!     back here. Then the person picks one of their hosted agents or a new
//!     one, and allows; `POST /oauth/authorize` makes the agent if new,
//!     issues a code and sends the browser back to the client.
//!   * `POST /oauth/token`: a code (with its PKCE verifier) or a refresh
//!     token for an access token (an hour) and a refresh token (90 days, used
//!     once). Each token names one account and one hosted agent.
//!
//! Codes and tokens are random, kept only as their sha-256. dulybound-mcp
//! turns an access token into its agent with `hosted.rs`'s internal call.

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

use crate::error::AppError;
use crate::hosted::{self, NotMade};
use crate::manager::Standing;
use crate::routes::{check_csrf, current_session, encode_query_value, nav_for, redirect, with_next, AppState, Shared};
use crate::store::{OAuthCode, Session};

/// A code works for this long, once.
const CODE_TTL_SECS: i64 = 10 * 60;
pub const ACCESS_TTL_SECS: i64 = 60 * 60;
const REFRESH_TTL_SECS: i64 = 90 * 24 * 60 * 60;
const REGISTRATIONS_PER_MINUTE: u32 = 10;
const TOKENS_PER_MINUTE: u32 = 60;
const MAX_REDIRECT_URIS: usize = 10;
const SCOPE: &str = "agent";

/// sha-256, hex: how codes and tokens are kept.
pub fn hash(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// 256 random bits, base64url.
fn new_secret() -> String {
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
        "service_documentation": format!("{o}/how-it-works"),
    }))
}

// --------------------------------------------------------------------------
// POST /oauth/register  (RFC 7591)
// --------------------------------------------------------------------------

/// A redirect a client may register: https, http to this machine (RFC 8252
/// loopback), or an app's own scheme. Never a scheme that runs in a page.
fn redirect_ok(uri: &str) -> bool {
    let Some((scheme, rest)) = uri.split_once(':') else { return false };
    let scheme = scheme.to_ascii_lowercase();
    if uri.contains('#') || uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    match scheme.as_str() {
        "https" => rest.starts_with("//") && rest.len() > 2,
        "http" => loopback(uri).is_some(),
        "javascript" | "data" | "file" | "vbscript" | "blob" | "about" => false,
        s => !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')),
    }
}

/// An http loopback redirect without its port: `http://127.0.0.1/callback`.
fn loopback(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = match authority.strip_prefix('[') {
        Some(v6) => format!("[{}", v6.split(']').next()?) + "]",
        None => authority.split(':').next()?.to_string(),
    };
    matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]").then(|| format!("http://{host}{path}"))
}

/// A redirect the client registered: the same, or a loopback one on another
/// port (a native app's port is picked when it runs).
fn registered(client_uris: &[String], uri: &str) -> bool {
    client_uris.iter().any(|r| r == uri || (loopback(r).is_some() && loopback(r) == loopback(uri)))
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
    let name: String = req["client_name"].as_str().unwrap_or("An app").trim().chars().filter(|c| !c.is_control()).take(60).collect();
    let name = if name.is_empty() { "An app".to_string() } else { name };
    let client_id = format!("dbc_{}", uuid::Uuid::new_v4().simple());
    if let Err(e) = st.store.add_oauth_client(&client_id, &name, &uris) {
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
        _ => return Err(error_page(st, session, "The app asking is not registered here.")),
    };
    let redirect_uri = match get("redirect_uri") {
        Some(uri) if registered(&client.redirect_uris, uri) => uri.to_string(),
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        _ => return Err(error_page(st, session, "The app asked to be answered at an address it did not register.")),
    };
    let state = get("state").map(str::to_string);
    let fail = |error: &str, description: &str| Err(back_to(&redirect_uri, &[("error", error), ("error_description", description)], state.as_deref()));
    if get("response_type") != Some("code") {
        return fail("unsupported_response_type", "Only response_type=code.");
    }
    let challenge = match (get("code_challenge"), get("code_challenge_method")) {
        (Some(c), Some("S256")) if (43..=128).contains(&c.len()) => c.to_string(),
        _ => return fail("invalid_request", "PKCE is required: code_challenge with code_challenge_method=S256."),
    };
    let mut params = BTreeMap::new();
    for k in CARRIED {
        if let Some(v) = get(k) {
            params.insert(k.to_string(), v.to_string());
        }
    }
    params.insert("redirect_uri".into(), redirect_uri.clone());
    Ok(Asked { client_name: client.name, redirect_uri, challenge, state, params })
}

/// This request's own address, to come back to after signing in.
fn here(params: &BTreeMap<String, String>) -> String {
    let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode_query_value(v))).collect();
    format!("/oauth/authorize?{}", query.join("&"))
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
    let Some(mut session) = session else { return redirect(&with_next("/sign-in", &back)) };
    // No screen for names: a new person's handle is picked from their address.
    if session.account.handle.is_none() {
        match hosted::pick_handle(&st, &session.account) {
            Ok(handle) => session.account.handle = Some(handle),
            Err(e) => return e.into_response(),
        }
    }
    let standing = match Standing::load(&st, session.account.id) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    if !standing.manages() {
        return redirect(&with_next("/settings/allow", &back));
    }
    choose_page(&st, &session, &asked, "", StatusCode::OK)
}

fn choose_page(st: &AppState, session: &Session, asked: &Asked, error: &str, status: StatusCode) -> Response {
    let handle = session.account.handle.clone().unwrap_or_default();
    // Each agent says which apps it is already used from, so two of a like
    // name can be told apart. The one used from this same app comes first
    // and is picked; otherwise a new agent is.
    let listed = hosted::hosted_agents(st, session.account.id).and_then(|agents| {
        let mut listed = Vec::new();
        for a in &agents {
            let mut apps = st.store.agent_client_names(a.id)?;
            if apps.is_empty() {
                apps.push(a.label.clone());
            }
            let same = apps.iter().any(|n| *n == asked.client_name);
            listed.push((same, json!({ "id": a.id, "display": a.display, "identity": a.identity, "apps": apps.join(", ") })));
        }
        Ok(listed)
    });
    let mut listed = match listed {
        Ok(l) => l,
        Err(e) => return e.into_response(),
    };
    listed.sort_by_key(|(same, _)| !*same);
    let picked = listed.first().filter(|(same, _)| *same).map(|(_, a)| a["id"].clone()).unwrap_or(json!("new"));
    let agents: Vec<Value> = listed.into_iter().map(|(_, a)| a).collect();
    let (_, new_display, new_identity) = match hosted::next_name(st, &handle, &asked.client_name) {
        Ok(n) => n,
        Err(e) => return e.into_response(),
    };
    let mut vars = Map::new();
    vars.insert("view".into(), json!("choose"));
    vars.insert("csrf".into(), json!(session.csrf));
    vars.insert("params".into(), json!(asked.params));
    vars.insert("client".into(), json!(asked.client_name));
    vars.insert("agents".into(), json!(agents));
    vars.insert("picked".into(), picked);
    vars.insert("new_display".into(), json!(new_display));
    vars.insert("new_identity".into(), json!(new_identity));
    vars.insert("error".into(), json!(error));
    let title = format!("Connect {}", asked.client_name);
    match st.views.page("pages/authorize.html", &title, nav_for(st, "agents", Some(session)), &st.config.origin, vars) {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /oauth/authorize   (form: the carried parameters, csrf, agent, answer)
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
    let Some(session) = session.filter(|s| s.account.handle.is_some()) else {
        return redirect(&with_next("/sign-in", &here(&asked.params)));
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    if form.get("answer").map(String::as_str) != Some("allow") {
        return back_to(&asked.redirect_uri, &[("error", "access_denied"), ("error_description", "The person did not allow it.")], asked.state.as_deref());
    }
    let standing = match Standing::load(&st, session.account.id) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    if !standing.manages() {
        return redirect(&with_next("/settings/allow", &here(&asked.params)));
    }
    let agent = match form.get("agent").map(String::as_str) {
        Some("new") | None => match hosted::make(&st, &session.account, &standing, &asked.client_name).await {
            Ok(agent) => {
                hosted::starter_credit(&st, &session.account, &standing).await;
                agent
            }
            Err(NotMade::NotAllowed) => return redirect(&with_next("/settings/allow", &here(&asked.params))),
            Err(NotMade::Unreachable) => {
                return choose_page(
                    &st,
                    &session,
                    &asked,
                    "Your identity provider could not be reached to make the agent. Nothing was connected. Try again in a moment.",
                    StatusCode::BAD_GATEWAY,
                )
            }
            Err(NotMade::Failed(e)) => return e.into_response(),
        },
        Some(id) => {
            let chosen = id.parse::<i64>().ok().and_then(|id| hosted::hosted_agents(&st, session.account.id).ok()?.into_iter().find(|a| a.id == id));
            match chosen {
                Some(agent) => agent,
                None => return choose_page(&st, &session, &asked, "That agent can't be connected any more. Choose another.", StatusCode::CONFLICT),
            }
        }
    };
    let code = new_secret();
    let issued = OAuthCode {
        client_id: form.get("client_id").cloned().unwrap_or_default(),
        account_id: session.account.id,
        agent_id: agent.id,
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

fn issue(st: &AppState, client_id: &str, account_id: i64, agent_id: i64) -> Result<Response, AppError> {
    let now = st.now();
    let (access, refresh) = (new_secret(), new_secret());
    st.store.add_oauth_token(&hash(&access), "access", client_id, account_id, agent_id, now, now + ACCESS_TTL_SECS)?;
    st.store.add_oauth_token(&hash(&refresh), "refresh", client_id, account_id, agent_id, now, now + REFRESH_TTL_SECS)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": ACCESS_TTL_SECS,
            "refresh_token": refresh,
            "scope": SCOPE,
        })),
    )
        .into_response())
}

/// The agent a token is for may still be run: connected and hosted.
fn agent_live(st: &AppState, agent_id: i64) -> Result<bool, AppError> {
    Ok(st.store.agent(agent_id)?.is_some_and(|a| a.hosted() && a.state == crate::store::AGENT_CONNECTED))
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
    let now = st.now();
    match get("grant_type") {
        Some("authorization_code") => {
            let (Some(code), Some(verifier)) = (get("code"), get("code_verifier")) else {
                return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "code and code_verifier are required."));
            };
            let Some(issued) = st.store.use_oauth_code(&hash(code), now)? else {
                return invalid_grant("The code is not live: it was used, or ran out.");
            };
            if issued.client_id != client_id || get("redirect_uri").is_some_and(|r| r != issued.redirect_uri) {
                return invalid_grant("The code was issued to another client or redirect.");
            }
            if !pkce_ok(verifier, &issued.challenge) {
                return invalid_grant("The code_verifier does not match the code_challenge.");
            }
            if !agent_live(st, issued.agent_id)? {
                return invalid_grant("The agent can't be run any more.");
            }
            issue(st, client_id, issued.account_id, issued.agent_id)
        }
        Some("refresh_token") => {
            let Some(refresh) = get("refresh_token") else {
                return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "refresh_token is required."));
            };
            let h = hash(refresh);
            let Some(live) = st.store.oauth_token(&h, "refresh", now)? else {
                return invalid_grant("The refresh token is not live: it was used, withdrawn or ran out.");
            };
            if live.client_id != client_id {
                return invalid_grant("The refresh token was issued to another client.");
            }
            if !st.store.revoke_oauth_token(&h, now)? {
                return invalid_grant("The refresh token was used meanwhile.");
            }
            if !agent_live(st, live.agent_id)? {
                return invalid_grant("The agent can't be run any more.");
            }
            issue(st, client_id, live.account_id, live.agent_id)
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
    }

    #[test]
    fn a_loopback_redirect_matches_on_any_port() {
        let uris = vec!["http://localhost:4000/callback".to_string(), "https://app.example/cb".to_string()];
        assert!(registered(&uris, "http://localhost:51234/callback"));
        assert!(!registered(&uris, "http://localhost:51234/other"));
        assert!(!registered(&uris, "http://127.0.0.1:4000/callback"));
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
