//! Requests to the person: a deal one of their agents wants that is over the
//! agent's own limit or budget.
//!
//! A request is opened by `money.rs` when the agent asks before signing,
//! mailed to the person's private address, and answered at `/requests/:id`,
//! by its owner only:
//!
//!   * Decline;
//!   * Allow this one: the deal goes ahead and the agent's limits stay;
//!   * Allow and raise the limit: the same, and the limit it was over is
//!     raised to a figure the person can edit.
//!
//! Allowing one lets that deal through when the agent asks again: the one with
//! its id on the record, which stands for every one of its terms. Any other
//! deal is another question. An agent the MCP server runs is
//! waiting on that question; one with its own key can poll
//! `POST /api/requests/poll`.

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::{Form, Json};
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::indexer::Record;
use crate::limits;
use crate::mail::{simple_html, Mail};
use crate::manager;
use crate::money::{self, NEW_ADJUDICATOR, OVER_BUDGET, OVER_LIMIT, THEIR_OFFER, UNKNOWN_ADJUDICATOR};
use crate::paymaster::Money;
use crate::record::{self, Names, Who};
use crate::routes::{check_csrf, nav_for, person, redirect, AppState, Shared};
use crate::store::{Account, Agent, NewRequest, Request, Session, REQUEST_ALLOWED, REQUEST_DECLINED, REQUEST_OPEN};

/// A request waits a day for its answer.
pub const TTL_SECS: i64 = 24 * 60 * 60;
/// A hosted agent's request is mailed only if not seen within this.
pub const MAIL_AFTER_SECS: i64 = 10 * 60;
/// How often an agent should ask what became of its request, in seconds.
pub const POLL_INTERVAL_SECS: i64 = 5;
const POLLS_PER_MINUTE: u32 = 120;

/// What a request is opened about.
pub struct Asking<'a> {
    pub kind: &'a str,
    /// The deal's id on the record: what is allowed.
    pub deal: &'a str,
    /// The job, in the agent's words, when it gave one.
    pub title: &'a str,
    /// What else the terms say of the job.
    pub work: &'a str,
    pub adjudicator: &'a str,
    /// Who gets the contribution, when the deal names somebody.
    pub contribution_to: &'a str,
    /// Whether the agent would be paid for this deal, not pay.
    pub selling: bool,
    /// Whether the other side proposed it.
    pub theirs: bool,
}

/// Text somebody else wrote, as one line that shows as it reads: without
/// control characters, and without those that hide or turn what is around them.
pub fn plain(text: &str, most: usize) -> String {
    let hidden = |c: char| matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
    let shown: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control() && !hidden(*c)).collect();
    let shown = shown.trim();
    match shown.char_indices().nth(most) {
        Some((end, _)) => format!("{}\u{2026}", &shown[..end]),
        None => shown.to_string(),
    }
}

/// What a deal's terms say of the job besides its title, in words.
pub fn work_words(work: &Value) -> String {
    let said = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let all: Vec<String> = work.as_object().into_iter().flatten().filter(|(k, _)| *k != "title").map(|(k, v)| if k == "description" { said(v) } else { format!("{k}: {}", said(v)) }).collect();
    plain(&all.join(" \u{b7} "), 3000)
}

