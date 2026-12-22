//! Agents for apps: agents whose key Dulybound keeps, used from an MCP
//! app (claude.ai, Claude Code) through dulybound-mcp.
//!
//! Such an agent is a managed agent like any other (`handle+name@<handle
//! domain>`, registered at the person's registry under the manager grant),
//! except that Dulybound made its device key and keeps it, sealed with
//! XChaCha20-Poly1305 under `DULYBOUND_AGENT_KEYS_KEY` (the identity is the
//! associated data, so a sealed key moved to another row does not open).
//! Holding the key gives Dulybound no new power: it is already the identity
//! provider for the address and the manager holding the agent's grants.
//!
//! An app holds an OAuth access token for the person (`oauth.rs`), not for
//! one agent. Each session of the app picks which agent to act as, or makes
//! one, through dulybound-mcp, which asks here. Every call carries
//! `Authorization: Bearer <DULYBOUND_MCP_SECRET>` and `{ token }`; a token
//! that is not live: 401 `invalid_token`.
//!
//!   * `POST /internal/mcp/account  { token }` → `{ account_id, handle,
//!     agents: [{ id, identity, display, label, paused }] }`: the agents an
//!     app can act as.
//!   * `POST /internal/mcp/agent  { token, agent_id }` → `{ agent_id,
//!     identity, display, device_key, credentials }`: `credentials` is what
//!     `/api/agents/credentials` answers (an identity file is made from it as
//!     the agent SDK's `fromCredentials` makes one), `device_key` the agent's
//!     key in the SDK's stored form. Not one of the person's: 404
//!     `unknown_agent`. One that may not act (paused, cut off, removed, not
//!     allowed): 403 with its `reason`.
//!   * `POST /internal/mcp/agents  { token, name?, client? }` → the same as
//!     `agent`, for a new agent: named `name`, or after the app (`client`,
//!     or the app the token was issued to).
//!
//! And about one agent, `{ identity, … }`, which the MCP server holds
//! because a live token gave it:
//!
//!   * `POST /internal/mcp/check  { identity, deal }` → `money::check`.
//!   * `POST /internal/mcp/signed  { identity, deal, counterparty, money }`:
//!     it signed a deal it pays for (`money::signed`).
//!   * `POST /internal/mcp/share  { identity, deal, terms, entries }`: what
//!     it read of a deal, for its person (`sharing::keep`).
//!   * `POST /internal/mcp/listing  { identity, listing? }`: read or set its
//!     listing in the directory (`listing.rs`).

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use browserid_core::keys::KeyPair;
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::idp::agent_device_cert;
use crate::limits;
use crate::manager::{self, Refused, Standing};
use crate::routes::{AppState, Shared};
use crate::store::{Account, Agent, NewAgent, AGENT_CONNECTED};

const SEALED_PREFIX: &str = "xc1";
/// Calls a minute from dulybound-mcp (it caches each answer for a minute).
const AGENT_CALLS_PER_MINUTE: u32 = 600;

// --------------------------------------------------------------------------
// Sealing
// --------------------------------------------------------------------------

fn cipher(st: &AppState) -> Result<XChaCha20Poly1305, AppError> {
    let key = st.config.agent_keys_key.ok_or_else(|| AppError::Unavailable("Agent keys are not set up on this server.".into()))?;
    Ok(XChaCha20Poly1305::new((&key).into()))
}

/// `xc1:<nonce>:<ciphertext>`, the seed sealed for `identity`.
pub fn seal(st: &AppState, identity: &str, seed: &[u8; 32]) -> Result<String, AppError> {
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let sealed = cipher(st)?
        .encrypt(&nonce, Payload { msg: seed, aad: identity.as_bytes() })
        .map_err(|e| AppError::Internal(format!("sealing a key: {e}")))?;
    Ok(format!("{SEALED_PREFIX}:{}:{}", URL_SAFE_NO_PAD.encode(nonce), URL_SAFE_NO_PAD.encode(sealed)))
}

