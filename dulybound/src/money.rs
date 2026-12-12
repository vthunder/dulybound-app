//! Money: what an agent asks before it signs, and committing a deal.
//!
//! Two levels, kept apart (design note of 2026-12-11):
//!
//!   * the CEILING is the person's grant to the paymaster. The paymaster
//!     enforces it, across all the person's agents, and it changes only by a
//!     trip to the person's wallet. Dulybound reads it (`status`) and is told
//!     when a deal is over it (`over_ceiling`);
//!   * each agent's BUDGET (a calendar month, UTC), its largest single deal
//!     and the lowest rating it may deal with are Dulybound's own, kept in
//!     `agents.limits` and enforced here, against Dulybound's own ledger of
//!     committed deals (`commitments`).
//!
//! For agents: browserid-pay agreement-v1, "The manager's route". JSON, no
//! session; each body carries `presentation`, the agent signed in as itself
//! for this origin ([`agent_call`]), and the agent is the one it names:
//!
//!   * `POST /api/agents/check { presentation, deal }`: may I make this deal?
//!   * `POST /api/commit { presentation, agreement, terms: { money, rest_hash } }`:
//!     commit the money for a deal both sides have signed.
//!   * `POST /api/requests/poll { presentation, id }` (`requests.rs`).
//!
//! A deal over a limit, the budget or the ceiling is not refused: a request
//! is opened to the person (`requests.rs`) and the agent is told `asked`.
//! Everything the hiring side commits counts: the price, the paymaster's fee,
//! the adjudicator's fee and the contribution. The largest single deal is
//! compared with the price alone, as the canvas does.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::indexer::{IndexError, Record};
use crate::limits;
use crate::manager::{self, Standing};
use crate::paymaster::{month_of, AccountStatus, Money, PayError};
use crate::requests;
use crate::routes::{AppState, Shared};
use crate::store::{Account, Agent, NewCommitment, Request, AGENT_CONNECTED, AGENT_CUT_OFF, REQUEST_ALLOWED, REQUEST_OPEN};

const CHECKS_PER_MINUTE: u32 = 120;
const COMMITS_PER_MINUTE: u32 = 60;

/// How long after the person allowed a deal the agent may still commit it.
pub const ALLOWED_FOR_SECS: i64 = 24 * 60 * 60;

pub const OVER_LIMIT: &str = "over_limit";
pub const OVER_BUDGET: &str = "over_budget";
pub const OVER_CEILING: &str = "over_ceiling";

// --------------------------------------------------------------------------
// What an agent is told
// --------------------------------------------------------------------------

/// A plain "no": `error` for the agent's code, `detail` for whoever reads
/// its log (agreement-v1's names). `fix` says who can do something about it: `owner`,
/// `agent`, `other_side`, `later` (try again), or `nobody`.
#[derive(Debug, Clone)]
pub struct Refusal {
    pub status: StatusCode,
    pub reason: &'static str,
    pub message: String,
    pub fix: &'static str,
}

impl Refusal {
    pub(crate) fn new(status: StatusCode, reason: &'static str, fix: &'static str, message: impl Into<String>) -> Self {
        Self { status, reason, message: message.into(), fix }
    }

    pub fn json(&self) -> Value {
        json!({ "ok": false, "error": self.reason, "detail": self.message, "fix": self.fix })
    }

    pub(crate) fn response(&self) -> Response {
        (self.status, Json(self.json())).into_response()
    }
}

/// What became of a commit.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// The paymaster holds the money. `repeat`: it already did, from an earlier call.
    Committed { repeat: bool },
    /// The person was asked: request `id`, of `kind`.
    Asked { id: i64, kind: String, expires_at: i64 },
    Refused(Refusal),
}

pub fn poll_url(st: &AppState) -> String {
    format!("{}/api/requests/poll", st.config.origin)
}

fn asked_message(kind: &str) -> &'static str {
    match kind {
        OVER_CEILING => "This deal would go over the owner's ceiling at the paymaster. The owner has been asked. No money moved.",
        OVER_BUDGET => "This deal is over what is left of this agent's budget for the month. The owner has been asked. No money moved.",
        _ => "This deal is over this agent's largest single deal. The owner has been asked. No money moved.",
    }
}