/// Open a request and put its mail in the outbox. The mail is sent later by
/// the outbox's own task, so nothing about sending can fail this call.
pub async fn open(st: &AppState, account: &Account, agent: &Agent, counterparty: &str, money: &Money, asking: Asking<'_>) -> Result<Request, AppError> {
    let now = st.now();
    let deal = json!({
        "title": asking.title, "work": asking.work, "adjudicator": asking.adjudicator,
        "contribution_to": plain(asking.contribution_to, 200), "money": money.json(), "selling": asking.selling, "theirs": asking.theirs,
    });
    let id = st.store.create_request(&NewRequest {
        account_id: account.id,
        agent_id: agent.id,
        kind: asking.kind,
        origin: "check",
        agreement_id: Some(asking.deal),
        terms: None,
        deal: &deal,
        counterparty,
        currency: &money.currency,
        price: money.price,
        // The fees and the contribution are the buyer's.
        total: if asking.selling { money.price } else { money.total() },
        now,
        ttl_secs: TTL_SECS,
        test: agent.test,
    })?;
    let request = st.store.request(id, now)?.ok_or_else(|| AppError::Internal("a request that was not kept".into()))?;
    let seen = Seen::of(st, &request, agent).await?;
    let mail = seen.mail(st, &account.address);
    // A hosted agent shows its person the link itself; the mail goes only
    // if the request is not seen within MAIL_AFTER_SECS.
    let send_at = if agent.hosted() { now + MAIL_AFTER_SECS } else { now };
    st.store.enqueue_mail_at(account.id, Some(id), &mail.to, &mail.subject, &mail.text, &mail.html, now, send_at)?;
    st.mail_wake.notify_one();
    Ok(request)
}

// --------------------------------------------------------------------------
// A request as it stands now
// --------------------------------------------------------------------------

/// A request with everything the page and the mail say about it, as of now:
/// the deal, the other side's record, and the agent's limits and budget.
pub struct Seen {
    pub request: Request,
    pub agent: Agent,
    pub other: Who,
    /// The other side's rating, deals settled and disputes lost, when the
    /// indexer could be read.
    pub card: Option<(i64, i64, i64)>,
    /// Whether the indexer could be read.
    pub read: bool,
    /// Whether Dulybound knows who would rule a dispute.
    pub judge_known: bool,
    pub money: Money,
    pub single_deal: u64,
    pub budget: u64,
    /// Signed for by the agent this calendar month.
    pub used: u64,
    /// When the next month starts.
    pub month_ends: i64,
    pub paymaster: String,
}

impl Seen {
    pub async fn of(st: &AppState, request: &Request, agent: &Agent) -> Result<Self, AppError> {
        let money = Money::from_json(&request.deal["money"]).ok_or_else(|| AppError::Internal("a request without its money".into()))?;
        let names = Names { handle_domain: &st.config.handle_domain, store: &st.store };
        let card = Record(&*st.indexer, request.test).reputation(&request.counterparty).await;
        let read = !matches!(&card, Err(e) if !matches!(e, crate::indexer::IndexError::NotFound));
        let card = card.ok();
        let other = names.who(&request.counterparty, card.as_ref().and_then(|c| c["grantor"].as_str()));
        let card = card.and_then(|c| {
            Some((c["score"].as_f64()?.round() as i64, c["counts"]["settled_ok"].as_i64().unwrap_or(0), c["counts"]["rulings_against"].as_i64().unwrap_or(0)))
        });
        let _ = money::refresh_ledger(st, request.account_id).await;
        let (used, month_ends) = money::budget_used(st, agent, st.now())?;
        Ok(Self {
            request: request.clone(),
            agent: agent.clone(),
            other,
            card,
            read,
            judge_known: request.deal["adjudicator"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(&st.config.adjudicator)),
            single_deal: limits::get(&agent.limits, "single_deal"),
            budget: limits::get(&agent.limits, "budget"),
            used,
            month_ends,
            paymaster: crate::paymaster::listing(st).await.name().to_string(),
            money,
        })
    }

    fn total(&self) -> u64 {
        self.money.total()
    }

    pub fn over_limit(&self) -> bool {
        self.total() > self.single_deal
    }

    pub fn over_budget(&self) -> bool {
        self.used + self.total() > self.budget
    }

    /// "Rated 92, 14 deals settled, no disputes lost".
    fn record_line(&self) -> Option<String> {
        let (rating, settled, lost) = self.card?;
        let deals = if settled == 1 { "1 deal settled".to_string() } else { format!("{settled} deals settled") };
        let disputes = match lost {
            0 => "no disputes lost".to_string(),
            1 => "1 dispute lost".to_string(),
            n => format!("{n} disputes lost"),
        };
        Some(format!("rated {rating}, {deals}, {disputes}"))
    }