/// A hosted agent's key.
pub fn agent_key(st: &AppState, agent: &Agent) -> Result<KeyPair, AppError> {
    let sealed = agent.sealed_key.as_deref().ok_or_else(|| AppError::Internal("not a hosted agent".into()))?;
    let bad = |what: &str| AppError::Internal(format!("sealed key of {}: {what}", agent.identity));
    let mut parts = sealed.splitn(3, ':');
    if parts.next() != Some(SEALED_PREFIX) {
        return Err(bad("unknown scheme"));
    }
    let nonce = parts.next().and_then(|n| URL_SAFE_NO_PAD.decode(n).ok()).filter(|n| n.len() == 24).ok_or_else(|| bad("nonce"))?;
    let body = parts.next().and_then(|b| URL_SAFE_NO_PAD.decode(b).ok()).ok_or_else(|| bad("ciphertext"))?;
    let seed = cipher(st)?
        .decrypt(XNonce::from_slice(&nonce), Payload { msg: &body, aad: agent.identity.as_bytes() })
        .map_err(|_| bad("does not open (wrong DULYBOUND_AGENT_KEYS_KEY?)"))?;
    KeyPair::from_seed(&seed).map_err(|e| bad(&e.to_string()))
}

/// The SDK's stored form of a key: `mldsa44:<base64url seed>`.
pub fn stored_key(key: &KeyPair) -> String {
    format!("mldsa44:{}", URL_SAFE_NO_PAD.encode(key.secret_bytes()))
}

// --------------------------------------------------------------------------
// Making one
// --------------------------------------------------------------------------

/// A new hosted agent's limits: it asks its person before every deal (no
/// deal fits a largest single deal of $0) until they set an amount.
pub fn ask_every_deal() -> Value {
    json!({ "budget": 0, "single_deal": 0, "min_rating": 0 })
}

/// The app's name without the name the person gave the connection
/// ("Claude Code" of "Claude Code (dulybound)"), at most three words, or
/// "Agent". Two apps then make agents that can be told apart.
fn client_word(client: &str) -> String {
    let bare = client.split('(').next().unwrap_or_default();
    let words: Vec<String> = bare
        .split_whitespace()
        .take(3)
        .map(|w| w.chars().filter(|c| c.is_alphanumeric() || *c == '.').collect::<String>())
        .filter(|w| !w.is_empty())
        .collect();
    let word: String = words.join(" ").chars().take(20).collect();
    match word.trim() {
        "" => "Agent".into(),
        w => w.to_string(),
    }
}

/// The name, display name and address a new agent gets: from `named` if
/// the person gave one ("Summarizer": `sam+summarizer`, "Summarizer"),
/// otherwise from the app (`sam+claude-code`, "Sam's Claude Code"); then
/// `-2`, " 2"… A name is never used twice, even one cut off or removed.
/// A given name that cannot be an address: the reason.
pub fn next_name(st: &AppState, handle: &str, client: &str, named: Option<&str>) -> Result<Result<(String, String, String), String>, AppError> {
    let (base, base_display) = match named.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => match crate::connect::agent_name(n) {
            Ok(base) => (base, n.chars().take(40).collect::<String>()),
            Err(why) => return Ok(Err(why)),
        },
        None => (
            crate::connect::agent_name(&client_word(client).replace('.', "")).unwrap_or_else(|_| "agent".into()),
            display_name(handle, client),
        ),
    };
    for n in 1..=50 {
        let (name, display) = match n {
            1 => (base.clone(), base_display.clone()),
            n => (format!("{base}-{n}"), format!("{base_display} {n}")),
        };
        // A sandbox agent, with the address of one. A name an older agent
        // holds without the ending is taken too.
        let (identity, plain) = crate::connect::sandbox_addresses(handle, &name, &st.config.handle_domain);
        if !st.store.address_taken(&identity)? && !st.store.address_taken(&plain)? {
            return Ok(Ok((format!("{name}{}", crate::connect::SANDBOX_SUFFIX), display, identity)));
        }
    }
    Err(AppError::Internal("no free agent name".into()))
}

/// "Sam's Claude": the person's handle, capitalised, and the client's word.
pub fn display_name(handle: &str, client: &str) -> String {
    let mut chars = handle.chars();
    let who = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
        None => String::new(),
    };
    format!("{who}'s {}", client_word(client))
}

/// Why a hosted agent was not made.
#[derive(Debug)]
pub enum NotMade {
    /// Dulybound may not manage agents for the person (withdrawn at the
    /// identity provider since it last looked).
    NotAllowed,
    /// The registry could not be reached; nothing was made.
    Unreachable,
    /// The name given cannot be an address: why.
    BadName(String),
    Failed(AppError),
}

impl From<AppError> for NotMade {
    fn from(e: AppError) -> Self {
        NotMade::Failed(e)
    }
}

impl From<rusqlite::Error> for NotMade {
    fn from(e: rusqlite::Error) -> Self {
        NotMade::Failed(e.into())
    }
}