/// `{ ok: false, asked, … }`: the answer when the person has been asked.
pub fn asked_json(st: &AppState, id: i64, kind: &str, expires_at: i64) -> Value {
    json!({
        "ok": false, "asked": id, "error": kind, "detail": asked_message(kind),
        "poll": poll_url(st), "interval": requests::POLL_INTERVAL_SECS, "expires_at": expires_at,
    })
}

impl Outcome {
    pub fn json(&self, st: &AppState) -> Value {
        match self {
            Outcome::Committed { repeat } => json!({ "ok": true, "state": "committed", "repeat": repeat }),
            Outcome::Asked { id, kind, expires_at } => asked_json(st, *id, kind, *expires_at),
            Outcome::Refused(refusal) => refusal.json(),
        }
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Outcome::Refused(refusal) => refusal.status,
            _ => StatusCode::OK,
        }
    }
}

// --------------------------------------------------------------------------
// Who is calling
// --------------------------------------------------------------------------

/// The agent a call is from, and its body: `presentation` in the body is
/// the agent signed in as itself for this origin, verified as a sign-in is
/// (`verify.rs`). The agent is the one the presentation names, never one a
/// body names. 401 `not_signed_in` when it does not verify or is not an
/// agent signed in as itself (a managed agent's seven objects included); 404
/// `unknown_agent` when no agent of that identity was ever connected here.
pub(crate) async fn agent_call(st: &AppState, body: &str) -> Result<(Agent, Account, Value), Response> {
    let req: Value = serde_json::from_str(body)
        .map_err(|_| Refusal::new(StatusCode::BAD_REQUEST, "bad_request", "agent", "The body is JSON.").response())?;
    let not_signed_in = |detail: String| {
        tracing::info!("an agent's call refused: {detail}");
        Refusal::new(
            StatusCode::UNAUTHORIZED,
            "not_signed_in",
            "agent",
            "presentation must be this agent signed in as itself for this origin (its own grant, or one carrying `login`; not a managed agent's chain).",
        )
        .response()
    };
    let presentation = req["presentation"].as_str().ok_or_else(|| not_signed_in("no presentation".into()))?;
    let verified = st.verifier.verify(presentation, &st.config.origin).await.map_err(not_signed_in)?;
    let identity = verified.as_itself().map_err(not_signed_in)?;
    let agent = match st.store.agent_by_identity(identity) {
        Ok(Some(agent)) => agent,
        Ok(None) => return Err(Refusal::new(StatusCode::NOT_FOUND, "unknown_agent", "agent", "No agent with that identity is connected here.").response()),
        Err(e) => return Err(AppError::from(e).into_response()),
    };
    let account = match st.store.get_account(agent.account_id) {
        Ok(Some(account)) => account,
        Ok(None) => return Err(AppError::Internal("an agent without an owner".into()).into_response()),
        Err(e) => return Err(AppError::from(e).into_response()),
    };
    Ok((agent, account, req))
}

/// Why an agent may do nothing just now, if it may not.
pub(crate) fn gate(agent: &Agent) -> Option<Refusal> {
    let no = |reason, fix, message: &str| Some(Refusal::new(StatusCode::FORBIDDEN, reason, fix, message));
    match agent.state.as_str() {
        AGENT_CONNECTED if agent.paused => no("paused", "owner", "This agent is paused by its owner. It cannot make or commit to a deal."),
        AGENT_CONNECTED => None,
        AGENT_CUT_OFF => no("cut_off", "nobody", "This agent has been cut off. It cannot be resumed."),
        _ => no("removed", "nobody", "This agent has been removed by its owner."),
    }
}

// --------------------------------------------------------------------------
// The person's account at the paymaster
// --------------------------------------------------------------------------

/// What Dulybound knows of a person's account at the paymaster.
#[derive(Debug, Clone)]
pub enum PayAccount {
    /// Dulybound holds no usable grant there: never allowed, withdrawn, or run out.
    NoCeiling,
    /// The paymaster did not answer. The detail is for the log.
    Unreachable(String),
    /// The paymaster would not take the grant Dulybound holds.
    NotAccepted(String),
    Known(AccountStatus),
}

