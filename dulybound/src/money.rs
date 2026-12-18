//! Money: what an agent asks before it signs, and approving a deal.
//!
//! agreement.v2 (browserid-pay `docs/specs/agreement-v2.md`): nothing is held
//! when a deal is made. The paymaster approves it before work starts (it may
//! place a card hold) and charges the buyer when the work is accepted.
//!
//! Two levels, kept apart:
//!
//!   * the CEILING is the person's one figure for all their agents: the most
//!     Dulybound may have promised and paid in a calendar month (UTC).
//!     Dulybound keeps it and counts it at approval: every approved deal not
//!     yet paid or ended, plus what was paid this month ([`ceiling_now`]).
//!     The grant's cap at the paymaster is a backstop equal to it. Lowering
//!     it takes effect at once; raising it past the cap is a trip to the
//!     wallet;
//!   * each agent's BUDGET (a calendar month, UTC), its largest single deal
//!     and the lowest rating it may deal with are Dulybound's own, kept in
//!     `agents.limits` and enforced here, against the ledger of approved
//!     deals (`commitments`).
//!
//! For agents: agreement-v2, "Manager route". JSON, no session; each body
//! carries `presentation`, the agent signed in as itself for this origin
//! ([`agent_call`]), and the agent is the one it names:
//!
//!   * `POST /api/agents/check { presentation, deal }`: may I make this deal?
//!     The answer carries the terms to propose (`payment`, `schedule`).
//!   * `POST /api/approve { presentation, agreement, terms: { money, rest_hash } }`:
//!     ask the paymaster to approve a deal both sides have signed.
//!   * `POST /api/commit`: retired; `410 escrow_retired`.
//!   * `POST /api/requests/poll { presentation, id }` (`requests.rs`).
//!
//! A deal over a limit, the budget or the ceiling is not refused: a request
//! is opened to the person (`requests.rs`) and the agent is told `asked`.
//! Everything the buyer may pay counts: the price, the paymaster's fee, the
//! adjudicator's fee and the contribution. The largest single deal is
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
use crate::paymaster::{month_of, AccountStatus, Approved, Ceiling, Money, PayError, PaymasterListing, HELD, ON_COMPLETION};
use crate::requests;
use crate::routes::{AppState, Shared};
use crate::store::{Account, Agent, NewCommitment, Request, AGENT_CONNECTED, AGENT_CUT_OFF, REQUEST_ALLOWED, REQUEST_OPEN};

const CHECKS_PER_MINUTE: u32 = 120;
const APPROVALS_PER_MINUTE: u32 = 60;

/// How long after the person allowed a deal the agent may still have it approved.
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

/// What became of an approval.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// The paymaster approved the deal. `repeat`: it already had, from an earlier call.
    Approved { repeat: bool, held: bool, hold_expires_at: Option<i64> },
    /// The person was asked: request `id`, of `kind`.
    Asked { id: i64, kind: String, expires_at: i64 },
    Refused(Refusal),
}

pub fn poll_url(st: &AppState) -> String {
    format!("{}/api/requests/poll", st.config.origin)
}

fn asked_message(kind: &str) -> &'static str {
    match kind {
        OVER_CEILING => "This deal would go over the owner's monthly ceiling. The owner has been asked. No money moved.",
        OVER_BUDGET => "This deal is over what is left of this agent's budget for the month. The owner has been asked. No money moved.",
        _ => "This deal is over this agent's largest single deal. The owner has been asked. No money moved.",
    }
}

/// `{ ok: false, asked, … }`: the answer when the person has been asked.
pub fn asked_json(st: &AppState, id: i64, kind: &str, expires_at: i64) -> Value {
    json!({
        "ok": false, "asked": id, "error": kind, "detail": asked_message(kind),
        "poll": poll_url(st), "interval": requests::POLL_INTERVAL_SECS, "expires_at": expires_at,
        // Where the person answers: show it to them.
        "link": format!("{}/r/{id}", st.config.origin),
    })
}