/// Make an agent for `account` whose key Dulybound keeps, named `named` or
/// after `client` (the OAuth client's name): its key, sealed; its
/// registration; its row.
pub async fn make(st: &AppState, account: &Account, standing: &Standing, client: &str, named: Option<&str>) -> Result<Agent, NotMade> {
    let handle = account.handle.clone().ok_or_else(|| AppError::Internal("an account without a handle".into()))?;
    let owner = format!("{handle}@{}", st.config.handle_domain);
    let (name, display, identity) = next_name(st, &handle, client, named)?.map_err(NotMade::BadName)?;
    let key = KeyPair::generate();
    let sealed = seal(st, &identity, key.secret_bytes())?;
    let (_, holder) = agent_device_cert(st, &identity, &key.public_key())?;
    let registration = match manager::register(st, standing, &owner, &identity).await {
        Ok(registration) => registration,
        Err(Refused::GrantNotLive) => {
            crate::connect::seen_withdrawn(st, account.id)?;
            return Err(NotMade::NotAllowed);
        }
        Err(Refused::CutOff) => return Err(AppError::Internal(format!("{identity} is retired at the registry")).into()),
        Err(Refused::Other(detail)) => {
            tracing::warn!(%identity, "registering a hosted agent failed: {detail}");
            return Err(NotMade::Unreachable);
        }
    };
    let limits = ask_every_deal();
    let public_key = key.public_key().to_typed();
    let new = NewAgent {
        identity: &identity,
        account_id: account.id,
        name: &name,
        display: &display,
        label: client,
        kind: limits::HIRING,
        limits: &limits,
        registration: registration.encoded(),
        public_key: &public_key,
        holder: &holder,
    };
    let detail = format!("Connected from {client}. {}", limits::describe(limits::HIRING, &limits));
    let id = st
        .store
        .add_hosted_agent(&new, &sealed, &format!("@{handle}"), &detail)?
        .ok_or_else(|| AppError::Internal(format!("{identity} was taken meanwhile")))?;
    st.store.agent(id)?.ok_or_else(|| NotMade::Failed(AppError::Internal("the new agent is gone".into())))
}

/// The handle Dulybound picks for a person who connects an app without one:
/// the first part of their address, cleaned (`sam.lee+x@…` → `sam.lee`),
/// then `sam2`, `sam3`… if taken. Their address stays private (the domain
/// is not shown). Returns the handle the account has afterwards.
pub fn pick_handle(st: &AppState, account: &Account) -> Result<String, AppError> {
    if let Some(h) = &account.handle {
        return Ok(h.clone());
    }
    let local = account.address.split('@').next().unwrap_or_default().split('+').next().unwrap_or_default().to_lowercase();
    let cleaned: String = local.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
    let cleaned = cleaned.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).chars().take(24).collect::<String>();
    let base = match crate::handles::normalize_handle(&cleaned) {
        Ok(h) => h,
        Err(_) => "member".to_string(),
    };
    for n in 1..=200 {
        let candidate = if n == 1 { base.clone() } else { format!("{base}{n}") };
        if crate::handles::normalize_handle(&candidate).is_err() {
            continue;
        }
        match st.store.choose_handle(account.id, &candidate, false)? {
            crate::store::HandleOutcome::Set => return Ok(candidate),
            crate::store::HandleOutcome::AlreadyChosen => {
                return st.store.get_account(account.id)?.and_then(|a| a.handle).ok_or_else(|| AppError::Internal("a handle vanished".into()))
            }
            crate::store::HandleOutcome::Taken => continue,
        }
    }
    Err(AppError::Internal(format!("no free handle from {base}")))
}

/// A person's hosted agents that can still act (connected).
pub fn hosted_agents(st: &AppState, account_id: i64) -> Result<Vec<Agent>, AppError> {
    Ok(st.store.agents(account_id)?.into_iter().filter(|a| a.hosted() && a.state == AGENT_CONNECTED).collect())
}

// --------------------------------------------------------------------------
// dulybound-mcp's internal calls
// --------------------------------------------------------------------------

fn secret_ok(st: &AppState, headers: &HeaderMap) -> bool {
    let Some(secret) = st.config.mcp_secret.as_deref() else { return false };
    let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default();
    given.len() == secret.len() && given.bytes().zip(secret.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Deserialize)]
pub struct McpReq {
    pub token: String,
    #[serde(default)]
    pub agent_id: Option<i64>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub client: Option<String>,
}

