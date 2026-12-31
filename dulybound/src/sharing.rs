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
//! `kept_until` (UNIX seconds), once the deal is over: when its details are
//! deleted, everywhere.
//!
//! Each call carries everything the agent can read of the deal: it replaces
//! what was sent before.
//!
//! How much is kept is limited (`config::Caps`): of one deal, of all of a
//! person's, and how many deals an agent may share that the public index does
//! not know. It knows a deal only once its payment is approved, so there are
//! honest ones; what is shared of a deal it never comes to know goes after a
//! few days ([`sweep`]).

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
use crate::config::days;
use crate::indexer::IndexError;
use crate::lookups::{self, Which};
use crate::store::{Account, Agent, NewShare, ShareCaps, Sharing, AGENT_CONNECTED};

const SHARES_PER_MINUTE: u32 = 120;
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
        Ok((agent, account, req)) => keep(&st, &agent, &account, &req).await,
        Err(refused) => refused,
    }
}

/// Keep what an agent shares of a deal.
pub(crate) async fn keep(st: &AppState, agent: &Agent, account: &Account, req: &Value) -> Response {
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
    let answer = match store(st, agent, account, deal, terms, entries, req["kept_until"].as_i64()).await {
        Ok(answer) => answer,
        Err(e) => return e.into_response(),
    };
    let caps = &st.config.caps;
    match answer {
        Kept::Sharing(Sharing::Kept) => Json(json!({ "ok": true })).into_response(),
        Kept::Sharing(Sharing::TooLarge) => {
            let most = format!("At most {} KiB is kept of a deal, its terms and entries together. Nothing was kept of this call.", caps.share_bytes / 1024);
            no(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "agent", &most)
        }
        Kept::Sharing(Sharing::Full) => {
            tracing::warn!(account = account.id, agent = agent.id, "an account's shared deals are full");
            let most = format!("This person's agents have shared {} MB, the most that is kept. Nothing was kept of this call.", caps.account_share_bytes / 1_000_000);
            no(StatusCode::PAYLOAD_TOO_LARGE, "account_full", "nobody", &most)
        }
        Kept::Sharing(Sharing::TooManyUnknown) => {
            let most = format!("This agent has shared {} deals that are not on the public record yet, the most there may be. Share this one once its payment is approved.", caps.unknown_shares);
            no(StatusCode::TOO_MANY_REQUESTS, "too_many_unknown", "later", &most)
        }
        Kept::NotTold => no(StatusCode::SERVICE_UNAVAILABLE, "record_unavailable", "later", "The record could not be read just now. Nothing was kept. Try again in a moment."),
    }
}

enum Kept {
    Sharing(Sharing),
    /// Whether the index knows the deals could not be told.
    NotTold,
}

/// The index is asked only when the agent has shared as many deals as it may
/// that were not known: some may be by now.
async fn store(st: &AppState, agent: &Agent, account: &Account, deal: &str, terms: Option<&Value>, entries: &Value, kept_until: Option<i64>) -> Result<Kept, AppError> {
    let caps = &st.config.caps;
    let most = ShareCaps { deal: caps.share_bytes, account: caps.account_share_bytes, unknown: caps.unknown_shares };
    let add = |known: bool| st.store.add_share(&NewShare { agent_id: agent.id, account_id: account.id, deal, terms, entries, known, kept_until, now: st.now() }, &most);
    let first = add(false)?;
    if first != Sharing::TooManyUnknown {
        return Ok(Kept::Sharing(first));
    }
    let unknown = st.store.unknown_shares_of(agent.id)?;
    let answers = lookups::deals(st, unknown.iter().map(String::as_str).chain([deal]), Which::Due).await;
    for (id, _) in answers.iter().filter(|(_, a)| a.is_ok()) {
        st.store.share_known(id)?;
    }
    let again = add(answers.get(deal).is_some_and(Result::is_ok))?;
    let down = answers.values().any(|a| matches!(a, Err(e) if *e != IndexError::NotFound));
    Ok(if again == Sharing::TooManyUnknown && down { Kept::NotTold } else { Kept::Sharing(again) })
}

/// Deletes what was shared of a deal the index still does not know, some days
/// after it was first shared. An index that does not answer, or has not read
/// the record of late, says nothing of any deal.
pub async fn sweep(st: &AppState) {
    if let Err(e) = sweep_unknown(st).await {
        tracing::error!("deleting what was shared of deals nobody knows: {e}");
    }
}

async fn sweep_unknown(st: &AppState) -> Result<(), AppError> {
    let until = st.now() - days(st.config.caps.unknown_share_days);
    let mut dropped = 0;
    loop {
        let ids = st.store.unknown_shares(until, lookups::MOST_A_PASS)?;
        if ids.is_empty() || lookups::read_to(st).await.is_none_or(|at| at < st.now() - 3600) {
            break;
        }
        let answers = lookups::deals(st, ids.iter().map(String::as_str), Which::Now).await;
        for (id, answer) in &answers {
            match answer {
                Ok(_) => st.store.share_known(id)?,
                Err(IndexError::NotFound) => dropped += st.store.drop_unknown_share(id, until)?,
                Err(_) => {}
            }
        }
        // It failed to answer for some: the next time, then.
        if answers.len() < ids.len() || answers.values().any(|a| matches!(a, Err(e) if *e != IndexError::NotFound)) {
            break;
        }
    }
    if dropped > 0 {
        tracing::info!("{dropped} shares of deals that never came to be deleted");
    }
    Ok(())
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