impl Outcome {
    pub fn json(&self, st: &AppState) -> Value {
        match self {
            Outcome::Approved { repeat, held, hold_expires_at } => {
                let mut v = json!({ "ok": true, "state": "approved", "held": held, "repeat": repeat });
                if let Some(at) = hold_expires_at {
                    v["hold_expires_at"] = json!(at);
                }
                v
            }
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
        AGENT_CONNECTED if agent.paused => no("paused", "owner", "This agent is paused by its owner. It cannot make a deal."),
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
// The person's one ceiling
// --------------------------------------------------------------------------

/// The person's ceiling as it stands: the figure, and what counts against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CeilingNow {
    /// Cents: the lower of the grant's cap and any lower figure set here.
    pub amount: u64,
    /// The grant's cap: the most the ceiling may be without a new trip to the wallet.
    pub granted: u64,
    /// Approved deals not yet paid or ended.
    pub promised: u64,
    /// Paid this calendar month.
    pub paid: u64,
    /// When this month's count starts again.
    pub resets_at: i64,
}

impl CeilingNow {
    pub fn used(&self) -> u64 {
        self.promised + self.paid
    }

    pub fn left(&self) -> u64 {
        self.amount.saturating_sub(self.used())
    }

    /// As the request pages and the mail draw a ceiling.
    pub fn view(&self) -> Ceiling {
        Ceiling { amount: self.amount, currency: manager::CURRENCY.into(), window: Some(manager::CEILING_WINDOW.into()), used: self.used(), resets_at: Some(self.resets_at) }
    }
}

/// The states of a v2 deal in which nothing more will be charged: the
/// charge succeeded (`paid`, a debt `settled`), or there was none to make.
fn paid_state(state: &str) -> bool {
    matches!(state, "paid" | "settled")
}

fn ended_state(state: &str) -> bool {
    matches!(state, "ended" | "refunded")
}

/// Bring the ledger up to date with the record: each approved deal not yet
/// seen paid or ended is read from the indexer (cached a few seconds). A
/// deal the indexer does not know yet is still open.
pub async fn refresh_ledger(st: &AppState, account_id: i64) -> Result<(), IndexError> {
    let r = Record(&*st.indexer);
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

/// The person's ceiling now, counted from the ledger and the record. `None`
/// when Dulybound may not pay for their deals (no usable grant).
pub async fn ceiling_now(st: &AppState, account_id: i64, standing: &Standing) -> Result<Option<CeilingNow>, IndexError> {
    if standing.ceiling().is_none() {
        return Ok(None);
    }
    refresh_ledger(st, account_id).await?;
    ceiling_counted(st, account_id, standing)
}

/// [`ceiling_now`] for a caller that has just brought the ledger up to date.
fn ceiling_counted(st: &AppState, account_id: i64, standing: &Standing) -> Result<Option<CeilingNow>, IndexError> {
    let Some(granted) = standing.ceiling() else {
        return Ok(None);
    };
    let db = |e: rusqlite::Error| IndexError::Unavailable(e.to_string());
    let amount = st.store.ceiling(account_id).map_err(db)?.map_or(granted, |set| set.min(granted));
    let promised = st.store.open_approvals(account_id).map_err(db)?.iter().map(|c| c.total).sum();
    let (from, until) = month_of(st.now());
    let paid = st.store.paid_between(account_id, from, until).map_err(db)?;
    Ok(Some(CeilingNow { amount, granted, promised, paid, resets_at: until }))
}

// --------------------------------------------------------------------------
// An agent's own limits
// --------------------------------------------------------------------------

/// What an agent has had approved in the calendar month that holds `now`,
/// and when the next month starts.
pub fn budget_used(st: &AppState, agent: &Agent, now: i64) -> Result<(u64, i64), AppError> {
    let (from, until) = month_of(now);
    Ok((st.store.committed_between(agent.id, from, until)?, until))
}

/// How long an offer that passed `check` holds its total against the
/// agent's budget, if it is not approved sooner: a little past the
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
    let held = st.store.reserved(agent.id, now, Some((counterparty, money.total())))?;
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

/// A selling agent whose owner refuses buyers with an unpaid debt (the
/// default), and a buyer whose reputation card counts an open debt.
async fn open_debt_refusal(st: &AppState, agent: &Agent, buyer: &str) -> Option<Refusal> {
    if agent.kind != limits::SELLING || limits::get(&agent.limits, "refuse_open_debt") == 0 {
        return None;
    }
    match Record(&*st.indexer).reputation(buyer).await {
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
    let Some(hold_secs) = listing.hold_secs else {
        return Some(Refusal::new(
            StatusCode::BAD_REQUEST,
            "holds_not_offered",
            "agent",
            format!("{} offers no card holds. Propose the deal paid at completion (payment \"{ON_COMPLETION}\").", listing.name()),
        ));
    };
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
//    | { ok: false, asked: <request id>, error, detail, poll, interval, expires_at }
// `deal`: { counterparty, paymaster, adjudicator?, title?, price: { amount,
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

/// The contribution a proposal carries when the deal names none: the
/// record's suggestion, raised to the floor its root policy enforces
/// (`max(1 cent, 0.01%)`), as the agreements SDK's `propose` fills it in.
/// A `check` without it counts less than the proposal will, so the person's
/// allowance at check did not cover the approval and they were asked twice.
async fn default_contribution(st: &AppState) -> Value {
    let policy = Record(&*st.indexer).contribution().await.unwrap_or_else(|e| {
        tracing::warn!("the record's contribution could not be read, so its floor is counted: {e:?}");
        Value::Null
    });
    let amount = policy["suggested_amount"].as_str().and_then(browserid_core::device::parse_money_minor).unwrap_or(0).max(1);
    let percentage = policy["suggested_percentage"].as_f64().unwrap_or(0.0).max(0.01);
    json!({ "recipient": policy["recipient"], "fn": "max", "amount": limits::decimal(amount), "percentage": percentage })
}

/// The pre-flight answer. Every "no" here is a 200 with `ok: false`: the
/// agent asked a question and this is the answer.
async fn check(st: &AppState, agent: &Agent, account: &Account, deal: &Value) -> Result<Value, AppError> {
    let mut filled;
    let deal = if deal.is_object() && deal["contribution"].is_null() {
        filled = deal.clone();
        filled["contribution"] = default_contribution(st).await;
        &filled
    } else {
        deal
    };
    if let Some(refusal) = gate(agent) {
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
            format!("Dulybound pays for deals only through {} ({}). Name it as the deal's paymaster.", listing.name(), listing.identity),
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
    if let Some(refusal) = hold_refusal(&listing, &money) {
        return Ok(refusal.json());
    }
    let selling = agent.kind == limits::SELLING;
    let status = match pay_account(st, account.id, &standing).await {
        PayAccount::Known(status) => status,
        PayAccount::NoCeiling | PayAccount::NotAccepted(_) => return Ok(no_ceiling_refusal(listing.name()).json()),
        PayAccount::Unreachable(_) => return Ok(unreachable_refusal().json()),
    };
    if let Some(refusal) = rating_refusal(st, agent, &counterparty).await {
        return Ok(refusal.json());
    }
    if selling {
        // Every account can be paid. The selling side's own rules: no
        // buyers with an unpaid debt (unless the owner turned it off), and
        // the largest job.
        if let Some(refusal) = open_debt_refusal(st, agent, &counterparty).await {
            return Ok(refusal.json());
        }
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
        return Ok(ok(None));
    }
    if status.in_debt() {
        return Ok(open_debt_refusal_own(listing.name()).json());
    }
    if !status.can_pay {
        return Ok(Refusal::new(
            StatusCode::FORBIDDEN,
            "paymaster_not_set_up",
            "owner",
            format!("The owner's account at {} cannot pay yet: it needs funds or a payment method there.", listing.name()),
        )
        .json());
    }
    let now = st.now();
    // Deals that ended with no dispute stop counting the adjudicator's fee,
    // in the agent's limits and in the ceiling below.
    let _ = refresh_ledger(st, account.id).await;
    // The person already allowed this deal: only the ceiling is asked.
    let allowed = st.store.allowed_request_for(agent.id, None, &counterparty, money.total(), now - ALLOWED_FOR_SECS)?;
    let mut over = match &allowed {
        Some(_) => Vec::new(),
        None => over_own_limits(st, agent, &money, &counterparty, now)?,
    };
    match ceiling_counted(st, account.id, &standing) {
        Ok(Some(c)) if money.total() > c.left() => over.insert(0, OVER_CEILING),
        Ok(Some(_)) => {}
        Ok(None) => return Ok(no_ceiling_refusal(listing.name()).json()),
        Err(e) => {
            tracing::warn!("the ceiling could not be counted: {e:?}");
            return Ok(record_unavailable("what is left of the owner's ceiling is not known").json());
        }
    }
    let Some(kind) = over.first().copied() else {
        // The offer fits: it holds its total against the budget from now.
        st.store.reserve(agent.id, &counterparty, money.total(), &title, now, now + RESERVE_SECS)?;
        return Ok(ok(allowed.map(|a| ("allowed_by", json!(a.id)))));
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
        "The paymaster is not answering, so no deal can be approved just now. No money moved. Try again in a moment.",
    )
}

fn no_ceiling_refusal(paymaster: &str) -> Refusal {
    Refusal::new(
        StatusCode::FORBIDDEN,
        "no_ceiling",
        "owner",
        format!("The owner has not allowed Dulybound to pay for deals through {paymaster}, or it must be allowed again. No money moved."),
    )
}

fn open_debt_refusal_own(paymaster: &str) -> Refusal {
    Refusal::new(
        StatusCode::FORBIDDEN,
        "open_debt",
        "owner",
        format!("The owner has an unpaid debt at {paymaster}. No deal where they pay is approved until it is paid. No money moved."),
    )
}

// --------------------------------------------------------------------------
// POST /api/commit: escrow is retired (agreement-v2). Every call is
// `410 escrow_retired`; old escrow deals finish at the paymaster as they were.
// --------------------------------------------------------------------------
pub async fn api_commit() -> Response {
    Refusal::new(
        StatusCode::GONE,
        "escrow_retired",
        "agent",
        "Escrow is retired: deals are paid when the work is done. Propose the deal with v: 2 and ask POST /api/approve. No money moved.",
    )
    .response()
}

// --------------------------------------------------------------------------
// POST /api/approve  { presentation, agreement, terms: { money, rest_hash } }
//   -> 200 { ok: true, state: "approved", held, hold_expires_at?, repeat }
//    | 200 { ok: false, asked: <request id>, error, detail, poll, … }
//    | 4xx/5xx { ok: false, error, detail, fix }
// --------------------------------------------------------------------------
pub async fn api_approve(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    if let Err(e) = crate::connect::limited(&st, &headers, "approve", APPROVALS_PER_MINUTE) {
        return e.into_response();
    }
    let (agent, account, req) = match agent_call(&st, &body).await {
        Ok(found) => found,
        Err(away) => return away,
    };
    match approve(&st, &agent, &account, &req).await {
        Ok(outcome) => (outcome.status(), Json(outcome.json(&st))).into_response(),
        Err(e) => crate::error::ApiError(e).into_response(),
    }
}

fn refused(status: StatusCode, reason: &'static str, fix: &'static str, message: impl Into<String>) -> Result<Outcome, AppError> {
    Ok(Outcome::Refused(Refusal::new(status, reason, fix, message)))
}

fn escrow_retired() -> Result<Outcome, AppError> {
    refused(
        StatusCode::GONE,
        "escrow_retired",
        "agent",
        "That deal is an escrow deal (v: 1). Escrow is retired: propose the deal again with v: 2. No money moved.",
    )
}

async fn approve(st: &AppState, agent: &Agent, account: &Account, req: &Value) -> Result<Outcome, AppError> {
    if let Some(refusal) = gate(agent) {
        return Ok(Outcome::Refused(refusal));
    }
    let Some(agreement) = req["agreement"].as_str().filter(|id| is_agreement_id(id)) else {
        return refused(StatusCode::BAD_REQUEST, "bad_request", "agent", "agreement is the deal's id on the record (agr_…).");
    };
    // Asked before: the first answer stands, and no second hold is placed.
    if let Some(done) = st.store.commitment(agent.id, agreement)? {
        return Ok(Outcome::Approved { repeat: true, held: done.held, hold_expires_at: done.hold_expires_at });
    }
    if agent.kind != limits::HIRING {
        return refused(StatusCode::FORBIDDEN, "not_your_agent", "agent", "A selling agent pays for nothing. The buying side asks for approval.");
    }
    let standing = Standing::load(st, account.id)?;
    if !standing.manages() {
        return refused(StatusCode::FORBIDDEN, "not_allowed", "owner", "The owner has not allowed Dulybound to manage agents, or has withdrawn it.");
    }
    let terms = &req["terms"];
    if !terms["rest_hash"].is_string() {
        return refused(StatusCode::BAD_REQUEST, "bad_request", "agent", "terms.rest_hash is missing.");
    }
    let money = match money_of(&terms["money"], "terms.money") {
        Ok(money) => money,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    if money.v != 2 {
        return escrow_retired();
    }
    if money.payment.is_none() || money.schedule.is_none() {
        return Ok(Outcome::Refused(bad_schedule(format!("terms.money carries payment (\"{ON_COMPLETION}\" or \"{HELD}\") and schedule."))));
    }
    // The agreement, as the record has it: this agent must be its paying side.
    // A deal proposed and accepted moments ago is not in the indexer yet (it
    // follows confirmed entries); the record's node already serves it, and
    // the paymaster approves on its preconfirmed entries.
    let row = match Record(&*st.indexer).agreement(agreement).await {
        Ok(row) => Ok(row),
        Err(IndexError::NotFound) => st.indexer.pending_agreement(agreement).await,
        Err(e) => Err(e),
    };
    let row = match row {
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
            return Ok(Outcome::Refused(record_unavailable("the deal could not be checked")));
        }
    };
    let text = |key: &str| row[key].as_str().unwrap_or_default();
    if !text("payer").eq_ignore_ascii_case(&agent.identity) {
        return refused(
            StatusCode::FORBIDDEN,
            "not_your_agent",
            "agent",
            "This agent is not the paying side of that deal. An agent asks for approval only for a deal it is paying for. No money moved.",
        );
    }
    // "proposed" is not refused here: the indexer lags the record by a few
    // seconds, and the acceptance the agent was just told of may not be in it
    // yet (e2e run 4 was refused, then approved 28 s later). The paymaster
    // reads the record itself and refuses a deal not accepted there.
    if text("state") == "expired" {
        return refused(
            StatusCode::CONFLICT,
            "no_contract",
            "agent",
            "The other side has not accepted that deal on the record, or the offer ran out. No money moved.",
        );
    }
    if row["version"].as_i64().is_some_and(|v| v != 2) {
        return escrow_retired();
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
            format!("That deal names another paymaster. Dulybound pays for deals only through {} ({}). No money moved.", listing.name(), listing.identity),
        );
    }
    if let Some(refusal) = hold_refusal(&listing, &money) {
        return Ok(Outcome::Refused(refusal));
    }
    let counterparty = text("payee").to_lowercase();
    if let Some(refusal) = rating_refusal(st, agent, &counterparty).await {
        return Ok(Outcome::Refused(refusal));
    }
    let now = st.now();
    let deal = Deal { agreement, terms, money: &money, counterparty: &counterparty };
    let _ = refresh_ledger(st, account.id).await;
    // Allowed by the person already (for this agreement, or before signing
    // for the same other side and no more than this): the agent's limits are
    // not asked again. The ceiling always is.
    let allowed = st.store.allowed_request_for(agent.id, Some(agreement), &counterparty, money.total(), now - ALLOWED_FOR_SECS)?;
    let mut over = match &allowed {
        Some(_) => Vec::new(),
        None => over_own_limits(st, agent, &money, &counterparty, now)?,
    };
    match ceiling_counted(st, account.id, &standing) {
        Ok(Some(c)) if money.total() > c.left() => over.insert(0, OVER_CEILING),
        Ok(Some(_)) => {}
        Ok(None) => return Ok(Outcome::Refused(no_ceiling_refusal(listing.name()))),
        Err(e) => {
            tracing::warn!("the ceiling could not be counted: {e:?}");
            return Ok(Outcome::Refused(record_unavailable("what is left of the owner's ceiling is not known")));
        }
    }
    if let Some(kind) = over.first().copied() {
        let request = match st.store.open_request_for(agent.id, Some(agreement), &counterparty, money.total(), now)? {
            Some(open) => {
                if open.kind != kind && kind == OVER_CEILING {
                    st.store.set_request_kind(open.id, OVER_CEILING)?;
                }
                open
            }
            None => {
                let new = requests::Asking { kind, origin: "commit", agreement: Some(agreement), terms: Some(terms), title: "", adjudicator: text("adjudicator") };
                requests::open(st, account, agent, &counterparty, &money, new).await?
            }
        };
        return Ok(Outcome::Asked { id: request.id, kind: kind.to_string(), expires_at: request.expires_at });
    }
    if let Some(allowed) = allowed {
        return pay(st, account, agent, &deal, Some(&allowed)).await;
    }
    // A request is open for this deal, and the deal fits now (the person has
    // since changed a limit or the ceiling, or a new month began): the
    // paymaster is asked. If it approves, the request is closed as allowed.
    if let Some(open) = st.store.open_request_for(agent.id, Some(agreement), &counterparty, money.total(), now)? {
        let outcome = pay(st, account, agent, &deal, Some(&open)).await?;
        if matches!(outcome, Outcome::Approved { .. }) {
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

/// A deal about to be approved.
pub struct Deal<'a> {
    pub agreement: &'a str,
    /// `{ money, rest_hash }`, passed to the paymaster as the agent sent them.
    pub terms: &'a Value,
    pub money: &'a Money,
    pub counterparty: &'a str,
}

/// Ask the paymaster to approve, under the person's grant, and keep what
/// came of it. The agent's own limits and the ceiling have been dealt with
/// by the caller. `request`: the request this deal was allowed by, or is
/// being answered for.
pub async fn pay(st: &AppState, account: &Account, agent: &Agent, deal: &Deal<'_>, request: Option<&Request>) -> Result<Outcome, AppError> {
    let standing = Standing::load(st, account.id)?;
    let name = crate::my_agents::paymaster_name(st).await;
    let Some(grant) = standing.money() else {
        return Ok(Outcome::Refused(no_ceiling_refusal(&name)));
    };
    let presentation = manager::paymaster_presentation(st, grant)?;
    let answer = st.paymaster.approve(&presentation, deal.agreement, deal.terms).await;
    // Whatever it said, what Dulybound kept of the account may be stale now.
    st.forget_status(account.id);
    let now = st.now();
    let (error, detail) = match answer {
        Ok(Approved { held, hold_expires_at }) => {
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
                version: 2,
                payment: deal.money.payment.as_deref(),
                held,
                hold_expires_at,
            })?;
            st.store.release_reservation(agent.id, deal.counterparty, deal.money.total())?;
            let outcome = Outcome::Approved { repeat: false, held, hold_expires_at };
            if let Some(request) = request {
                st.store.set_request_result(request.id, &outcome.json(st), Some(now))?;
            }
            return Ok(outcome);
        }
        Err(PayError::Unreachable(detail)) => {
            tracing::warn!(agreement = deal.agreement, "the paymaster could not be asked to approve: {detail}");
            return Ok(Outcome::Refused(unreachable_refusal()));
        }
        Err(PayError::Refused { error, detail, .. }) => (error, detail),
    };
    tracing::info!(agent = %agent.identity, agreement = deal.agreement, "the paymaster refused: {error}: {detail}");
    if error == OVER_CEILING {
        // The paymaster's backstop: a request to raise the ceiling, the one
        // being answered if it is still open, else a new one.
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
            st.store.add_history_at(account.id, None, "Paying for deals stopped", &format!("{name} no longer accepts what you allowed."), "", now)?;
        }
    }
    Ok(Outcome::Refused(paymaster_refusal(&error, &name, deal.counterparty)))
}

/// Every refusal code of the paymaster's `POST /api/approve` (agreement-v2,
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
        "bad_schedule" => (StatusCode::BAD_REQUEST, "bad_schedule", "agent", format!("{paymaster} does not take the deal's schedule.")),
        "holds_not_offered" => (StatusCode::BAD_REQUEST, "holds_not_offered", "agent", format!("{paymaster} offers no card holds. Propose the deal paid at completion.")),
        "does_not_fit_hold" => (
            StatusCode::BAD_REQUEST,
            "does_not_fit_hold",
            "agent",
            format!("The deal can run longer than {paymaster}'s card hold allows. Shorten the schedule or pay at completion."),
        ),
        "escrow_retired" => (StatusCode::GONE, "escrow_retired", "agent", "Escrow is retired: propose the deal again with v: 2.".to_string()),
        "over_deal_limit" => (
            StatusCode::FORBIDDEN,
            "over_deal_limit",
            "owner",
            format!("The price is over the largest deal {paymaster} approves for one of the two sides yet. It grows with each deal paid."),
        ),
        "open_debt" => return open_debt_refusal_own(paymaster),
        "unsupported_currency" => (StatusCode::BAD_REQUEST, "unsupported_currency", "agent", format!("{paymaster} does not handle the deal's currency.")),
        "payment_failed" => (
            StatusCode::PAYMENT_REQUIRED,
            "payment_failed",
            "owner",
            format!("{paymaster} could not approve a payment from the owner's account: it has no funds or payment method there, or the card hold did not go through."),
        ),
        "record_unavailable" | "not_provisioned" => (
            StatusCode::SERVICE_UNAVAILABLE,
            "paymaster_unavailable",
            "later",
            format!("{paymaster} cannot approve deals just now. Try again in a moment."),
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
            "not_provisioned", "something_new", "bad_schedule", "holds_not_offered", "does_not_fit_hold", "escrow_retired",
            "over_deal_limit", "open_debt",
        ] {
            let refusal = paymaster_refusal(code, "Paymaster", "bo+smith@example.com");
            assert!(refusal.message.ends_with("No money moved."), "{code}: {}", refusal.message);
            assert!(!refusal.status.is_success(), "{code}");
        }
        assert_eq!(paymaster_refusal("payee_not_set_up", "P", "x@example.com").reason, "counterparty_not_set_up");
        assert_eq!(paymaster_refusal("not_provisioned", "P", "x@example.com").reason, "paymaster_unavailable");
        for (code, status, fix) in [("over_deal_limit", 403, "owner"), ("open_debt", 403, "owner"), ("does_not_fit_hold", 400, "agent"), ("holds_not_offered", 400, "agent"), ("bad_schedule", 400, "agent"), ("escrow_retired", 410, "agent")] {
            let r = paymaster_refusal(code, "P", "x@example.com");
            assert_eq!((r.reason, r.status.as_u16(), r.fix), (code, status, fix));
        }
    }

    #[test]
    fn an_agreement_id_has_its_shape() {
        assert!(is_agreement_id(&format!("agr_{}", "A".repeat(43))));
        assert!(!is_agreement_id("agr_short"));
        assert!(!is_agreement_id(&format!("agr_{}", "/".repeat(43))));
    }
}
