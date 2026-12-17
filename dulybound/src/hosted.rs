//! Hosted agents: agents Dulybound runs for a person.
//!
//! A hosted agent is a managed agent like any other (`handle+name@<handle
//! domain>`, registered at the person's registry under the manager grant),
//! except that Dulybound made its device key and keeps it, sealed with
//! XChaCha20-Poly1305 under `DULYBOUND_AGENT_KEYS_KEY` (the identity is the
//! associated data, so a sealed key moved to another row does not open).
//! Holding the key gives Dulybound no new power: it is already the identity
//! provider for the address and the manager holding the agent's grants.
//!
//! dulybound-mcp (the hosted connector) runs the agent's tools. It holds an
//! OAuth access token (`oauth.rs`) for each client connected to an agent,
//! and turns it into the agent with the internal call here:
//!
//!   * `POST /internal/mcp/agent  { token }` with `Authorization: Bearer
//!     <DULYBOUND_MCP_SECRET>` → `{ agent_id, identity, display, device_key,
//!     credentials }`: `credentials` is what `/api/agents/credentials` answers
//!     (an identity file is made from it as the agent SDK's `fromCredentials`
//!     makes one), `device_key` the agent's key in the SDK's stored form.
//!     A token that is not live: 401 `invalid_token`. An agent that may not
//!     act (paused, cut off, removed, not allowed): 403 with its `reason`.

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

/// The name, display name and address a new agent for this app would get:
/// `sam+claude-code`, "Sam's Claude Code"; then `-2`, " 2"… A name is never
/// used twice, even one cut off or removed.
pub fn next_name(st: &AppState, handle: &str, client: &str) -> Result<(String, String, String), AppError> {
    let base = crate::connect::agent_name(&client_word(client).replace('.', "")).unwrap_or_else(|_| "agent".into());
    let base_display = display_name(handle, client);
    for n in 1..=50 {
        let (name, display) = match n {
            1 => (base.clone(), base_display.clone()),
            n => (format!("{base}-{n}"), format!("{base_display} {n}")),
        };
        let identity = format!("{handle}+{name}@{}", st.config.handle_domain);
        if st.store.agent_by_identity(&identity)?.is_none() {
            return Ok((name, display, identity));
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

/// Make a hosted agent for `account`, named from `client` (the OAuth
/// client's name): its key, sealed; its registration; its row.
pub async fn make(st: &AppState, account: &Account, standing: &Standing, client: &str) -> Result<Agent, NotMade> {
    let handle = account.handle.clone().ok_or_else(|| AppError::Internal("an account without a handle".into()))?;
    let owner = format!("{handle}@{}", st.config.handle_domain);
    let (name, display, identity) = next_name(st, &handle, client)?;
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
    let detail = format!("Connected from {client}. Dulybound keeps its key. {}", limits::describe(limits::HIRING, &limits));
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

/// Test credit for a new person's first hosted agent, through `pay:fund`.
pub const STARTER_CREDIT_CENTS: u64 = 10_00;

/// Add the starter credit, once: when this is the account's first agent of
/// any kind. A refusal or an unreachable paymaster is logged, not shown:
/// the person can still add credit on Money.
pub async fn starter_credit(st: &AppState, account: &Account, standing: &Standing) {
    match st.store.agents(account.id) {
        Ok(agents) if agents.len() == 1 => {}
        _ => return,
    }
    let Some(grant) = standing.money().filter(|g| g.carries(manager::PAY_FUND)) else { return };
    let presentation = match manager::paymaster_presentation(st, grant) {
        Ok(p) => p,
        Err(e) => return tracing::warn!("starter credit: no presentation: {e:?}"),
    };
    match st.paymaster.fund(&presentation, STARTER_CREDIT_CENTS).await {
        Ok(_) => {
            st.forget_status(account.id);
            let by = format!("@{}", account.handle.as_deref().unwrap_or_default());
            let name = crate::my_agents::paymaster_name(st).await;
            let what = format!("Added {} of test credit", limits::dollars(STARTER_CREDIT_CENTS));
            if let Err(e) = st.store.add_history(account.id, None, &what, &format!("At {name}, to start."), &by) {
                tracing::warn!("starter credit: history: {e}");
            }
        }
        Err(e) => tracing::warn!("starter credit was not added: {e:?}"),
    }
}

/// A person's hosted agents that can still act (connected).
pub fn hosted_agents(st: &AppState, account_id: i64) -> Result<Vec<Agent>, AppError> {
    Ok(st.store.agents(account_id)?.into_iter().filter(|a| a.hosted() && a.state == AGENT_CONNECTED).collect())
}

// --------------------------------------------------------------------------
// POST /internal/mcp/agent  { token }
// --------------------------------------------------------------------------

fn secret_ok(st: &AppState, headers: &HeaderMap) -> bool {
    let Some(secret) = st.config.mcp_secret.as_deref() else { return false };
    let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default();
    given.len() == secret.len() && given.bytes().zip(secret.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Deserialize)]
pub struct AgentReq {
    pub token: String,
}

fn refused(status: StatusCode, error: &str, detail: &str) -> Response {
    (status, Json(json!({ "error": error, "detail": detail }))).into_response()
}

pub async fn internal_agent(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<AgentReq>) -> Response {
    if !secret_ok(&st, &headers) {
        return refused(StatusCode::UNAUTHORIZED, "unauthorized", "This call is for dulybound-mcp.");
    }
    if !st.allow_api_call("internal-agent", AGENT_CALLS_PER_MINUTE) {
        return AppError::TooManyRequests.into_response();
    }
    match agent_for_token(&st, &req.token).await {
        Ok(answer) => answer,
        Err(e) => e.into_response(),
    }
}

async fn agent_for_token(st: &AppState, token: &str) -> Result<Response, AppError> {
    let Some(live) = st.store.oauth_token(&crate::oauth::hash(token), "access", st.now())? else {
        return Ok(refused(StatusCode::UNAUTHORIZED, "invalid_token", "The token is not live: it ran out or was withdrawn."));
    };
    let agent = st.store.agent(live.agent_id)?.ok_or_else(|| AppError::Internal("a token without an agent".into()))?;
    let key = agent_key(st, &agent)?;
    match crate::connect::credentials(st, &agent).await? {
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