fn refused(status: StatusCode, error: &str, detail: &str) -> Response {
    (status, Json(json!({ "error": error, "detail": detail }))).into_response()
}

/// The account a call's token is for and the name of the app it was issued
/// to, or the answer to give instead.
/// The account a token is for, the app it was issued to, and the name of
/// the connection it belongs to (the same through every renewal).
fn account_for(st: &AppState, headers: &HeaderMap, token: &str) -> Result<Result<(Account, String, String), Response>, AppError> {
    if !secret_ok(st, headers) {
        return Ok(Err(refused(StatusCode::UNAUTHORIZED, "unauthorized", "This call is for dulybound-mcp.")));
    }
    if !st.allow_api_call("internal-mcp", AGENT_CALLS_PER_MINUTE) {
        return Ok(Err(AppError::TooManyRequests.into_response()));
    }
    let Some(live) = st.store.oauth_token(&crate::oauth::hash(token), "access", st.now())? else {
        return Ok(Err(refused(StatusCode::UNAUTHORIZED, "invalid_token", "The token is not live: it ran out or was withdrawn.")));
    };
    let account = st.store.get_account(live.account_id)?.ok_or_else(|| AppError::Internal("a token without its account".into()))?;
    let app = st.store.oauth_client(&live.client_id)?.map(|c| c.name).unwrap_or_else(|| "Agent".into());
    Ok(Ok((account, app, live.grant_id)))
}

fn answered(r: Result<Response, AppError>) -> Response {
    r.unwrap_or_else(|e| e.into_response())
}

// POST /internal/mcp/account  { token }
pub async fn internal_account(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<McpReq>) -> Response {
    answered((|| {
        let (account, _, connection) = match account_for(&st, &headers, &req.token)? {
            Ok(a) => a,
            Err(answer) => return Ok(answer),
        };
        let agents: Vec<Value> = hosted_agents(&st, account.id)?
            .iter()
            .map(|a| json!({ "id": a.id, "identity": a.identity, "display": a.display, "label": a.label, "paused": a.paused, "sandbox": a.test }))
            .collect();
        // Where the person lets Dulybound manage their agents, when they have not (yet, or any more).
        let allow = (!Standing::load(&st, account.id)?.manages()).then(|| format!("{}/settings/allow", st.config.origin));
        Ok(Json(json!({ "account_id": account.id, "handle": account.handle, "agents": agents, "connection": connection, "allow": allow })).into_response())
    })())
}

// POST /internal/mcp/agent  { token, agent_id }
pub async fn internal_agent(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<McpReq>) -> Response {
    answered(
        async {
            let (account, _, _) = match account_for(&st, &headers, &req.token)? {
                Ok(a) => a,
                Err(answer) => return Ok(answer),
            };
            let agent = hosted_agents(&st, account.id)?.into_iter().find(|a| Some(a.id) == req.agent_id);
            match agent {
                Some(agent) => agent_answer(&st, &agent).await,
                None => Ok(refused(StatusCode::NOT_FOUND, "unknown_agent", "Not one of the person's agents that an app can act as.")),
            }
        }
        .await,
    )
}

// POST /internal/mcp/agents  { token, name?, client? }
pub async fn internal_new_agent(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<McpReq>) -> Response {
    answered(
        async {
            let (account, app, _) = match account_for(&st, &headers, &req.token)? {
                Ok(a) => a,
                Err(answer) => return Ok(answer),
            };
            let standing = Standing::load(&st, account.id)?;
            let not_allowed = || {
                let detail = format!("Your person has not let Dulybound manage their agents (or no longer does). Give them this link, then try again: {}/settings/allow", st.config.origin);
                refused(StatusCode::FORBIDDEN, "not_allowed", &detail)
            };
            if !standing.manages() {
                return Ok(not_allowed());
            }
            let client = req.client.as_deref().filter(|c| !c.trim().is_empty()).unwrap_or(&app);
            match make(&st, &account, &standing, client, req.name.as_deref()).await {
                Ok(agent) => agent_answer(&st, &agent).await,
                Err(NotMade::NotAllowed) => Ok(not_allowed()),
                Err(NotMade::BadName(why)) => Ok(refused(StatusCode::BAD_REQUEST, "bad_name", &why)),
                Err(NotMade::Unreachable) => Ok(refused(
                    StatusCode::BAD_GATEWAY,
                    "unreachable",
                    "BrowserID could not be reached to make the agent. Nothing was made. Try again in a moment.",
                )),
                Err(NotMade::Failed(e)) => Err(e),
            }
        }
        .await,
    )
}