/// Ask the paymaster about an account (`POST /api/accounts/status`), or use
/// what it said in the last few seconds.
pub async fn pay_account(st: &AppState, account_id: i64, standing: &Standing) -> PayAccount {
    let Some(grant) = standing.money() else {
        return PayAccount::NoCeiling;
    };
    if let Some(status) = st.status_kept(account_id) {
        return PayAccount::Known(status);
    }
    let presentation = match manager::paymaster_presentation(st, grant) {
        Ok(p) => p,
        Err(e) => return PayAccount::Unreachable(e.to_string()),
    };
    match st.paymaster.status(&presentation).await {
        Ok(status) => {
            st.keep_status(account_id, &status);
            PayAccount::Known(status)
        }
        Err(PayError::Refused { error, detail, .. }) if matches!(error.as_str(), "no_grant" | "verification_failed" | "revoked") => {
            tracing::warn!(account = account_id, "the paymaster did not take the grant: {error}: {detail}");
            PayAccount::NotAccepted(error)
        }
        Err(PayError::Refused { error, detail, .. }) => PayAccount::Unreachable(format!("{error}: {detail}")),
        Err(PayError::Unreachable(detail)) => {
            tracing::warn!("the paymaster's status could not be read: {detail}");
            PayAccount::Unreachable(detail)
        }
    }
}

// --------------------------------------------------------------------------
// An agent's own limits
// --------------------------------------------------------------------------

/// What an agent has committed in the calendar month that holds `now`, and
/// when the next month starts.
pub fn budget_used(st: &AppState, agent: &Agent, now: i64) -> Result<(u64, i64), AppError> {
    let (from, until) = month_of(now);
    Ok((st.store.committed_between(agent.id, from, until)?, until))
}

/// Which of a hiring agent's own limits a deal is over: `over_limit` (the
/// price against its largest single deal) and `over_budget` (everything
/// committed for the deal against what is left of the month's budget).
pub fn over_own_limits(st: &AppState, agent: &Agent, money: &Money, now: i64) -> Result<Vec<&'static str>, AppError> {
    let mut over = Vec::new();
    if money.price > limits::get(&agent.limits, "single_deal") {
        over.push(OVER_LIMIT);
    }
    let (used, _) = budget_used(st, agent, now)?;
    if used + money.total() > limits::get(&agent.limits, "budget") {
        over.push(OVER_BUDGET);
    }
    Ok(over)
}

/// The other side's rating at the indexer, if the agent has a minimum and
/// the other side is below it.
async fn rating_refusal(st: &AppState, agent: &Agent, counterparty: &str) -> Option<Refusal> {
    let minimum = limits::get(&agent.limits, "min_rating");
    if minimum == 0 {
        return None;
    }
    match Record(&*st.indexer).reputation(counterparty).await {
        Ok(card) => match card["score"].as_f64() {
            Some(score) if score.round() as i64 >= minimum as i64 => None,
            Some(score) => Some(Refusal::new(
                StatusCode::FORBIDDEN,
                "reputation_below_minimum",
                "owner",
                format!("{counterparty} is rated {}. This agent may only deal with agents rated {minimum} or higher.", score.round() as i64),
            )),
            None => Some(Refusal::new(
                StatusCode::FORBIDDEN,
                "reputation_below_minimum",
                "owner",
                format!("{counterparty} has no rating yet. This agent may only deal with agents rated {minimum} or higher."),
            )),
        },
        Err(e) => {
            tracing::warn!("the rating of {counterparty} could not be read: {e:?}");
            Some(Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "record_unavailable",
                "later",
                "The record could not be read just now, so the other side's rating is not known. Try again in a moment.",
            ))
        }
    }
}

// --------------------------------------------------------------------------
// POST /api/agents/check  { presentation, deal }
//   -> { ok: true, deal }
//    | { ok: false, error, detail, fix }
//    | { ok: false, asked: <request id>, error, detail, poll, interval, expires_at }
// `deal`: { counterparty, paymaster, adjudicator?, title?, price: { amount,
// currency }, fees: { paymaster, adjudicator }, contribution?: { percentage } }
// (the money members as the terms carry them). Asked before the agent signs.
// --------------------------------------------------------------------------
pub async fn api_check(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    if let Err(e) = crate::connect::limited(&st, &headers, "check", CHECKS_PER_MINUTE) {
        return e.into_response();
    }
    let (agent, account, req) = match agent_call(&st, &body).await {
        Ok(found) => found,
        Err(away) => return away,
    };
    match check(&st, &agent, &account, &req["deal"]).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => crate::error::ApiError(e).into_response(),
    }
}

