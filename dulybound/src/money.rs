//! Money: what an agent asks before it signs, and what its deals cost.
//!
//! Nothing is held when a deal is made. The paymaster approves it from the
//! record before work starts, within the person's ceiling there, and charges
//! for it when the work is accepted. Dulybound is not asked then, so what it
//! enforces it enforces before the agent signs: each agent's BUDGET (a
//! calendar month, UTC), its largest single deal and the lowest rating it may
//! deal with, kept in `agents.limits` and counted against the ledger of the
//! deals it signed (`commitments`).
//!
//! For agents that keep their own key, JSON, no session; each body carries
//! `presentation`, the agent signed in as itself for this origin
//! ([`agent_call`]), and the agent is the one it names:
//!
//!   * `POST /api/agents/check { presentation, deal }`: may I make this deal?
//!     The answer carries the terms to propose (`payment`, `schedule`).
//!   * `POST /api/agents/signed { presentation, deal, counterparty, money }`:
//!     I signed this deal, which I pay for: count it.
//!   * `POST /api/requests/poll { presentation, id }` (`requests.rs`).
//!   * `POST /api/approve`, `POST /api/commit`: retired, 410.
//!
//! The MCP server asks the same two for the agents whose keys Dulybound
//! keeps (`hosted.rs`, `/internal/mcp/check` and `/internal/mcp/signed`).
//!
//! A deal over a limit or the budget is not refused: a request is opened to
//! the person (`requests.rs`) and the agent is told `asked`. Everything the
//! buyer may pay counts: the price, the paymaster's fee, the adjudicator's
//! fee and the contribution. The largest single deal is compared with the
//! price alone, as the canvas does.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::indexer::{IndexError, Record};
use crate::limits;
use crate::manager::Standing;
use crate::paymaster::{month_of, Money, PaymasterListing, ON_COMPLETION};
use crate::requests;
use crate::routes::{AppState, Shared};
use crate::store::{Account, Agent, NewCommitment, AGENT_CONNECTED, AGENT_CUT_OFF};

const CHECKS_PER_MINUTE: u32 = 120;

/// How long after the person allowed a deal the agent may still sign it.
pub const ALLOWED_FOR_SECS: i64 = 24 * 60 * 60;

pub const OVER_LIMIT: &str = "over_limit";
pub const OVER_BUDGET: &str = "over_budget";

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

pub fn poll_url(st: &AppState) -> String {
    format!("{}/api/requests/poll", st.config.origin)
}

fn asked_message(kind: &str) -> &'static str {
    match kind {
        OVER_BUDGET => "This deal is over what is left of this agent's budget for the month. The owner has been asked. No money moved.",
        _ => "This deal is over this agent's largest single deal. The owner has been asked. No money moved.",
    }
}

/// `{ ok: false, asked, … }`: the answer when the person has been asked.
/// `new`: they were asked just now, by this call.
fn asked_json(st: &AppState, request: &crate::store::Request, new: bool) -> Value {
    json!({
        "ok": false, "asked": request.id, "new": new, "error": request.kind, "detail": asked_message(&request.kind),
        "poll": poll_url(st), "interval": requests::POLL_INTERVAL_SECS, "expires_at": request.expires_at,
        // Where the person answers: show it to them.
        "link": format!("{}/r/{}", st.config.origin, request.id),
    })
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
        AGENT_CONNECTED if agent.paused => no("paused", "owner", "This agent is paused by its owner. It cannot make a deal."),
        AGENT_CONNECTED => None,
        AGENT_CUT_OFF => no("cut_off", "nobody", "This agent has been cut off. It cannot be resumed."),
        _ => no("removed", "nobody", "This agent has been removed by its owner."),
    }
}

// --------------------------------------------------------------------------
// The ledger
// --------------------------------------------------------------------------

/// The states of a deal in which nothing more will be charged: the
/// charge succeeded (`paid`, a debt `settled`), or there was none to make.
fn paid_state(state: &str) -> bool {
    matches!(state, "paid" | "settled")
}