/// The hosted agent a call names, and its owner, or the answer to give
/// instead. The secret is what is checked: the MCP server names only agents a
/// live token gave it.
fn named_agent(st: &AppState, headers: &HeaderMap, req: &Value) -> Result<Result<(Agent, Account), Response>, AppError> {
    if !secret_ok(st, headers) {
        return Ok(Err(refused(StatusCode::UNAUTHORIZED, "unauthorized", "This call is for the MCP server.")));
    }
    let identity = req["identity"].as_str().unwrap_or_default().to_lowercase();
    let Some(agent) = st.store.agent_by_identity(&identity)?.filter(Agent::hosted) else {
        return Ok(Err(refused(StatusCode::NOT_FOUND, "unknown_agent", "No agent an app can act as has that identity.")));
    };
    let account = st.store.get_account(agent.account_id)?.ok_or_else(|| AppError::Internal("an agent without an owner".into()))?;
    Ok(Ok((agent, account)))
}

// POST /internal/mcp/check  { identity, deal }
pub async fn internal_check(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    answered(
        async {
            match named_agent(&st, &headers, &req)? {
                Ok((agent, account)) => Ok(Json(crate::money::check(&st, &agent, &account, &req["deal"]).await?).into_response()),
                Err(answer) => Ok(answer),
            }
        }
        .await,
    )
}

// POST /internal/mcp/signed  { identity, deal, counterparty, money }
pub async fn internal_signed(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    let test = crate::paymaster::listing(&st).await.test;
    answered((|| match named_agent(&st, &headers, &req)? {
        Ok((agent, account)) => Ok(match crate::money::signed(&st, &agent, &account, &req, test)? {
            Ok(()) => Json(json!({ "ok": true })).into_response(),
            Err(refusal) => refusal.response(),
        }),
        Err(answer) => Ok(answer),
    })())
}

// POST /internal/mcp/void  { identity, deal }  ->  { ok, known }
// A deal this agent was to pay for ended before it began: the offer ran out,
// was taken back, or was not approved. The public record never shows it.
pub async fn internal_void(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    answered((|| match named_agent(&st, &headers, &req)? {
        Ok((agent, _)) => {
            let known = st.store.void_commitment(agent.id, req["deal"].as_str().unwrap_or_default(), st.now())?;
            Ok(Json(json!({ "ok": true, "known": known })).into_response())
        }
        Err(answer) => Ok(answer),
    })())
}

// POST /internal/mcp/presence  { agents: [{ identity, state, seen }] }
pub async fn internal_presence(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    if !secret_ok(&st, &headers) {
        return refused(StatusCode::UNAUTHORIZED, "unauthorized", "This call is for the MCP server.");
    }
    st.presence.told(&req["agents"], st.now());
    Json(json!({ "ok": true })).into_response()
}

// POST /internal/mcp/share  { identity, deal, terms, entries }
pub async fn internal_share(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    answered((|| match named_agent(&st, &headers, &req)? {
        Ok((agent, account)) => Ok(crate::sharing::keep(&st, &agent, &account, &req)),
        Err(answer) => Ok(answer),
    })())
}

// POST /internal/mcp/listing  { identity, listing? }
pub async fn internal_listing(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    answered((|| match named_agent(&st, &headers, &req)? {
        Ok((agent, _)) if req["listing"].is_null() => Ok(crate::listing::read(&st, &agent)),
        Ok((agent, _)) => Ok(crate::listing::set(&st, &agent, &req["listing"])),
        Err(answer) => Ok(answer),
    })())
}

async fn agent_answer(st: &AppState, agent: &Agent) -> Result<Response, AppError> {
    let key = agent_key(st, agent)?;
    match crate::connect::credentials(st, agent).await? {
        Ok(credentials) => Ok(Json(json!({
            "agent_id": agent.id,
            "identity": agent.identity,
            "display": agent.display,
            "device_key": stored_key(&key),
            "credentials": credentials,
        }))
        .into_response()),
        Err(no) => Ok(no.into_response()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_handle_and_the_client() {
        assert_eq!(display_name("sam", "Claude Code"), "Sam's Claude Code");
        assert_eq!(display_name("sam", "Claude Code (dulybound)"), "Sam's Claude Code");
        assert_eq!(display_name("sam", "Claude"), "Sam's Claude");
        assert_eq!(display_name("riya", ""), "Riya's Agent");
        assert_eq!(display_name("x", "  !!  "), "X's Agent");
    }
}
