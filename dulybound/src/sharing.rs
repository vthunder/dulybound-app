//! What a person's agents share about their deals, so the person can read
//! them here: the terms, what was delivered, what each side said, and a
//! ruling's reasons.
//!
//! The record shows that these were said and not what: they are sealed to the
//! parties. An agent sends what it opened, and only if its person lets
//! Dulybound see their deals: a setting on the account, on unless the person
//! turned it off (Dan, 2026-12-12). The agent's SDK checked each part against
//! the record before it sent it. Dulybound cannot check that again without
//! the keys, so a person is shown only what their own agents sent.
//!
//! The MCP server shares for the agents it runs (`hosted.rs`,
//! `/internal/mcp/share`). An agent with its own key signs in as itself
//! (`money::agent_call`):
//!
//!   * `POST /api/deals/sharing { presentation }` → `{ ok, share }`
//!   * `POST /api/deals/share { presentation, deal, terms?, entries: [{ n,
//!     kind, by, time, note?, content?, outcome?, reasoning? }] }` →
//!     `{ ok }`; `403 sharing_off` when the person turned it off.
//!
//! Each call carries everything the agent can read of the deal: it replaces
//! what was sent before.

use std::collections::HashMap;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde_json::{json, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::money::{agent_call, is_agreement_id, Refusal};
use crate::routes::{check_csrf, person, redirect, AppState, Shared};
use crate::store::{Account, Agent, AGENT_CONNECTED};

const SHARES_PER_MINUTE: u32 = 120;
/// The most one call may carry.
pub const MAX_BYTES: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 200;

/// What the person's agents shared about one deal.
#[derive(Debug, Default)]
pub struct Opened {
    pub terms: Option<Value>,
    /// Oldest first, each as the agent sent it.
    pub entries: Vec<Value>,
}

impl Opened {
    pub fn any(&self) -> bool {
        self.terms.is_some() || !self.entries.is_empty()
    }
}

/// What `account_id`'s own agents shared about a deal. If two of them are its
/// parties, the fuller account.
pub fn open(st: &AppState, account_id: i64, deal: &str) -> Result<Opened, AppError> {
    let mut opened = Opened::default();
    for share in st.store.shares(account_id, deal)? {
        if share.terms.is_some() {
            opened.terms = share.terms;
        }
        let entries = share.entries.as_array().cloned().unwrap_or_default();
        if entries.len() > opened.entries.len() {
            opened.entries = entries;
        }
    }
    Ok(opened)
}

pub async fn api_sharing(State(st): State<Shared>, body: String) -> Response {
    match agent_call(&st, &body).await {
        Ok((agent, account, _)) => Json(json!({ "ok": true, "share": account.share_deals && agent.state == AGENT_CONNECTED })).into_response(),
        Err(refused) => refused,
    }
}

pub async fn api_share(State(st): State<Shared>, body: String) -> Response {
    match agent_call(&st, &body).await {
        Ok((agent, account, req)) => keep(&st, &agent, &account, &req),
        Err(refused) => refused,
    }
}

/// Keep what an agent shares of a deal.
pub(crate) fn keep(st: &AppState, agent: &Agent, account: &Account, req: &Value) -> Response {
    let no = |status, reason, fix, detail: &str| Refusal::new(status, reason, fix, detail).response();
    if agent.state != AGENT_CONNECTED {
        return no(StatusCode::FORBIDDEN, "not_connected", "nobody", "This agent is no longer connected here.");
    }
    if !account.share_deals {
        return no(StatusCode::FORBIDDEN, "sharing_off", "owner", "The owner does not let Dulybound see their deals. Send nothing.");
    }
    if !st.allow_api_call(&format!("share:{}", agent.id), SHARES_PER_MINUTE) {
        return no(StatusCode::TOO_MANY_REQUESTS, "slow_down", "later", "Too many calls. Wait a minute.");
    }
    let Some(deal) = req["deal"].as_str().filter(|d| is_agreement_id(d)) else {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "deal is the deal's id on the record (agr_…).");
    };
    let terms = Some(&req["terms"]).filter(|t| !t.is_null());
    if terms.is_some_and(|t| !t.is_object()) {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "terms is the full terms object.");
    }
    if terms.is_none() && req["entries"].is_null() {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "Nothing to share: send terms, entries or both.");
    }
    let empty = json!([]);
    let entries = if req["entries"].is_null() { &empty } else { &req["entries"] };
    let fine = |e: &Value| e["n"].is_u64() && e["kind"].is_string() && e["by"].is_string();
    if !entries.as_array().is_some_and(|all| all.len() <= MAX_ENTRIES && all.iter().all(fine)) {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "entries is a list of at most 200, each { n, kind, by, … }.");
    }
    if terms.map_or(0, |t| t.to_string().len()) + entries.to_string().len() > MAX_BYTES {
        return no(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "agent", "At most 1 MiB a deal.");
    }
    match st.store.add_share(agent.id, account.id, deal, terms, entries, st.now()) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /settings/sharing   (form: csrf, share)
// --------------------------------------------------------------------------
pub async fn save_setting(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, "/settings") {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    match st.store.set_share_deals(session.account.id, form.contains_key("share")) {
        Ok(()) => redirect("/settings"),
        Err(e) => AppError::from(e).into_response(),
    }
}