fn ended_state(state: &str) -> bool {
    matches!(state, "ended" | "refunded" | "expired" | "unpaid")
}

/// Bring the ledger up to date with the record: each signed deal not yet
/// seen paid or ended is read from the indexer (cached a few seconds). A
/// deal the indexer does not know yet is still open.
pub async fn refresh_ledger(st: &AppState, account_id: i64) -> Result<(), IndexError> {
    let r = Record::real(&*st.indexer);
    let open = st.store.open_approvals(account_id).map_err(|e| IndexError::Unavailable(e.to_string()))?;
    // All at once: one read each, and an account can have many open (a
    // sequential pass made a check take 20 s on a busy test account).
    let rows = futures_util::future::join_all(open.iter().map(|c| r.agreement(&c.agreement_id))).await;
    for (c, row) in open.into_iter().zip(rows) {
        let row = match row {
            Ok(row) => row,
            Err(IndexError::NotFound) => continue,
            Err(e) => return Err(e),
        };
        let state = row["state"].as_str().unwrap_or_default();
        // The adjudicator's fee is charged only in a dispute.
        let undisputed = !crate::record::evidence(&row).any(|e| crate::record::text(e, "kind") == "dispute")
            && ["opened_block", "ruling_block", "ruling"].iter().all(|k| row[*k].is_null());
        let kept = if paid_state(state) {
            // The record's time of the charge when the indexer gives it.
            let at = row["paid_time"].as_i64().unwrap_or_else(|| st.now());
            st.store.mark_paid(c.id, at, undisputed)
        } else if ended_state(state) {
            st.store.mark_ended(c.id, st.now(), undisputed)
        } else {
            Ok(())
        };
        kept.map_err(|e| IndexError::Unavailable(e.to_string()))?;
    }
    Ok(())
}

// --------------------------------------------------------------------------
// An agent's own limits
// --------------------------------------------------------------------------

/// What an agent has signed for in the calendar month that holds `now`,
/// and when the next month starts: in test money or in real money, as the
/// agent is in.
pub fn budget_used(st: &AppState, agent: &Agent, now: i64) -> Result<(u64, i64), AppError> {
    let (from, until) = month_of(now);
    Ok((st.store.committed_between(agent.id, from, until, agent.test)?, until))
}

/// How long an offer that passed `check` holds its total against the
/// agent's budget, if it is not signed sooner: a little past the
/// six hours a proposal is open for by default.
pub const RESERVE_SECS: i64 = 7 * 3600;

/// Which of a hiring agent's own limits a deal is over: `over_limit` (the
/// price against its largest single deal) and `over_budget` (everything the
/// deal may cost against what is left of the month's budget, after what
/// its other open offers hold).
pub fn over_own_limits(st: &AppState, agent: &Agent, money: &Money, counterparty: &str, now: i64) -> Result<Vec<&'static str>, AppError> {
    let mut over = Vec::new();
    if money.price > limits::get(&agent.limits, "single_deal") {
        over.push(OVER_LIMIT);
    }
    let (used, _) = budget_used(st, agent, now)?;
    let held = st.store.reserved(agent.id, now, Some((counterparty, money.total())), agent.test)?;
    if used + held + money.total() > limits::get(&agent.limits, "budget") {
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
    match Record(&*st.indexer, agent.test).reputation(counterparty).await {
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

/// A selling agent whose owner refuses buyers with an unpaid debt (the
/// default), and a buyer whose reputation card counts an open debt.
async fn open_debt_refusal(st: &AppState, agent: &Agent, buyer: &str) -> Option<Refusal> {
    if limits::get(&agent.limits, "refuse_open_debt") == 0 {
        return None;
    }
    match Record(&*st.indexer, agent.test).reputation(buyer).await {
        Ok(card) if card.pointer("/counts/open_debts").and_then(Value::as_i64).unwrap_or(0) > 0 => Some(Refusal::new(
            StatusCode::FORBIDDEN,
            "counterparty_open_debt",
            "owner",
            format!("{buyer} has an unpaid debt on the record. This agent's owner does not take work from buyers with an unpaid debt."),
        )),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("the record of {buyer} could not be read: {e:?}");
            Some(record_unavailable("whether the other side has an unpaid debt is not known"))
        }
    }
}

fn record_unavailable(what: &str) -> Refusal {
    Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "record_unavailable", "later", format!("The record could not be read just now, so {what}. No money moved. Try again in a moment."))
}