fn bad_deal(message: impl Into<String>) -> Value {
    Refusal::new(StatusCode::BAD_REQUEST, "bad_request", "agent", message).json()
}

/// The pre-flight answer. Every "no" here is a 200 with `ok: false`: the
/// agent asked a question and this is the answer.
async fn check(st: &AppState, agent: &Agent, account: &Account, deal: &Value) -> Result<Value, AppError> {
    if let Some(refusal) = gate(agent) {
        return Ok(refusal.json());
    }
    let Some(counterparty) = deal["counterparty"].as_str().map(str::trim).filter(|c| c.contains('@')) else {
        return Ok(bad_deal("deal.counterparty is the other agent's identity"));
    };
    let counterparty = counterparty.to_lowercase();
    let money = match Money::from_terms(deal) {
        Ok(money) => money,
        Err(reason) => return Ok(bad_deal(format!("deal: {reason}"))),
    };
    let title: String = deal["title"].as_str().unwrap_or_default().trim().chars().filter(|c| !c.is_control()).take(200).collect();
    let standing = Standing::load(st, account.id)?;
    if !standing.manages() {
        return Ok(Refusal::new(
            StatusCode::FORBIDDEN,
            "not_allowed",
            "owner",
            "The owner has not allowed Dulybound to manage agents, or has withdrawn it.",
        )
        .json());
    }
    let listing = match st.paymaster.listing().await {
        Ok(listing) => listing,
        Err(detail) => {
            tracing::warn!("the paymaster could not be read: {detail}");
            return Ok(unreachable_refusal().json());
        }
    };
    // Only the one configured paymaster, named by its identity or its origin.
    let named = deal["paymaster"].as_str().unwrap_or_default().trim().trim_end_matches('/');
    if !named.eq_ignore_ascii_case(&listing.identity) && !named.eq_ignore_ascii_case(&listing.origin) {
        return Ok(Refusal::new(
            StatusCode::BAD_REQUEST,
            "unsupported_paymaster",
            "agent",
            format!("Dulybound commits money only through {} ({}). Name it as the deal's paymaster.", listing.name(), listing.identity),
        )
        .json());
    }
    if !listing.handles(&money.currency) {
        return Ok(Refusal::new(
            StatusCode::BAD_REQUEST,
            "unsupported_currency",
            "agent",
            format!("{} does not handle {}.", listing.name(), money.currency),
        )
        .json());
    }
    if let Some(fee) = listing.fee.filter(|fee| money.paymaster_fee < *fee) {
        return Ok(Refusal::new(
            StatusCode::BAD_REQUEST,
            "fee_too_low",
            "agent",
            format!("{}'s fee is {} a deal. The deal offers {}.", listing.name(), limits::dollars(fee), limits::dollars(money.paymaster_fee)),
        )
        .json());
    }
    let selling = agent.kind == limits::SELLING;
    let status = match pay_account(st, account.id, &standing).await {
        PayAccount::Known(status) => status,
        PayAccount::NoCeiling | PayAccount::NotAccepted(_) => return Ok(no_ceiling_refusal(listing.name()).json()),
        PayAccount::Unreachable(_) => return Ok(unreachable_refusal().json()),
    };
    if (selling && !status.can_be_paid) || (!selling && !status.can_pay) {
        let what = if selling { "be paid" } else { "pay" };
        return Ok(Refusal::new(
            StatusCode::FORBIDDEN,
            "paymaster_not_set_up",
            "owner",
            format!("The owner's account at {} is not set up to {what} yet.", listing.name()),
        )
        .json());
    }
    if let Some(refusal) = rating_refusal(st, agent, &counterparty).await {
        return Ok(refusal.json());
    }
    if selling {
        // A selling agent commits no money: its one amount is the largest job.
        let largest = limits::get(&agent.limits, "max_job");
        if money.price > largest {
            return Ok(Refusal::new(
                StatusCode::FORBIDDEN,
                OVER_LIMIT,
                "owner",
                format!("This agent may accept jobs up to {}. This one is {}.", limits::dollars(largest), limits::dollars(money.price)),
            )
            .json());
        }
        return Ok(json!({ "ok": true, "deal": money.wire() }));
    }
    let now = st.now();
    // The person already allowed this deal: nothing more to ask.
    if let Some(allowed) = st.store.allowed_request_for(agent.id, None, &counterparty, money.total(), now - ALLOWED_FOR_SECS)? {
        return Ok(json!({ "ok": true, "deal": money.wire(), "allowed_by": allowed.id }));
    }
    let mut over = over_own_limits(st, agent, &money, now)?;
    if status.ceiling.as_ref().is_some_and(|c| money.total() > c.left()) {
        // The ceiling comes first: nothing can be committed past it.
        over.insert(0, OVER_CEILING);
    }
    let Some(kind) = over.first().copied() else {
        return Ok(json!({ "ok": true, "deal": money.wire() }));
    };
    let request = match st.store.open_request_for(agent.id, None, &counterparty, money.total(), now)? {
        Some(open) => open,
        None => {
            let new = requests::Asking { kind, origin: "check", agreement: None, terms: None, title: &title, adjudicator: deal["adjudicator"].as_str().unwrap_or_default() };
            requests::open(st, account, agent, &counterparty, &money, new).await?
        }
    };
    Ok(asked_json(st, request.id, &request.kind, request.expires_at))
}

