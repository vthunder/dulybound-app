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

use crate::config::days;
use crate::error::AppError;
use crate::indexer::{IndexError, Record};
use crate::limits;
use crate::lookups::{self, Which};
use crate::manager::Standing;
use crate::paymaster::{month_of, Money, PaymasterListing, ON_COMPLETION};
use crate::requests;
use crate::routes::{AppState, Shared};
use crate::store::{Account, Agent, Commitment, NewCommitment, Weigh, Weighed, AGENT_CONNECTED, AGENT_CUT_OFF, REQUEST_ALLOWED, REQUEST_DECLINED, REQUEST_OPEN};

const CHECKS_PER_MINUTE: u32 = 120;

pub const OVER_LIMIT: &str = "over_limit";
pub const OVER_BUDGET: &str = "over_budget";
/// Inside the limits, and disputes would be ruled by somebody Dulybound does
/// not know.
pub const UNKNOWN_ADJUDICATOR: &str = "unknown_adjudicator";
/// Inside the limits, and the other side proposed it. The limits are for what
/// the agent sets out to buy, not for bills that come to it.
pub const THEIR_OFFER: &str = "their_offer";
/// A deal that is signed is to have an adjudicator Dulybound does not know.
pub const NEW_ADJUDICATOR: &str = "new_adjudicator";
/// How many questions of one agent may wait for its person at a time.
pub const MOST_OPEN: i64 = 5;
/// An offer holds the budget as long as it stands, at most this long before
/// the record is asked what became of it.
const LONGEST_HOLD_SECS: i64 = 8 * 24 * 3600;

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
        UNKNOWN_ADJUDICATOR | NEW_ADJUDICATOR => "This deal names an adjudicator Dulybound does not know, who would rule if there is a dispute. The owner has been asked. No money moved.",
        THEIR_OFFER => "The other side proposed this deal, and this agent would pay for it. The owner is always asked about those. No money moved.",
        _ => "This deal may cost more, with its fees, than this agent's largest single deal. The owner has been asked. No money moved.",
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
/// `unknown_agent` when no agent of that identity was ever connected here;
/// 503 `sign_in_unavailable` when whether it verifies could not be told now.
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
    let verified = st.verifier.verify(presentation, &st.config.origin).await.map_err(|e| match e {
        AppError::InvalidPresentation(detail) => not_signed_in(detail),
        AppError::Unavailable(message) => Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "sign_in_unavailable", "later", message).response(),
        e => e.into_response(),
    })?;
    let identity = verified.as_itself().map_err(not_signed_in)?;
    let agent = match st.store.agent_by_identity(identity) {
        // Its own key's: not one that had the address before.
        Ok(Some(agent)) if agent.holder != verified.holder => return Err(not_signed_in(format!("{identity} signed in as {}, not {}", verified.holder, agent.holder))),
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

/// How long after an offer ends the paymaster may still approve it (an hour
/// from its acceptance).
const APPROVAL_SECS: i64 = 3600;
/// The index is seen not to have a deal at least this long before the deal is
/// given up: one that is read anew from the start lacks many for a while.
const MISSING_SECS: i64 = 86_400;

/// Until when a signed deal can still become one that is charged, if it is
/// not approved yet. When nobody said how long the offer stands: until its
/// month is over, when it no longer matters to the budget.
fn may_be_approved_until(c: &Commitment) -> i64 {
    c.offer_until.unwrap_or_else(|| (c.at + LONGEST_HOLD_SECS).max(month_of(c.at).1)).saturating_add(APPROVAL_SECS)
}

/// Bring the ledger up to date with the record: each signed deal not yet
/// seen paid or ended is looked up (`lookups.rs`). The index has a deal once
/// it is approved, so one it does not have is still open, and holds the
/// budget. It is given up only when it cannot be approved any more, some days
/// have passed, the index has read the record up to then, never had it, and
/// still does not have it a day after it was first missed.
pub async fn refresh_ledger(st: &AppState, account_id: i64) -> Result<(), IndexError> {
    let kept = |e: rusqlite::Error| IndexError::Unavailable(e.to_string());
    let open = st.store.open_approvals(account_id).map_err(kept)?;
    let now = st.now();
    // Asked before the deals: one the index takes in between is then not
    // taken for one it lacks.
    let overdue = |c: &Commitment| !c.known && now > may_be_approved_until(c);
    let read_to = if open.iter().any(overdue) { lookups::read_to(st).await } else { None };
    let rows = lookups::deals(st, open.iter().map(|c| c.agreement_id.as_str()), Which::Due).await;
    let mut failed = None;
    let mut missing = Vec::new();
    for c in &open {
        let row = match rows.get(&c.agreement_id) {
            Some(Ok(row)) => row,
            Some(Err(IndexError::NotFound)) => {
                if overdue(c) {
                    missing.push(c);
                }
                continue;
            }
            Some(Err(e)) => {
                failed = Some(e.clone());
                continue;
            }
            // Not asked for just now.
            None => continue,
        };
        if !c.known {
            st.store.commitment_known(c.id).map_err(kept)?;
        }
        let state = row["state"].as_str().unwrap_or_default();
        // The adjudicator's fee is charged only in a dispute.
        let undisputed = !crate::record::evidence(row).any(|e| crate::record::text(e, "kind") == "dispute")
            && ["opened_block", "ruling_block", "ruling"].iter().all(|k| row[*k].is_null());
        if paid_state(state) {
            // The record's time of the charge when the indexer gives it.
            let at = row["paid_time"].as_i64().unwrap_or(now);
            st.store.mark_paid(c.id, at, undisputed).map_err(kept)?;
        } else if ended_state(state) {
            st.store.mark_ended(c.id, now, undisputed).map_err(kept)?;
        }
    }
    // Offers whose hold ran out, and nobody said that they were signed: one
    // the record shows under way goes on holding, one it never saw accepted
    // is over.
    let stale = st.store.stale_holds(account_id, now).map_err(kept)?;
    let rows = lookups::deals(st, stale.iter().map(|(_, deal)| deal.as_str()), Which::Now).await;
    for (agent, deal) in &stale {
        match rows.get(deal) {
            Some(Ok(row)) if ended_state(row["state"].as_str().unwrap_or_default()) => st.store.drop_offer(*agent, deal).map(|_| ()),
            Some(Ok(_)) => st.store.extend_hold(*agent, deal, now + 3600),
            Some(Err(IndexError::NotFound)) => st.store.drop_offer(*agent, deal).map(|_| ()),
            Some(Err(e)) => {
                failed = Some(e.clone());
                Ok(())
            }
            None => Ok(()),
        }
        .map_err(kept)?;
    }
    let wait = days(st.config.caps.unknown_deal_days);
    for c in missing.into_iter().filter(|c| read_to.is_some_and(|at| at > may_be_approved_until(c))) {
        match c.missing_since {
            None => st.store.commitment_missing(c.id, now).map_err(kept)?,
            Some(since) if now - since >= MISSING_SECS && now - may_be_approved_until(c) > wait => {
                if st.store.give_up_commitment(c.id, now).map_err(kept)? {
                    tracing::info!(agent = c.agent_id, deal = %c.agreement_id, "a signed deal was never approved: it no longer counts");
                }
            }
            Some(_) => {}
        }
    }
    failed.map_or(Ok(()), Err)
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
// More in `deal`: `id`, the id it will have on the record, which is what the
// person allows (needed to pay); `expires_at`, when the offer runs out;
// `work`, the job as its terms have it; `theirs: true`, the other side proposed
// it: one to pay for is always put to the person; `look: true`, only say what the answer
// would be (`{ ok: false, would_ask: true }`): nobody is asked and nothing is
// held; `replace: true`, the deal is signed and is to have `adjudicator` rule
// it instead of who does.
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
    let title = requests::plain(deal["title"].as_str().unwrap_or_default(), 200);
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
    let adjudicator = deal["adjudicator"].as_str().unwrap_or_default().trim().to_lowercase();
    let stranger_rules = adjudicator != st.config.adjudicator;
    let selling = match deal["role"].as_str() {
        Some("payee") => true,
        Some("payer") => false,
        _ => agent.kind == limits::SELLING,
    };
    let theirs = deal["theirs"] == true;
    let work = requests::work_words(&deal["work"]);
    let contribution_to = deal["contribution"]["recipient"].as_str().unwrap_or_default();
    let asking = |kind, id| requests::Asking { kind, deal: id, title: &title, work: &work, adjudicator: &adjudicator, contribution_to, selling, theirs };
    if deal["replace"] == true {
        if !stranger_rules {
            return Ok(ok(None));
        }
        let Some(id) = deal["id"].as_str().filter(|id| is_agreement_id(id)) else {
            return Ok(bad_deal("deal.id is the deal's id on the record (agr_…)"));
        };
        return match st.store.request_about(agent.id, id, Some(&adjudicator), st.now())? {
            Some(r) if r.state == REQUEST_ALLOWED => Ok(ok(Some(("allowed_by", json!(r.id))))),
            about => ask(st, account, agent, &counterparty, &money, about, asking(NEW_ADJUDICATOR, id)).await,
        };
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
        if !stranger_rules {
            return Ok(ok(None));
        }
        // Whoever would rule may be the buyer's friend, and rule that good
        // work is not paid: the person is asked, as when their agent buys.
        let Some(id) = deal["id"].as_str().filter(|id| is_agreement_id(id)) else {
            return Ok(bad_deal("deal.id is the id the deal has on the record (agr_…)"));
        };
        return match st.store.request_about(agent.id, id, None, st.now())? {
            Some(r) if r.state == REQUEST_ALLOWED => Ok(ok(Some(("allowed_by", json!(r.id))))),
            _ if deal["look"] == true => Ok(json!({ "ok": false, "would_ask": true, "error": UNKNOWN_ADJUDICATOR })),
            about => ask(st, account, agent, &counterparty, &money, about, asking(UNKNOWN_ADJUDICATOR, id)).await,
        };
    }
    // Two offers alike are two offers: each is weighed by its own id.
    let Some(id) = deal["id"].as_str().filter(|id| is_agreement_id(id)) else {
        return Ok(bad_deal("deal.id is the id the deal will have on the record (agr_…)"));
    };
    let now = st.now();
    // Deals that ended with no dispute stop counting the adjudicator's fee.
    if let Err(e) = refresh_ledger(st, account.id).await {
        tracing::warn!("the ledger could not be brought up to date: {e:?}");
    }
    let weigh = Weigh {
        agent_id: agent.id,
        agreement_id: id,
        counterparty: &counterparty,
        title: &title,
        total: money.total(),
        single_deal: limits::get(&agent.limits, "single_deal"),
        budget: limits::get(&agent.limits, "budget"),
        month: month_of(now),
        now,
        expires_at: deal["expires_at"].as_i64().map_or(now + RESERVE_SECS, |t| t.saturating_add(3600).clamp(now + 3600, now + LONGEST_HOLD_SECS)),
        offer_until: deal["expires_at"].as_i64().map(|t| t.max(now)),
        most_open: st.config.caps.open_deals,
        stranger_rules,
        theirs,
        look: deal["look"] == true,
        test: agent.test,
    };
    let kind = match st.store.weigh(&weigh)? {
        Weighed::Held { allowed_by } => return Ok(ok(allowed_by.map(|a| ("allowed_by", json!(a))))),
        Weighed::Over { limit: true, .. } => OVER_LIMIT,
        Weighed::Over { .. } => OVER_BUDGET,
        Weighed::StrangerRules => UNKNOWN_ADJUDICATOR,
        Weighed::Theirs => THEIR_OFFER,
        Weighed::TooMany => return Ok(too_many_open(st).json()),
    };
    if weigh.look {
        return Ok(json!({ "ok": false, "would_ask": true, "error": kind }));
    }
    let about = st.store.request_about(agent.id, id, None, now)?;
    ask(st, account, agent, &counterparty, &money, about, asking(kind, id)).await
}

/// Puts a deal to the person, unless they were asked about it already:
/// `about`, the last request for this very deal.
async fn ask(st: &AppState, account: &Account, agent: &Agent, counterparty: &str, money: &Money, about: Option<crate::store::Request>, asking: requests::Asking<'_>) -> Result<Value, AppError> {
    match about {
        Some(r) if r.state == REQUEST_OPEN => return Ok(asked_json(st, &r, false)),
        Some(r) if r.state == REQUEST_DECLINED => {
            return Ok(Refusal::new(StatusCode::FORBIDDEN, "declined", "owner", "The owner did not allow this deal. No money moved.").json());
        }
        _ => {}
    }
    if st.store.open_request_count(agent.id, st.now())? >= MOST_OPEN {
        return Ok(Refusal::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_requests",
            "owner",
            format!("{MOST_OPEN} deals of this agent already wait for its owner's answer. The owner has to answer those first."),
        )
        .json());
    }
    let request = requests::open(st, account, agent, counterparty, money, asking).await?;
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

fn too_many_open(st: &AppState) -> Refusal {
    let message = format!(
        "This agent has {} deals and offers open, the most it may have. It can make another once one of them is paid or ends. No money moved.",
        st.config.caps.open_deals
    );
    Refusal::new(StatusCode::TOO_MANY_REQUESTS, "too_many_open_deals", "later", message)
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
    // One that passed `check` is counted, always. One that did not, beyond the
    // most there may be, is to be told again later: until then no other offer
    // passes either, so no budget is given away.
    if !st.store.may_open(agent.id, deal, st.config.caps.open_deals)? {
        tracing::warn!(agent = agent.id, "a signed deal is not counted yet: too many are open");
        return Ok(Err(too_many_open(st)));
    }
    let allowed = st.store.allowed_request_for(agent.id, deal)?;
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
    if new || st.store.count_again(agent.id, deal)? {
        st.store.release_reservation(agent.id, deal)?;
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