    /// The other side by name, and whose it is.
    fn whose(&self) -> String {
        let by = self.other.owner.as_ref().map(record::Owner::line).unwrap_or_default();
        match (by.is_empty(), self.other.name == self.other.identity) {
            (false, _) => format!("{} (run by {by})", self.other.name),
            (true, false) if !self.other.name.starts_with('@') => format!("{} ({})", self.other.name, self.other.identity),
            _ => self.other.name.clone(),
        }
    }

    fn selling(&self) -> bool {
        self.request.deal["selling"] == true
    }

    fn theirs(&self) -> bool {
        self.request.deal["theirs"] == true
    }

    fn job(&self) -> &str {
        self.request.deal["title"].as_str().unwrap_or_default()
    }

    /// "Scout wants a deal over its limit".
    fn title(&self) -> String {
        let name = &self.agent.display;
        match self.request.kind.as_str() {
            OVER_BUDGET => format!("{name} wants a deal over its budget"),
            UNKNOWN_ADJUDICATOR => format!("{name} wants a deal with an adjudicator Dulybound does not know"),
            THEIR_OFFER => format!("{name} was asked to pay for a deal"),
            NEW_ADJUDICATOR => format!("{name} wants another adjudicator for a deal"),
            _ => format!("{name} wants a deal over its limit"),
        }
    }

    /// The money lines, in words: the price and the three things beside it.
    fn money_sentence(&self) -> String {
        let m = &self.money;
        if self.selling() {
            return format!(
                "It would be paid {} once the work is accepted. In a dispute, whoever rules says if it is paid, and which side pays the adjudicator\u{2019}s fee of {}.",
                limits::dollars(m.price),
                limits::dollars(m.adjudicator_fee)
            );
        }
        format!(
            "It may cost {} in all, {}: the price of {}, the paymaster\u{2019}s fee of {}, the adjudicator\u{2019}s fee of {} (only if there is a dispute) and a contribution of {}.",
            limits::dollars(m.total()),
            if m.held() { "held on the card when the deal begins" } else { "paid when the work is done" },
            limits::dollars(m.price),
            limits::dollars(m.paymaster_fee),
            limits::dollars(m.adjudicator_fee),
            limits::dollars(m.contribution),
        )
    }

    /// The mail for a new request: the canvas's notification, with the real figures.
    pub fn mail(&self, st: &AppState, to: &str) -> Mail {
        let name = &self.agent.display;
        let price = limits::dollars(self.money.price);
        let tail = match self.request.kind.as_str() {
            OVER_BUDGET => "over its budget",
            UNKNOWN_ADJUDICATOR => "with an adjudicator Dulybound does not know",
            NEW_ADJUDICATOR => "with another adjudicator",
            THEIR_OFFER => "as they proposed",
            _ => "over its limit",
        };
        // Whose it is: any two people's agents may have one name.
        let whose = self.whose();
        let subject = format!("{name} wants to {} {whose} for {price}, {tail}", if self.selling() { "sell to" } else { "buy from" });
        // Nothing the other side wrote goes into a mail of Dulybound's: the
        // job is on the page.
        let mut first = format!("{name} wants a deal with {whose}");
        if let Some(line) = self.record_line() {
            first.push_str(&format!(" ({line})"));
        }
        first.push_str(&format!(": {price}"));
        if let Some(s) = self.money.schedule {
            first.push_str(&format!(", delivered within {}", record::span(s.deliver_secs)));
        }
        first.push('.');
        let left = self.budget.saturating_sub(self.used);
        let why = match self.request.kind.as_str() {
            OVER_BUDGET => format!(
                "It is over what is left of {name}\u{2019}s budget this month ({} of {}), so {name} is waiting for you.",
                limits::dollars(left),
                limits::dollars(self.budget)
            ),
            UNKNOWN_ADJUDICATOR | NEW_ADJUDICATOR => format!("A dispute would be ruled by somebody Dulybound does not know, so {name} is waiting for you. The request says who."),
            THEIR_OFFER => format!("They proposed this deal, not {name}, so {name} is waiting for you. Allow it only if you wanted this."),
            _ => {
                let fits = if self.over_budget() { "It is also over this month\u{2019}s budget." } else { "It fits this month\u{2019}s budget." };
                format!("{fits} It is over {name}\u{2019}s largest single deal of {}, fees included, so {name} is waiting for you.", limits::dollars(self.single_deal))
            }
        };
        let link = format!("{}/requests/{}", st.config.origin, self.request.id);
        let closes = format!(
            "The request closes on {} at {} UTC. Nothing is {} unless you allow it.",
            record::day(Some(self.request.expires_at)),
            record::clock(Some(self.request.expires_at)),
            if self.selling() { "signed" } else { "spent" }
        );
        let paragraphs = vec![first, self.money_sentence(), why];
        let text = format!("{}\n\nSee the request: {link}\n\n{closes}\n", paragraphs.join("\n\n"));
        let html = simple_html(&paragraphs, ("See the request", &link), &[closes]);
        Mail { to: to.to_string(), subject, text, html }
    }