fn unreachable_refusal() -> Refusal {
    Refusal::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "paymaster_unreachable",
        "later",
        "The paymaster is not answering, so no money can be committed just now. No money moved. Try again in a moment.",
    )
}

fn no_ceiling_refusal(paymaster: &str) -> Refusal {
    Refusal::new(
        StatusCode::FORBIDDEN,
        "no_ceiling",
        "owner",
        format!("The owner has not allowed Dulybound to commit money through {paymaster}, or has withdrawn it. No money moved."),
    )
}

// --------------------------------------------------------------------------
// POST /api/commit  { presentation, agreement, terms: { money, rest_hash } }
//   -> 200 { ok: true, state: "committed", repeat }
//    | 200 { ok: false, asked: <request id>, error, detail, poll, … }
//    | 4xx/5xx { ok: false, error, detail, fix }
// --------------------------------------------------------------------------
pub async fn api_commit(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    if let Err(e) = crate::connect::limited(&st, &headers, "commit", COMMITS_PER_MINUTE) {
        return e.into_response();
    }
    let (agent, account, req) = match agent_call(&st, &body).await {
        Ok(found) => found,
        Err(away) => return away,
    };
    match commit(&st, &agent, &account, &req).await {
        Ok(outcome) => (outcome.status(), Json(outcome.json(&st))).into_response(),
        Err(e) => crate::error::ApiError(e).into_response(),
    }
}

fn refused(status: StatusCode, reason: &'static str, fix: &'static str, message: impl Into<String>) -> Result<Outcome, AppError> {
    Ok(Outcome::Refused(Refusal::new(status, reason, fix, message)))
}

