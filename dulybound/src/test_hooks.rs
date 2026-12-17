//! Test hooks: what the e2e harness (`e2e/agents/run.mjs`) does in the
//! person's place, so that a run on staging needs nobody.
//!
//! They exist only when `DULYBOUND_TEST_HOOKS_SECRET` is set, which config
//! takes only on staging, this machine or a `.test` origin
//! (`config::test_hooks_allowed`); every call presents that secret. They act
//! only for agents whose name begins "E2E ", and only through what a person
//! does: Approve on a request (once, never raising a limit) and Add test
//! credit at a paymaster that gives it. Each shows in the account's history
//! as done by "e2e harness".
//!
//!   POST /test/requests          { agent }            -> { requests: [{ id, kind, total, counterparty }] }
//!   POST /test/requests/:id/approve                   -> { ok: true } | 409 { error }
//!   POST /test/fund              { agent, amount }    -> { ok: true } | 409 { error }
//!   POST /test/agents/remove     { agent }            -> { ok: true } | 502 { error }
//!
//! `agent` is the agent's identity (`handle+name@<handle domain>`); `amount`
//! as people type it (`"50"`, `"$12.50"`).

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::limits;
use crate::routes::{AppState, Shared};
use crate::store::Agent;

/// What the history says did it.
const BY: &str = "e2e harness";
/// Whose agents the hooks may act for.
const PREFIX: &str = "E2E ";

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/test/requests", post(open_requests))
        .route("/test/requests/:id/approve", post(approve))
        .route("/test/fund", post(fund))
        .route("/test/agents/remove", post(remove))
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

fn secret_ok(st: &AppState, headers: &HeaderMap) -> bool {
    let Some(secret) = st.config.test_hooks_secret.as_deref() else { return false };
    let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default();
    given.len() == secret.len() && given.bytes().zip(secret.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The test agent a call names, or why not.
fn test_agent(st: &AppState, identity: Option<&str>) -> Result<Agent, Response> {
    let Some(identity) = identity else { return Err(refuse(StatusCode::BAD_REQUEST, "agent is the agent's identity.")) };
    match st.store.agent_by_identity(&identity.to_lowercase()) {
        Ok(Some(agent)) if agent.display.starts_with(PREFIX) => Ok(agent),
        Ok(Some(_)) => Err(refuse(StatusCode::FORBIDDEN, "The test hooks act only for agents named \"E2E …\".")),
        Ok(None) => Err(refuse(StatusCode::NOT_FOUND, "No agent has that identity.")),
        Err(e) => Err(AppError::from(e).into_response()),
    }
}

async fn open_requests(State(st): State<Shared>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !secret_ok(&st, &headers) {
        return refuse(StatusCode::UNAUTHORIZED, "The test hooks secret is needed.");
    }
    let agent = match test_agent(&st, body["agent"].as_str()) {
        Ok(a) => a,
        Err(r) => return r,
    };
    match st.store.open_requests(agent.account_id, st.now()) {
        Ok(all) => {
            let mine: Vec<Value> = all
                .iter()
                .filter(|r| r.agent_id == agent.id)
                .map(|r| json!({ "id": r.id, "kind": r.kind, "total": r.total, "counterparty": r.counterparty }))
                .collect();
            Json(json!({ "requests": mine })).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

async fn approve(State(st): State<Shared>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if !secret_ok(&st, &headers) {
        return refuse(StatusCode::UNAUTHORIZED, "The test hooks secret is needed.");
    }
    let request = match st.store.request(id, st.now()) {
        Ok(Some(r)) => r,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "There is no such request."),
        Err(e) => return AppError::from(e).into_response(),
    };
    match st.store.agent(request.agent_id) {
        Ok(Some(agent)) if agent.display.starts_with(PREFIX) => {}
        Ok(_) => return refuse(StatusCode::FORBIDDEN, "The test hooks act only for agents named \"E2E …\"."),
        Err(e) => return AppError::from(e).into_response(),
    }
    match crate::requests::approve_once(&st, id, BY).await {
        Ok(Ok(())) => Json(json!({ "ok": true })).into_response(),
        Ok(Err(why)) => refuse(StatusCode::CONFLICT, &why),
        Err(e) => e.into_response(),
    }
}

async fn fund(State(st): State<Shared>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !secret_ok(&st, &headers) {
        return refuse(StatusCode::UNAUTHORIZED, "The test hooks secret is needed.");
    }
    let agent = match test_agent(&st, body["agent"].as_str()) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(amount) = body["amount"].as_str().and_then(limits::parse_money).filter(|a| *a > 0) else {
        return refuse(StatusCode::BAD_REQUEST, "amount is a sum of money, as typed (\"50\").");
    };
    match crate::pay_pages::add_test_credit(&st, agent.account_id, amount, BY).await {
        Ok("done") => Json(json!({ "ok": true })).into_response(),
        Ok(why) => refuse(StatusCode::CONFLICT, why),
        Err(e) => e.into_response(),
    }
}

/// Remove a test agent at the end of its run, as the person's Remove does.
async fn remove(State(st): State<Shared>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !secret_ok(&st, &headers) {
        return refuse(StatusCode::UNAUTHORIZED, "The test hooks secret is needed.");
    }
    let agent = match test_agent(&st, body["agent"].as_str()) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let owner = match st.store.get_account(agent.account_id) {
        Ok(Some(account)) => format!("{}@{}", account.handle.as_deref().unwrap_or_default(), st.config.handle_domain),
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "The agent has no owner."),
        Err(e) => return AppError::from(e).into_response(),
    };
    match crate::my_agents::remove_agent(&st, &owner, &agent, BY).await {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => refuse(StatusCode::BAD_GATEWAY, "The registry could not be reached: nothing changed."),
        Err(e) => e.into_response(),
    }
}