/// The payment and schedule a deal is made with: the deal's own, or the
/// agent's defaults for what it leaves out.
fn with_terms(agent: &Agent, mut money: Money) -> Money {
    let defaults = limits::default_terms(&agent.limits);
    if money.payment.is_none() {
        money.payment = defaults["payment"].as_str().map(str::to_string);
    }
    if money.schedule.is_none() {
        money.schedule = crate::paymaster::Schedule::from_json(&defaults["schedule"]).ok().flatten();
    }
    money
}

/// A held deal must fit the paymaster's hold (agreement-v2): refused when
/// the paymaster offers no holds, or the schedule runs past one.
fn hold_refusal(listing: &PaymasterListing, money: &Money) -> Option<Refusal> {
    if !money.held() {
        return None;
    }
    if listing.no_holds() {
        return Some(Refusal::new(
            StatusCode::BAD_REQUEST,
            "holds_not_offered",
            "agent",
            format!("{} offers no card holds. Propose the deal paid at completion (payment \"{ON_COMPLETION}\").", listing.name()),
        ));
    }
    // Not known: the paymaster itself refuses one that does not fit.
    let hold_secs = listing.hold_secs?;
    let schedule = money.schedule?;
    (!schedule.fits_hold(hold_secs)).then(|| {
        Refusal::new(
            StatusCode::BAD_REQUEST,
            "does_not_fit_hold",
            "agent",
            format!(
                "A hold at {} lasts {}. This deal can run {}, and must end a day before the hold does. Shorten the schedule, allow fewer rounds of changes, or pay at completion.",
                listing.name(),
                crate::record::span(hold_secs),
                crate::record::span(schedule.longest()),
            ),
        )
    })
}

fn bad_schedule(detail: impl Into<String>) -> Refusal {
    Refusal::new(StatusCode::BAD_REQUEST, "bad_schedule", "agent", detail)
}

/// `Money::from_terms`, with a schedule or payment out of range named `bad_schedule`.
fn money_of(v: &Value, what: &str) -> Result<Money, Refusal> {
    Money::from_terms(v).map_err(|reason| match reason.contains("schedule") || reason.starts_with("payment") {
        true => bad_schedule(format!("{what}: {reason}")),
        false => Refusal::new(StatusCode::BAD_REQUEST, "bad_request", "agent", format!("{what}: {reason}")),
    })
}