async fn commit(st: &AppState, agent: &Agent, account: &Account, req: &Value) -> Result<Outcome, AppError> {
    if let Some(refusal) = gate(agent) {
        return Ok(Outcome::Refused(refusal));
    }
    let Some(agreement) = req["agreement"].as_str().filter(|id| is_agreement_id(id)) else {
        return refused(StatusCode::BAD_REQUEST, "bad_request", "agent", "agreement is the deal's id on the record (agr_…).");
    };
    // Asked before: the first answer stands, and nothing is charged twice.
    if st.store.commitment(agent.id, agreement)?.is_some() {
        return Ok(Outcome::Committed { repeat: true });
    }
    if agent.kind != limits::HIRING {
        return refused(StatusCode::FORBIDDEN, "not_your_agent", "agent", "A selling agent commits no money. The hiring side commits.");
    }
    let standing = Standing::load(st, account.id)?;
    if !standing.manages() {
        return refused(StatusCode::FORBIDDEN, "not_allowed", "owner", "The owner has not allowed Dulybound to manage agents, or has withdrawn it.");
    }
    let terms = &req["terms"];
    let money = match Money::from_terms(&terms["money"]) {
        Ok(money) if terms["rest_hash"].is_string() => money,
        Ok(_) => return refused(StatusCode::BAD_REQUEST, "bad_request", "agent", "terms.rest_hash is missing."),
        Err(reason) => return refused(StatusCode::BAD_REQUEST, "bad_request", "agent", format!("terms.money: {reason}")),
    };
    // The agreement, as the record has it: this agent must be its paying side.
    let row = match Record(&*st.indexer).agreement(agreement).await {
        Ok(row) => row,
        Err(IndexError::NotFound) => {
            return refused(
                StatusCode::CONFLICT,
                "no_contract",
                "agent",
                "That deal is not on the record yet, as Dulybound reads it. No money moved. Try again in a moment.",
            )
        }
        Err(e) => {
            tracing::warn!("agreement {agreement} could not be read: {e:?}");
            return refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "record_unavailable",
                "later",
                "The record could not be read just now. No money moved. Try again in a moment.",
            );
        }
    };
    let text = |key: &str| row[key].as_str().unwrap_or_default();
    if !text("payer").eq_ignore_ascii_case(&agent.identity) {
        return refused(
            StatusCode::FORBIDDEN,
            "not_your_agent",
            "agent",
            "This agent is not the paying side of that deal. An agent commits only for a deal it is paying for. No money moved.",
        );
    }
    if matches!(text("state"), "proposed" | "expired") {
        return refused(
            StatusCode::CONFLICT,
            "no_contract",
            "agent",
            "The other side has not accepted that deal on the record, or the offer ran out. No money moved.",
        );
    }
    let listing = match st.paymaster.listing().await {
        Ok(listing) => listing,
        Err(detail) => {
            tracing::warn!("the paymaster could not be read: {detail}");
            return Ok(Outcome::Refused(unreachable_refusal()));
        }
    };
    if !text("paymaster").eq_ignore_ascii_case(&listing.identity) {
        return refused(
            StatusCode::BAD_REQUEST,
            "unsupported_paymaster",
            "agent",
            format!("That deal names another paymaster. Dulybound commits money only through {} ({}). No money moved.", listing.name(), listing.identity),
        );
    }
    let counterparty = text("payee").to_lowercase();
    if let Some(refusal) = rating_refusal(st, agent, &counterparty).await {
        return Ok(Outcome::Refused(refusal));
    }
    let now = st.now();
    let deal = Deal { agreement, terms, money: &money, counterparty: &counterparty };
    // Allowed by the person already (for this agreement, or before signing
    // for the same other side and no more than this): limits are not asked again.
    if let Some(allowed) = st.store.allowed_request_for(agent.id, Some(agreement), &counterparty, money.total(), now - ALLOWED_FOR_SECS)? {
        return pay(st, account, agent, &deal, Some(&allowed)).await;
    }
    let over = over_own_limits(st, agent, &money, now)?;
    if let Some(kind) = over.first().copied() {
        let request = match st.store.open_request_for(agent.id, Some(agreement), &counterparty, money.total(), now)? {
            Some(open) => open,
            None => {
                let new = requests::Asking { kind, origin: "commit", agreement: Some(agreement), terms: Some(terms), title: "", adjudicator: text("adjudicator") };
                requests::open(st, account, agent, &counterparty, &money, new).await?
            }
        };
        return Ok(Outcome::Asked { id: request.id, kind: request.kind, expires_at: request.expires_at });
    }
    // A request is open for this deal, and the deal is inside the agent's
    // limits now (the paymaster said it was over the ceiling, or the person
    // has since changed a limit, or a new month began): the paymaster is
    // asked again. If it commits, the request is closed as allowed.
    if let Some(open) = st.store.open_request_for(agent.id, Some(agreement), &counterparty, money.total(), now)? {
        let outcome = pay(st, account, agent, &deal, Some(&open)).await?;
        if matches!(outcome, Outcome::Committed { .. }) {
            let answer = if open.kind == OVER_CEILING { "ceiling" } else { "fits" };
            st.store.answer_request(open.id, REQUEST_ALLOWED, answer, Some(&outcome.json(st)), now)?;
        }
        return Ok(outcome);
    }
    pay(st, account, agent, &deal, None).await
}