    /// The page's variables.
    fn vars(&self) -> Value {
        let r = &self.request;
        let m = &self.money;
        let d = limits::dollars;
        let total = self.total();
        let when = |t: i64| record::day_time(Some(t)).to_uppercase();
        let mode = match r.kind.as_str() {
            NEW_ADJUDICATOR => "replace",
            _ if self.over_limit() || self.over_budget() => "limit",
            _ if !self.judge_known => "judge",
            _ if self.theirs() => "theirs",
            _ => "fits",
        };
        let signed = r.result.as_ref().is_some_and(|x| x["ok"] == true);
        let left = self.budget.saturating_sub(self.used);
        let mut v = json!({
            "id": r.id, "view": r.state, "mode": mode, "kind": r.kind,
            "when": record::full(Some(r.created_at)), "until": when(r.expires_at),
            "answered": r.answered_at.map(when).unwrap_or_default(),
            "title": self.title(), "agent": self.agent.display,
            "other": self.other.json(), "job": self.job(),
            "price": d(m.price), "paymaster_fee": d(m.paymaster_fee), "adjudicator_fee": d(m.adjudicator_fee),
            "contribution": d(m.contribution), "total": d(total),
            "due": m.schedule.map(|s| format!("within {} of the start", record::span(s.deliver_secs))).unwrap_or_default(),
            "card": self.card.map(|(rating, settled, lost)| json!({ "rating": rating, "settled": settled, "lost": lost })),
            "record_line": self.record_line().unwrap_or_default(),
            "single_deal": d(self.single_deal), "budget": d(self.budget), "used": d(self.used),
            "left": d(left), "left_after": d(left.saturating_sub(total)),
            "over_limit": self.over_limit(), "over_limit_by": d(total.saturating_sub(self.single_deal)),
            "over_budget": self.over_budget(), "over_budget_by": d((self.used + total).saturating_sub(self.budget)),
            "used_pct": pct(self.used, self.budget), "deal_pct": pct(total.min(left), self.budget),
            "month_ends": record::day_long(Some(self.month_ends)),
            "paymaster": self.paymaster,
            "raise_single_deal": d(total), "raise_budget": d(self.used + total),
            "answer": r.answer.clone().unwrap_or_default(),
            "signed": signed,
        });
        v["whose"] = json!(self.whose());
        v["selling"] = json!(self.selling());
        v["theirs"] = json!(self.theirs() && !self.selling());
        v["read"] = json!(self.read);
        v["work"] = r.deal["work"].clone();
        v["adjudicator"] = r.deal["adjudicator"].clone();
        v["judge_known"] = json!(self.judge_known);
        v["contribution_to"] = r.deal["contribution_to"].clone();
        v["rounds"] = json!(m.schedule.map(|s| s.max_revisions));
        v["held"] = json!(m.held());
        // The approve card of a hosted agent (the first deal is the setup).
        // The box starts from the limits as they are, or a first proposal.
        let monthly = if self.budget == 0 { DONT_ASK_MONTHLY } else { self.budget }.max(self.used + total);
        v["hosted"] = json!(self.agent.hosted());
        v["review"] = json!(m.schedule.map(|s| record::span(s.review_secs)).unwrap_or_default());
        // What is paid when the work is done: the adjudicator's fee only if a
        // dispute is ruled, by the side the ruling names (the limits still
        // count it, as the most the deal can cost).
        v["paid"] = json!(d(total.saturating_sub(m.adjudicator_fee)));
        v["dispute_fee"] = json!(if m.adjudicator_fee > 0 { d(m.adjudicator_fee) } else { String::new() });
        v["has_contribution"] = json!(m.contribution > 0);
        v["under_plain"] = json!(limits::decimal(round_up_5(total).max(self.single_deal)));
        v["monthly_plain"] = json!(limits::decimal(monthly));
        v
    }
}