// --------------------------------------------------------------------------
// POST /api/agents/check  { presentation, deal }
//   -> { ok: true, deal }
//    | { ok: false, error, detail, fix }
//    | { ok: false, asked: <request id>, new, error, detail, link, poll, interval, expires_at }
// `deal`: { role?, counterparty, paymaster, adjudicator?, title?, price: { amount,
// currency }, fees: { paymaster, adjudicator }, contribution?: { percentage },
// payment?, schedule? } (the money members as the terms carry them). Asked
// before the agent signs. The answer's `deal` carries the payment and
// schedule to propose: the deal's own, or the agent's defaults; `defaults`
// is the agent's defaults alone.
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
///
/// `deal.role` is `payer` or `payee`; without one, an agent that sells is
/// asking to be paid and any other to pay.
pub(crate) async fn check(st: &AppState, agent: &Agent, account: &Account, deal: &Value) -> Result<Value, AppError> {
    if let Some(refusal) = gate(agent) {
        return Ok(refusal.json());
    }
    // A sandbox agent deals in test money only, a live one in real money only.
    let listing = crate::paymaster::listing(st).await;
    if let Some(refusal) = wrong_money(agent, listing.test) {
        return Ok(refusal.json());
    }
    let Some(counterparty) = deal["counterparty"].as_str().map(str::trim).filter(|c| c.contains('@')) else {
        return Ok(bad_deal("deal.counterparty is the other agent's identity"));
    };
    let counterparty = counterparty.to_lowercase();
    let money = match money_of(deal, "deal") {
        Ok(money) => with_terms(agent, money),
        Err(refusal) => return Ok(refusal.json()),
    };
    let ok = |extra: Option<(&str, Value)>| {
        let mut v = json!({ "ok": true, "deal": money.wire(), "defaults": limits::default_terms(&agent.limits) });
        if let Some((k, x)) = extra {
            v[k] = x;
        }
        v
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
    // Only the one paymaster Dulybound works with.
    let named = deal["paymaster"].as_str().unwrap_or_default().trim();
    if !named.eq_ignore_ascii_case(&listing.identity) {
        return Ok(Refusal::new(
            StatusCode::BAD_REQUEST,
            "unsupported_paymaster",
            "agent",
            format!("Dulybound works only with {} ({}). Name it as the deal's paymaster.", listing.name(), listing.identity),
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
    if let Some(fee) = listing.fee_for(money.price).filter(|fee| money.paymaster_fee < *fee) {
        return Ok(Refusal::new(
            StatusCode::BAD_REQUEST,
            "fee_too_low",
            "agent",
            format!("{}'s fee for this deal is {}. The deal offers {}.", listing.name(), limits::dollars(fee), limits::dollars(money.paymaster_fee)),
        )
        .json());
    }
    if let Some(refusal) = hold_refusal(&listing, &money) {
        return Ok(refusal.json());
    }
    let selling = match deal["role"].as_str() {
        Some("payee") => true,
        Some("payer") => false,
        _ => agent.kind == limits::SELLING,
    };
    if let Some(refusal) = rating_refusal(st, agent, &counterparty).await {
        return Ok(refusal.json());
    }
    if selling {
        // The selling side's own rules: no buyers with an unpaid debt
        // (unless the owner turned it off), and the largest job.
        if let Some(refusal) = open_debt_refusal(st, agent, &counterparty).await {
            return Ok(refusal.json());
        }
        let largest = limits::get(&agent.limits, "max_job");
        if largest > 0 && money.price > largest {
            return Ok(Refusal::new(
                StatusCode::FORBIDDEN,
                OVER_LIMIT,
                "owner",
                format!("This agent may accept jobs up to {}. This one is {}.", limits::dollars(largest), limits::dollars(money.price)),
            )
            .json());
        }
        return Ok(ok(None));
    }
    let now = st.now();
    // Deals that ended with no dispute stop counting the adjudicator's fee.
    if let Err(e) = refresh_ledger(st, account.id).await {
        tracing::warn!("the ledger could not be brought up to date: {e:?}");
    }
    // The person already allowed this deal.
    let allowed = st.store.allowed_request_for(agent.id, None, &counterparty, money.total(), now - ALLOWED_FOR_SECS)?;
    let over = match &allowed {
        Some(_) => Vec::new(),
        None => over_own_limits(st, agent, &money, &counterparty, now)?,
    };
    let Some(kind) = over.first().copied() else {
        // The offer fits: it holds its total against the budget from now.
        st.store.reserve(agent.id, &counterparty, money.total(), &title, now, now + RESERVE_SECS, agent.test)?;
        return Ok(ok(allowed.map(|a| ("allowed_by", json!(a.id)))));
    };
    if let Some(open) = st.store.open_request_for(agent.id, None, &counterparty, money.total(), now)? {
        return Ok(asked_json(st, &open, false));
    }
    let asking = requests::Asking { kind, title: &title, adjudicator: deal["adjudicator"].as_str().unwrap_or_default() };
    let request = requests::open(st, account, agent, &counterparty, &money, asking).await?;
    Ok(asked_json(st, &request, true))
}

// --------------------------------------------------------------------------
// POST /api/approve, POST /api/commit: nobody asks for a deal to be approved
// any more. The paymaster approves from the record, by itself.
// --------------------------------------------------------------------------
pub async fn api_retired() -> Response {
    Refusal::new(
        StatusCode::GONE,
        "retired",
        "agent",
        "Nothing is asked for here any more. Ask POST /api/agents/check before you sign a deal you pay for; the paymaster approves it from the record.",
    )
    .response()
}

// --------------------------------------------------------------------------
// POST /api/agents/signed  { presentation, deal, counterparty, money }
//   -> { ok: true } | { ok: false, error, detail, fix }
// The agent signed a deal it pays for: it counts against the budget from
// now. Saying so twice counts it once.
// --------------------------------------------------------------------------
pub async fn api_signed(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    if let Err(e) = crate::connect::limited(&st, &headers, "signed", CHECKS_PER_MINUTE) {
        return e.into_response();
    }
    let (agent, account, req) = match agent_call(&st, &body).await {
        Ok(found) => found,
        Err(away) => return away,
    };
    let test = crate::paymaster::listing(&st).await.test;
    match signed(&st, &agent, &account, &req, test) {
        Ok(Ok(())) => Json(json!({ "ok": true })).into_response(),
        Ok(Err(refusal)) => refusal.response(),
        Err(e) => crate::error::ApiError(e).into_response(),
    }
}

/// The refusal for an agent asked to deal in the other world's money
/// (`test`: the paymaster's card says the deal is paid with test money).
fn wrong_money(agent: &Agent, test: bool) -> Option<Refusal> {
    (agent.test != test).then(|| {
        let message = match agent.test {
            true => format!("{} is a sandbox agent. It makes deals for test money only.", agent.display),
            false => format!("{} is a live agent. It makes deals for real money only.", agent.display),
        };
        Refusal::new(StatusCode::FORBIDDEN, "wrong_money", "agent", message)
    })
}

/// `test`: the deal is paid with test money (the paymaster's card says so).
pub(crate) fn signed(st: &AppState, agent: &Agent, account: &Account, req: &Value, test: bool) -> Result<Result<(), Refusal>, AppError> {
    if let Some(refusal) = wrong_money(agent, test) {
        return Ok(Err(refusal));
    }
    let bad = |detail: &str| Ok(Err(Refusal::new(StatusCode::BAD_REQUEST, "bad_request", "agent", detail)));
    let Some(deal) = req["deal"].as_str().filter(|id| is_agreement_id(id)) else {
        return bad("deal is the deal's id on the record (agr_…).");
    };
    let Some(counterparty) = req["counterparty"].as_str().map(|c| c.trim().to_lowercase()).filter(|c| c.contains('@')) else {
        return bad("counterparty is the other agent's identity.");
    };
    let money = match money_of(&req["money"], "money") {
        Ok(money) => money,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let now = st.now();
    let allowed = st.store.allowed_request_for(agent.id, Some(deal), &counterparty, money.total(), now - ALLOWED_FOR_SECS)?;
    let new = st.store.add_commitment(&NewCommitment {
        account_id: account.id,
        agent_id: agent.id,
        agreement_id: deal,
        counterparty: &counterparty,
        currency: &money.currency,
        price: money.price,
        paymaster_fee: money.paymaster_fee,
        adjudicator_fee: money.adjudicator_fee,
        contribution: money.contribution,
        total: money.total(),
        request_id: allowed.as_ref().map(|r| r.id),
        at: now,
        version: 2,
        payment: money.payment.as_deref(),
        held: money.held(),
        hold_expires_at: None,
        test,
    })?;
    if new {
        st.store.release_reservation(agent.id, &counterparty, money.total())?;
        if let Some(request) = allowed {
            st.store.set_request_result(request.id, &json!({ "ok": true, "deal": deal }), Some(now))?;
        }
    }
    Ok(Ok(()))
}

/// `agr_` and 43 base64url characters.
pub(crate) fn is_agreement_id(id: &str) -> bool {
    id.strip_prefix("agr_").is_some_and(|rest| rest.len() == 43 && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agreement_id_has_its_shape() {
        assert!(is_agreement_id(&format!("agr_{}", "A".repeat(43))));
        assert!(!is_agreement_id("agr_short"));
        assert!(!is_agreement_id(&format!("agr_{}", "/".repeat(43))));
    }
}