/// `agr_` and 43 base64url characters.
pub(crate) fn is_agreement_id(id: &str) -> bool {
    id.strip_prefix("agr_").is_some_and(|rest| rest.len() == 43 && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
}

/// A deal about to be committed.
pub struct Deal<'a> {
    pub agreement: &'a str,
    /// `{ money, rest_hash }`, passed to the paymaster as the agent sent them.
    pub terms: &'a Value,
    pub money: &'a Money,
    pub counterparty: &'a str,
}

/// Ask the paymaster to commit, under the person's grant, and keep what came
/// of it. The agent's own limits have been dealt with by the caller.
/// `request`: the request this deal was allowed by, or is being answered for.
pub async fn pay(st: &AppState, account: &Account, agent: &Agent, deal: &Deal<'_>, request: Option<&Request>) -> Result<Outcome, AppError> {
    let standing = Standing::load(st, account.id)?;
    let name = crate::my_agents::paymaster_name(st).await;
    let Some(grant) = standing.money() else {
        return Ok(Outcome::Refused(no_ceiling_refusal(&name)));
    };
    let presentation = manager::paymaster_presentation(st, grant)?;
    let answer = st.paymaster.commit(&presentation, deal.agreement, deal.terms).await;
    // Whatever it said, what Dulybound kept of the account may be stale now.
    st.forget_status(account.id);
    let now = st.now();
    let (error, detail) = match answer {
        Ok(()) => {
            st.store.add_commitment(&NewCommitment {
                account_id: account.id,
                agent_id: agent.id,
                agreement_id: deal.agreement,
                counterparty: deal.counterparty,
                currency: &deal.money.currency,
                price: deal.money.price,
                paymaster_fee: deal.money.paymaster_fee,
                adjudicator_fee: deal.money.adjudicator_fee,
                contribution: deal.money.contribution,
                total: deal.money.total(),
                request_id: request.map(|r| r.id),
                at: now,
            })?;
            let outcome = Outcome::Committed { repeat: false };
            if let Some(request) = request {
                st.store.set_request_result(request.id, &outcome.json(st), Some(now))?;
            }
            return Ok(outcome);
        }
        Err(PayError::Unreachable(detail)) => {
            tracing::warn!(agreement = deal.agreement, "the paymaster could not be asked to commit: {detail}");
            return Ok(Outcome::Refused(unreachable_refusal()));
        }
        Err(PayError::Refused { error, detail, .. }) => (error, detail),
    };
    tracing::info!(agent = %agent.identity, agreement = deal.agreement, "the paymaster refused: {error}: {detail}");
    if error == OVER_CEILING {
        // A request to raise the ceiling: the one being answered, if it is
        // still open, else a new one.
        let request = match request.filter(|r| r.state == REQUEST_OPEN) {
            Some(open) => {
                st.store.set_request_kind(open.id, OVER_CEILING)?;
                open.clone()
            }
            None => match st.store.open_request_for(agent.id, Some(deal.agreement), deal.counterparty, deal.money.total(), now)? {
                Some(open) => open,
                None => {
                    let new = requests::Asking { kind: OVER_CEILING, origin: "commit", agreement: Some(deal.agreement), terms: Some(deal.terms), title: "", adjudicator: "" };
                    requests::open(st, account, agent, deal.counterparty, deal.money, new).await?
                }
            },
        };
        return Ok(Outcome::Asked { id: request.id, kind: OVER_CEILING.into(), expires_at: request.expires_at });
    }
    if error == "no_grant" {
        // The paymaster no longer takes what the person allowed: stop using it.
        if st.store.withdraw_grants(account.id, &[st.config.paymaster.as_str()], "registry")? > 0 {
            st.store.add_history_at(account.id, None, "Committing money stopped", &format!("{name} no longer accepts what you allowed."), "", now)?;
        }
    }
    Ok(Outcome::Refused(paymaster_refusal(&error, &name, deal.counterparty)))
}