/// "Don't ask me for deals under $5, max $20 per month": the monthly figure
/// the checkbox starts at.
pub const DONT_ASK_MONTHLY: u64 = 20_00;

/// Up to the next whole $5 (a deal of $3.50 → $5.00; $5.00 → $10.00, so
/// the deal itself fits under it).
pub fn round_up_5(cents: u64) -> u64 {
    (cents / 500 + 1) * 500
}

/// A whole percentage of `whole`, at most 100.
pub(crate) fn pct(part: u64, whole: u64) -> u64 {
    if whole == 0 {
        return 0;
    }
    (part.saturating_mul(100) / whole).min(100)
}

// --------------------------------------------------------------------------
// Going ahead with an allowed request
// --------------------------------------------------------------------------

/// Approve an open request once, as the person's Approve does: the e2e
/// harness's hook (`test_hooks.rs`). `Ok(Err(why))` when it cannot be.
pub(crate) async fn approve_once(st: &AppState, id: i64, by: &str) -> Result<Result<(), String>, AppError> {
    let Some(request) = st.store.request(id, st.now())? else {
        return Ok(Err("There is no such request.".into()));
    };
    if request.state != REQUEST_OPEN {
        return Ok(Err(format!("The request is {}.", request.state)));
    }
    let (agent, _) = load(st, &request)?;
    let sentence = format!("Allow {}\u{2019}s deal with {} for {}", agent.display, request.counterparty, limits::dollars(request.total));
    manager::device_confirmation(request.account_id, &sentence)?;
    go_ahead(st, &request, "once", by)?;
    Ok(Ok(()))
}

fn load(st: &AppState, request: &Request) -> Result<(Agent, Account), AppError> {
    let agent = st.store.agent(request.agent_id)?.ok_or_else(|| AppError::Internal("a request without its agent".into()))?;
    let account = st.store.get_account(request.account_id)?.ok_or_else(|| AppError::Internal("a request without its owner".into()))?;
    Ok((agent, account))
}

/// The person allowed an open request (`answer`: `once` or `raise`).
fn go_ahead(st: &AppState, request: &Request, answer: &str, by: &str) -> Result<bool, AppError> {
    let (agent, account) = load(st, request)?;
    let now = st.now();
    let taken = st.store.answer_request(request.id, REQUEST_ALLOWED, answer, None, now)?;
    if taken {
        let what = match answer {
            "raise" => "Allowed a deal, and raised the limit",
            _ if matches!(request.kind.as_str(), UNKNOWN_ADJUDICATOR | NEW_ADJUDICATOR) => "Allowed a deal's adjudicator, once",
            THEIR_OFFER => "Allowed a deal the other side proposed, once",
            _ => "Allowed a deal over the limit, once",
        };
        let detail = format!("With {}, {} in all. Request {}.", request.counterparty, limits::dollars(request.total), request.id);
        st.store.add_history_at(account.id, Some(agent.id), what, &detail, by, now)?;
    }
    Ok(taken)
}

// --------------------------------------------------------------------------
// GET /requests/:id
// --------------------------------------------------------------------------

/// The person's own request, or the response instead. A request that is not
/// theirs is not there.
fn owned(st: &AppState, cookies: &Cookies, id: i64) -> Result<(Session, Request), Response> {
    let session = person(st, cookies, &format!("/requests/{id}"))?;
    match st.store.request(id, st.now()) {
        Ok(Some(request)) if request.account_id == session.account.id => Ok((session, request)),
        Ok(_) => Err(AppError::NotFound.into_response()),
        Err(e) => Err(AppError::from(e).into_response()),
    }
}

async fn page(st: &AppState, session: &Session, request: &Request, error: &str, typed: Option<&HashMap<String, String>>, status: StatusCode) -> Response {
    let build = async {
        let agent = st.store.agent(request.agent_id)?.ok_or_else(|| AppError::Internal("a request without its agent".into()))?;
        let seen = Seen::of(st, request, &agent).await?;
        let mut r = seen.vars();
        for key in ["single_deal", "budget"] {
            if let Some(v) = typed.and_then(|t| t.get(key)) {
                r[format!("raise_{key}")] = json!(v);
            }
        }
        r["error"] = json!(error);
        let mut vars = Map::new();
        vars.insert("csrf".into(), json!(session.csrf));
        vars.insert("r".into(), r);
        st.views.page("pages/request.html", crate::screens::by_route("/requests/:id").title, nav_for(st, "overview", Some(session)), &st.config.origin, vars)
    };
    match build.await {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => AppError::into_response(e),
    }
}

pub async fn request_page(State(st): State<Shared>, cookies: Cookies, Path(id): Path<i64>) -> Response {
    let (session, request) = match owned(&st, &cookies, id) {
        Ok(found) => found,
        Err(away) => return away,
    };
    if let Err(e) = st.store.cancel_waiting_mail(id, st.now()) {
        return AppError::from(e).into_response();
    }
    page(&st, &session, &request, "", None, StatusCode::OK).await
}

/// `/r/:id`: the short link an agent shows its person.
pub async fn short_link(Path(id): Path<i64>) -> Response {
    redirect(&format!("/requests/{id}"))
}