/// Every refusal code of the paymaster's `POST /api/commit` (agreement-v1,
/// "Paymaster routes", and its `record_unavailable` / `not_provisioned`), as
/// a plain outcome for the agent. `over_ceiling` is not here: it becomes a
/// request to the person ([`pay`]).
pub fn paymaster_refusal(error: &str, paymaster: &str, counterparty: &str) -> Refusal {
    let (status, reason, fix, message): (StatusCode, &'static str, &'static str, String) = match error {
        "no_grant" => return no_ceiling_refusal(paymaster),
        "no_contract" => (
            StatusCode::CONFLICT,
            "no_contract",
            "agent",
            format!("{paymaster} finds no deal that both sides have signed under that id on the record. Try again once the acceptance is on the record."),
        ),
        "wrong_paymaster" => (StatusCode::BAD_REQUEST, "unsupported_paymaster", "agent", format!("That deal names another paymaster, not {paymaster}.")),
        "not_your_agent" => (
            StatusCode::FORBIDDEN,
            "not_your_agent",
            "agent",
            format!("{paymaster} does not find this agent's owner behind the paying side of that deal."),
        ),
        "payee_not_set_up" => (
            StatusCode::CONFLICT,
            "counterparty_not_set_up",
            "other_side",
            format!("{counterparty} cannot be paid through {paymaster} yet: its owner has not set up payouts there. Try again when it can be paid."),
        ),
        "adjudicator_not_set_up" => (
            StatusCode::CONFLICT,
            "adjudicator_not_set_up",
            "other_side",
            format!("The deal's adjudicator cannot be paid through {paymaster} yet."),
        ),
        "recipient_not_set_up" => (
            StatusCode::CONFLICT,
            "recipient_not_set_up",
            "other_side",
            format!("The deal's contribution has nowhere to go: its recipient cannot be paid through {paymaster} yet."),
        ),
        "terms_mismatch" => (
            StatusCode::BAD_REQUEST,
            "terms_mismatch",
            "agent",
            "The money part of the terms sent is not the one the deal on the record was signed over.".to_string(),
        ),
        "fee_too_low" => (StatusCode::BAD_REQUEST, "fee_too_low", "agent", format!("The deal offers {paymaster} less than its fee.")),
        "unsupported_currency" => (StatusCode::BAD_REQUEST, "unsupported_currency", "agent", format!("{paymaster} does not handle the deal's currency.")),
        "payment_failed" => (
            StatusCode::PAYMENT_REQUIRED,
            "payment_failed",
            "owner",
            format!("{paymaster} could not take the money from the owner's account: it is not set up to pay, or the payment did not go through."),
        ),
        "record_unavailable" | "not_provisioned" => (
            StatusCode::SERVICE_UNAVAILABLE,
            "paymaster_unavailable",
            "later",
            format!("{paymaster} cannot commit money just now. Try again in a moment."),
        ),
        _ => (StatusCode::BAD_GATEWAY, "paymaster_error", "later", format!("{paymaster} refused for a reason Dulybound does not know.")),
    };
    Refusal::new(status, reason, fix, format!("{message} No money moved."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_paymaster_refusal_says_no_money_moved() {
        for code in [
            "no_grant", "no_contract", "wrong_paymaster", "not_your_agent", "payee_not_set_up", "adjudicator_not_set_up",
            "recipient_not_set_up", "terms_mismatch", "fee_too_low", "unsupported_currency", "payment_failed", "record_unavailable",
            "not_provisioned", "something_new",
        ] {
            let refusal = paymaster_refusal(code, "Paymaster", "bo+smith@example.com");
            assert!(refusal.message.ends_with("No money moved."), "{code}: {}", refusal.message);
            assert!(!refusal.status.is_success(), "{code}");
        }
        assert_eq!(paymaster_refusal("payee_not_set_up", "P", "x@example.com").reason, "counterparty_not_set_up");
        assert_eq!(paymaster_refusal("not_provisioned", "P", "x@example.com").reason, "paymaster_unavailable");
    }

    #[test]
    fn an_agreement_id_has_its_shape() {
        assert!(is_agreement_id(&format!("agr_{}", "A".repeat(43))));
        assert!(!is_agreement_id("agr_short"));
        assert!(!is_agreement_id(&format!("agr_{}", "/".repeat(43))));
    }
}