// --------------------------------------------------------------------------
// POST /requests/:id/:answer   (form: csrf, and for `raise` the new figures)
//   decline | approve | once | raise
// --------------------------------------------------------------------------
pub async fn answer(
    State(st): State<Shared>,
    cookies: Cookies,
    Path((id, answer)): Path<(i64, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let (session, request) = match owned(&st, &cookies, id) {
        Ok(found) => found,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let here = format!("/requests/{id}");
    if answer == "take-back" {
        let by = format!("@{}", session.account.handle.as_deref().unwrap_or_default());
        let done = (|| -> Result<(), AppError> {
            if st.store.take_back(id, st.now())? {
                let detail = format!("With {}, {} in all. Request {id}.", request.counterparty, limits::dollars(request.total));
                st.store.add_history_at(session.account.id, Some(request.agent_id), "Took back a deal that was allowed", &detail, &by, st.now())?;
            }
            Ok(())
        })();
        return done.map_or_else(|e| e.into_response(), |()| redirect(&here));
    }
    // Answered or closed since the page was drawn: the page says which.
    if request.state != REQUEST_OPEN {
        return redirect(&here);
    }
    let by = format!("@{}", session.account.handle.as_deref().unwrap_or_default());
    // The approve card: Approve, and with the box ticked, "don't ask me for
    // deals under $N, max $M per month" (the largest single deal and the
    // monthly budget).
    let ticked = answer == "approve" && form.get("dont_ask").map(String::as_str) == Some("1");
    let (answer, form) = match answer.as_str() {
        "approve" if ticked => {
            let mut raised = form.clone();
            raised.insert("single_deal".into(), form.get("under").cloned().unwrap_or_default());
            raised.insert("budget".into(), form.get("monthly").cloned().unwrap_or_default());
            ("raise".to_string(), raised)
        }
        "approve" => ("once".to_string(), form),
        _ => (answer, form),
    };
    let done: Result<Response, AppError> = async {
        let agent = st.store.agent(request.agent_id)?.ok_or_else(|| AppError::Internal("a request without its agent".into()))?;
        let seen = Seen::of(&st, &request, &agent).await?;
        let now = st.now();
        match answer.as_str() {
            "decline" => {
                if st.store.answer_request(id, REQUEST_DECLINED, "decline", None, now)? {
                    let detail = format!("With {}, {} in all. Request {id}.", request.counterparty, limits::dollars(request.total));
                    st.store.add_history_at(session.account.id, Some(agent.id), "Declined a deal", &detail, &by, now)?;
                }
                Ok(redirect(&here))
            }
            "once" | "raise" => {
                let mut sentence = format!("Allow {}\u{2019}s deal with {} for {}", agent.display, request.counterparty, limits::dollars(request.total));
                let mut raised = None;
                if answer == "raise" {
                    // Each limit the deal is over, to a figure that lets it
                    // through; with the box ticked, both as they are typed.
                    let mut new = agent.limits.clone();
                    for (key, over, needs) in [("single_deal", seen.over_limit(), seen.money.total()), ("budget", seen.over_budget(), seen.used + seen.money.total())] {
                        if !over && !ticked {
                            continue;
                        }
                        let typed = form.get(key).map(String::as_str).unwrap_or_default();
                        match limits::parse_money(typed).filter(|figure| *figure >= needs) {
                            Some(figure) => new[key] = json!(figure),
                            None => {
                                let why = format!("To let this deal through, the new figure must be at least {}.", limits::dollars(needs));
                                return Ok(page(&st, &session, &request, &why, Some(&form), StatusCode::UNPROCESSABLE_ENTITY).await);
                            }
                        }
                    }
                    let changes = limits::changes(&agent.kind, &agent.limits, &new);
                    if !changes.is_empty() {
                        sentence = format!("{sentence}. {}", limits::sentence(&agent.display, &changes.iter().collect::<Vec<_>>()));
                        raised = Some((new, changes));
                    }
                }
                manager::device_confirmation(session.account.id, &sentence)?;
                // Answered elsewhere a moment ago: then no limit moves either.
                if !go_ahead(&st, &request, &answer, &by)? {
                    return Ok(redirect(&here));
                }
                if let Some((new, changes)) = raised {
                    st.store.set_agent_limits(agent.id, &new)?;
                    for change in &changes {
                        st.store.add_history_at(session.account.id, Some(agent.id), &change.line, &format!("For request {id}."), &by, now)?;
                    }
                }
                Ok(redirect(&here))
            }
            _ => Err(AppError::NotFound),
        }
    }
    .await;
    match done {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /api/requests/poll  { presentation, id }
//   -> { status: open, expires_at, interval }
//    | { status: allowed }
//    | { status: declined | expired, detail }
// `presentation`: the agent signed in as itself (`money::agent_call`); only
// its own requests are found. Once allowed, the agent asks `check` again and
// goes on to sign.
// --------------------------------------------------------------------------
pub async fn api_poll(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    if let Err(e) = crate::connect::limited(&st, &headers, "request-poll", POLLS_PER_MINUTE) {
        return e.into_response();
    }
    let (agent, _, req) = match money::agent_call(&st, &body).await {
        Ok(found) => found,
        Err(away) => return away,
    };
    let Some(id) = req["id"].as_i64() else {
        return money::Refusal::new(StatusCode::BAD_REQUEST, "bad_request", "agent", "id is the request's number.").response();
    };
    let unknown = || money::Refusal::new(StatusCode::NOT_FOUND, "unknown_request", "agent", "This agent has no request of that number.").response();
    let answer: Result<Response, AppError> = async {
        let mine = |r: Option<Request>| r.filter(|r| r.agent_id == agent.id);
        let Some(request) = mine(st.store.request(id, st.now())?) else {
            return Ok(unknown());
        };
        let body = match request.state.as_str() {
            REQUEST_OPEN => json!({ "status": "open", "expires_at": request.expires_at, "interval": POLL_INTERVAL_SECS }),
            REQUEST_ALLOWED => json!({ "status": "allowed" }),
            state => json!({ "status": state, "detail": "No money moved." }),
        };
        Ok(Json(body).into_response())
    }
    .await;
    match answer {
        Ok(response) => response,
        Err(e) => crate::error::ApiError(e).into_response(),
    }
}

// --------------------------------------------------------------------------
// The overview's "Needs your attention"
// --------------------------------------------------------------------------

/// The person's open requests about test deals (`test`) or about real ones,
/// as the overview's cards.
pub fn open_cards(st: &AppState, account_id: i64, test: bool) -> Result<Vec<Value>, AppError> {
    let names = Names { handle_domain: &st.config.handle_domain, store: &st.store };
    let mut cards = Vec::new();
    for request in st.store.open_requests(account_id, st.now())?.into_iter().filter(|r| r.test == test) {
        let Some(agent) = st.store.agent(request.agent_id)? else { continue };
        let what = match request.kind.as_str() {
            OVER_BUDGET => "over its budget",
            OVER_LIMIT => "over its limit",
            UNKNOWN_ADJUDICATOR => "with an adjudicator Dulybound does not know",
            NEW_ADJUDICATOR => "with another adjudicator",
            THEIR_OFFER => "as they proposed",
            _ => "that needs you",
        };
        cards.push(json!({
            "href": format!("/requests/{}", request.id),
            "title": format!("{} wants a deal {what}", agent.display),
            "other": names.who(&request.counterparty, None).name,
            "job": request.deal["title"].as_str().unwrap_or_default(),
            "price": limits::dollars(request.price),
            "total": limits::dollars(request.total),
            "agent": agent.display,
            "when": record::day_time(Some(request.created_at)).to_uppercase(),
            "closes": record::day_time(Some(request.expires_at)).to_uppercase(),
        }));
    }
    Ok(cards)
}

// --------------------------------------------------------------------------
// GET /requests/:id/timeline   (the owner's session)
//   -> { found: false } | { found: true, href, stamp, steps: [{ title, note, when }] }
// After approving, the approve page becomes the deal: it finds the
// agreement on the record (the request's own, or the agent's newest with
// the same other side, proposed after the request) and shows its timeline.
// --------------------------------------------------------------------------
pub async fn timeline(State(st): State<Shared>, cookies: Cookies, Path(id): Path<i64>) -> Response {
    let (_session, request) = match owned(&st, &cookies, id) {
        Ok(found) => found,
        Err(away) => return away,
    };
    match timeline_of(&st, &request).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn timeline_of(st: &AppState, request: &Request) -> Result<Value, AppError> {
    let agent = st.store.agent(request.agent_id)?.ok_or_else(|| AppError::Internal("a request without its agent".into()))?;
    let rec = Record(&*st.indexer, request.test);
    let unavailable = |e: crate::indexer::IndexError| AppError::Unavailable(format!("The record could not be read: {e:?}"));
    let signed = request.result.as_ref().and_then(|r| r["deal"].as_str()).or(request.agreement_id.as_deref());
    let row = match signed {
        Some(agreement) => rec.agreement(agreement).await.ok(),
        None => {
            let page = rec.agreements(&agent.identity, None, None, 10, None).await.map_err(unavailable)?;
            page.rows.into_iter().find(|row| {
                let other = [record::text(row, "proposer"), record::text(row, "acceptor")].into_iter().any(|p| p.eq_ignore_ascii_case(&request.counterparty));
                other && record::time(row, "proposal_time").is_some_and(|t| t >= request.created_at - 300)
            })
        }
    };
    let Some(row) = row else { return Ok(json!({ "found": false })) };
    let names = Names { handle_domain: &st.config.handle_domain, store: &st.store };
    let sides = record::Sides::of(&names, &row);
    let services = crate::public::adjudicator_names(st).await.unwrap_or_default();
    let number = crate::public::numbers(st, std::slice::from_ref(&row)).ok().and_then(|n| n.first().copied()).unwrap_or(0);
    let (stamp, _) = record::stamp(&row);
    Ok(json!({
        "found": true,
        "href": format!("/deals/{}", record::deal_number(number)),
        "stamp": stamp,
        "steps": record::timeline(&names, &services, &sides, &row, number),
    }))
}
