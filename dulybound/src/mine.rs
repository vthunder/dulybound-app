//! The person's own views: Overview, My deals, one deal (the private view),
//! Payments.
//!
//! Two sources, and nothing else:
//!
//!   * the record, through the index: `/v1/agreements?party=<handle>&role=grantor`
//!     is every deal of the person's agents; `/v1/agents?grantor=` counts them
//!     by state; `/v1/agreements/:id` is one of them. A deal is on the public
//!     record from its approval on;
//!   * Dulybound's own tables: the agents, the ledger of what the hiring
//!     agents signed for through Dulybound (`commitments`: price, the two
//!     fees, the contribution), the requests put to the person, and what
//!     their agents shared of their deals (`sharing.rs`).
//!
//! The terms of a deal, the delivered work, what each side said in a
//! dispute and a ruling's reasons and amounts are between the two agents.
//! Dulybound has them only if the person's own agent shared them; otherwise
//! the private view says so in the place the canvas draws each. The balance
//! and payouts are at the paymaster, and linked.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use chrono::{TimeZone, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::indexer::Record;
use crate::limits;
use crate::paymaster::month_of;
use crate::public::{self, Fail, UNAVAILABLE};
use crate::record::{self, count, text, time, Names, Services, Sides, Stage};
use crate::routes::{nav_for, path_and_query, person, AppState, Shared};
use crate::screens;
use crate::store::{Agent, Commitment, Request, Session, AGENT_CUT_OFF, AGENT_REMOVED};

/// How many of the latest deals the overview reads (its attention cards
/// come from these), and how many it lists.
const OVERVIEW_READ: u32 = 25;
const OVERVIEW_LISTED: usize = 5;
const OVERVIEW_ATTENTION: usize = 5;
const DEALS_PAGE: u32 = 20;
const MOVES_PAGE: usize = 25;
/// The most the indexer gives in one page.
const INDEXER_MAX: u32 = 200;
/// The states of a deal a selling agent is working on or has been paid
/// for: escrow's, and paid at completion's (agreement-v2).
const WORKING_STATES: &str = "approved,disputed,ruled,paid,settled,failed,unpaid";

type Vars = Map<String, Value>;
/// What a page built: its template, its title and its variables.
type Built = Result<(&'static str, String, Vars), Fail>;

fn vars(v: Value) -> Vars {
    match v {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// Render what a page built under the person's nav bar: the page, the 404
/// page, or the shell with [`UNAVAILABLE`] and a 503 when the record could
/// not be read. Never sample content.
fn respond(st: &AppState, session: &Session, route: &str, built: Built) -> Response {
    let screen = screens::by_route(route);
    let nav = nav_for(st, screen.nav.map(|n| n.active).unwrap_or(""), Some(session));
    match built {
        Ok((template, title, vars)) => match st.views.page(template, &title, nav, &st.config.origin, vars) {
            Ok(body) => Html(body).into_response(),
            Err(e) => e.into_response(),
        },
        Err(Fail::NotFound) => AppError::NotFound.into_response(),
        Err(Fail::Internal(e)) => e.into_response(),
        Err(Fail::Unavailable(detail)) => {
            tracing::warn!("the indexer could not be read: {detail}");
            let vars = vars(json!({ "message": UNAVAILABLE }));
            match st.views.page("pages/unavailable.html", screen.plain_title(), nav, &st.config.origin, vars) {
                Ok(body) => (StatusCode::SERVICE_UNAVAILABLE, Html(body)).into_response(),
                Err(e) => e.into_response(),
            }
        }
    }
}

fn names(st: &AppState) -> Names<'_> {
    Names { handle_domain: &st.config.handle_domain, store: &st.store }
}

/// The record's test deals or its real ones, as the person's sandbox switch says.
fn rec<'a>(st: &'a AppState, session: &Session) -> Record<'a> {
    Record(st.indexer.as_ref(), session.account.sandbox)
}

fn upper_day(t: Option<i64>) -> String {
    record::day(t).to_uppercase()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

// --------------------------------------------------------------------------
// The person, their agents and their ledger
// --------------------------------------------------------------------------

struct Mine {
    account_id: i64,
    handle: String,
    /// `handle@<handle domain>`: the account every agent's entries name as grantor.
    grantor: String,
    /// Every agent the person has had, removed ones too: their deals stay the person's.
    agents: Vec<Agent>,
    /// What the person's hiring agents committed through Dulybound, newest first.
    ledger: Vec<Commitment>,
    /// The sandbox switch: everything here is about test deals, or about real ones.
    sandbox: bool,
}

impl Mine {
    fn load(st: &AppState, session: &Session) -> Result<Self, AppError> {
        let handle = session.account.handle.clone().unwrap_or_default();
        Ok(Self {
            account_id: session.account.id,
            sandbox: session.account.sandbox,
            grantor: format!("{handle}@{}", st.config.handle_domain),
            handle,
            // With the limits and the ledger of the money the switch shows.
            agents: st.store.all_agents(session.account.id)?.into_iter().filter(|a| a.test == session.account.sandbox).collect(),
            // Deals on the record before this one (version 1 was escrow) are not
            // in the index.
            ledger: st.store.commitments(session.account.id)?.into_iter().filter(|c| c.version == 2 && c.test == session.account.sandbox).collect(),
        })
    }

    fn agent(&self, identity: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.identity.eq_ignore_ascii_case(identity))
    }

    /// The identity is one of the person's agents: one of theirs in
    /// Dulybound's table, or `handle+name@<handle domain>` under their handle
    /// (this server issues those to no one else).
    fn owns(&self, names: &Names<'_>, identity: &str) -> bool {
        self.agent(identity).is_some() || names.agent_parts(identity).is_some_and(|(h, _)| h.eq_ignore_ascii_case(&self.handle))
    }

    fn committed(&self, agreement: &str) -> Option<&Commitment> {
        self.ledger.iter().find(|c| c.agreement_id == agreement)
    }

    /// The agents shown in lists: all but the removed ones.
    fn listed(&self) -> impl Iterator<Item = &Agent> {
        self.agents.iter().filter(|a| a.state != AGENT_REMOVED)
    }

    fn href(&self, agent: &Agent) -> String {
        format!("/agents/{}/{}", record::encode_segment(&self.handle), record::encode_segment(&agent.name))
    }
}

/// Which side of a deal the person's agents are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Hiring,
    Working,
    Both,
}

fn side_of(mine: &Mine, names: &Names<'_>, row: &Value) -> Option<Side> {
    match (mine.owns(names, text(row, "payer")), mine.owns(names, text(row, "payee"))) {
        (true, true) => Some(Side::Both),
        (true, false) => Some(Side::Hiring),
        (false, true) => Some(Side::Working),
        (false, false) => None,
    }
}

/// The title in a deal's terms: `work.title` as agents write them now, or
/// a bare `title`.
fn terms_title(terms: &Value) -> &str {
    match text(&terms["work"], "title").trim() {
        "" => text(terms, "title").trim(),
        title => title,
    }
}

/// The job's title: from the terms the person's agent shared, else the one
/// it gave asking before signing (or in a request made at commit).
fn job(st: &AppState, account_id: i64, agreement: &str) -> Result<String, AppError> {
    if let Some(title) = crate::sharing::open(st, account_id, agreement)?.terms.as_ref().map(terms_title).filter(|t| !t.is_empty()) {
        return Ok(title.to_string());
    }
    Ok(st
        .store
        .requests_for_agreement(account_id, agreement)?
        .iter()
        .rev()
        .find_map(|r| r.deal["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string))
        .unwrap_or_default())
}

/// What every deal row needs to be drawn.
struct Cx<'a> {
    st: &'a AppState,
    mine: &'a Mine,
    names: Names<'a>,
    services: Services,
    account_id: i64,
}

impl Cx<'_> {
    /// A row of My deals (and, in part, of the overview's list).
    fn deal_row(&self, row: &Value, n: i64) -> Result<Value, AppError> {
        let sides = Sides::of(&self.names, row);
        let (stamp, cls) = record::stamp(row);
        let id = text(row, "id");
        let line = record::line(&sides, row);
        let note = record::more(&self.names, &self.services, &sides, row);
        let job = job(self.st, self.account_id, id)?;
        let shown = record::deal_number(n);
        Ok(json!({
            "cls": cls,
            "stamp": stamp,
            // Under a title, who bought from whom comes before the note.
            "note": if job.is_empty() { note } else { format!("{line}. {note}") },
            "what": if job.is_empty() { line.clone() } else { job },
            "line": line,
            // The price: what the person's agent committed, else what the
            // terms it shared say.
            "amount": price_seen(self.st, self.mine, row).map(limits::dollars).unwrap_or_default(),
            "id": shown,
            "n": shown,
            "when": upper_day(record::latest_time(row)),
        }))
    }

    /// An overview card for a deal that is worth a look, if it is one.
    fn attention(&self, row: &Value, n: i64) -> Option<Value> {
        let sides = Sides::of(&self.names, row);
        let shown = record::deal_number(n);
        let hiring = matches!(side_of(self.mine, &self.names, row), Some(Side::Hiring | Side::Both));
        let v2 = record::is_v2(row);
        let (title, button) = match (v2, text(row, "state")) {
            (true, "delivered") if hiring => (format!("A delivery waits for review on deal {shown}"), "See the deal"),
            (true, "failed") if hiring => (format!("A payment failed on deal {shown}"), "See the deal"),
            (true, "unpaid") if hiring => (format!("An unpaid debt on deal {shown}"), "See the deal"),
            (true, "disputed") => (format!("A dispute is in progress on deal {shown}"), "See the dispute"),
            (true, "ruled") => (format!("A ruling was made on deal {shown}"), "See the ruling"),
            (true, _) => return None,
            _ => match record::stage(row) {
            Stage::Ruled => (format!("A ruling was made on deal {shown}"), "See the ruling"),
            Stage::Disputed | Stage::Opened => (format!("A dispute is in progress on deal {shown}"), "See the dispute"),
            Stage::Committed if hiring && record::delivered(row) && record::first_evidence(row, "acknowledgement").is_none() => {
                (format!("A delivery is waiting on deal {shown}"), "See the deal")
            }
            _ => return None,
            },
        };
        let (stamp, cls) = record::stamp(row);
        Some(json!({
            "cls": cls,
            "stamp": stamp,
            "title": title,
            "text": format!("{}. {}", record::line(&sides, row), record::more(&self.names, &self.services, &sides, row)),
            "id": format!("DEAL {shown} · {}", record::day_time(record::latest_time(row)).to_uppercase()),
            "href": format!("/my/deals/{shown}"),
            "button": button,
        }))
    }
}

/// `/v1/agents?grantor=` rows by identity.
fn by_identity(rows: Vec<Value>) -> HashMap<String, Value> {
    rows.into_iter().map(|r| (text(&r, "identity").to_string(), r)).collect()
}

fn open_deals(row: Option<&Value>) -> i64 {
    let Some(row) = row else { return 0 };
    ["disputed", "ruled", "approved", "failed", "unpaid"]
        .iter()
        .map(|s| count(row, &format!("/agreements/by_status/{s}")))
        .sum()
}

/// What the person's agents signed for and has not been paid yet, and what was
/// paid this calendar month.
fn promised_and_paid(mine: &Mine, now: i64) -> (u64, u64) {
    let (from, until) = month_of(now);
    let promised = mine.ledger.iter().filter(|c| c.paid_at.is_none() && c.ended_at.is_none()).map(|c| c.total).sum();
    let paid = mine.ledger.iter().filter(|c| c.paid_at.is_some_and(|t| t >= from && t < until)).map(Commitment::counted).sum();
    (promised, paid)
}

// --------------------------------------------------------------------------
// GET /overview
// An account with no agent has nothing to show yet: the canvas's
// OverviewEmpty. Otherwise the canvas's Overview, from the person's open
// requests, their deals on the record and their agents.
// --------------------------------------------------------------------------
pub async fn overview(State(st): State<Shared>, cookies: Cookies, uri: Uri) -> Response {
    let session = match person(&st, &cookies, path_and_query(&uri)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let built = overview_vars(&st, &session).await;
    respond(&st, &session, "/overview", built)
}

async fn overview_vars(st: &AppState, session: &Session) -> Built {
    let screen = screens::by_route("/overview");
    if let Err(e) = crate::money::refresh_ledger(st, session.account.id).await {
        tracing::warn!("the ledger could not be brought up to date: {e:?}");
    }
    let mine = Mine::load(st, session)?;
    // What waits for the person's answer.
    let requests = crate::requests::open_cards(st, session.account.id, session.account.sandbox)?;
    // Deals are made only by agents Dulybound connected: no agent, no deals.
    if mine.agents.is_empty() {
        return Ok(("design/new-account.html", screen.title.into(), vars(json!({ "requests": requests }))));
    }
    let r = rec(st, session);
    let (recent, seen, services) = tokio::join!(
        r.agreements(&mine.grantor, Some("grantor"), None, OVERVIEW_READ, None),
        r.agents(&mine.grantor),
        public::adjudicator_names(st),
    );
    let (recent, seen, services) = (recent?, by_identity(seen?), services?);
    let cx = Cx { st, mine: &mine, names: names(st), services, account_id: session.account.id };

    let given = public::numbers(st, &recent.rows)?;
    let attention: Vec<Value> =
        recent.rows.iter().zip(&given).filter_map(|(row, n)| cx.attention(row, *n)).take(OVERVIEW_ATTENTION).collect();
    let deals = recent
        .rows
        .iter()
        .zip(&given)
        .take(OVERVIEW_LISTED)
        .map(|(row, n)| {
            let full = cx.deal_row(row, *n)?;
            Ok(json!({
                "cls": full["cls"], "stamp": full["stamp"], "line": full["line"], "amount": full["amount"],
                "id": format!("DEAL {}", record::deal_number(*n)), "when": full["when"], "n": full["n"],
            }))
        })
        .collect::<Result<Vec<Value>, AppError>>()?;

    // The agents: each one's own line, as the canvas draws it.
    let mut agents = Vec::new();
    for agent in mine.listed() {
        let row = seen.get(&agent.identity);
        let open = plural(open_deals(row) as usize, "deal open", "deals open");
        let mut parts = Vec::new();
        if agent.state == AGENT_CUT_OFF {
            parts.push("Cut off".to_string());
        } else if agent.paused {
            parts.push("Paused".to_string());
        }
        // What it spent of its budget, and how it did on what it sold.
        let budget = crate::pay_pages::budget_vars(st, agent)?;
        if !budget.is_null() && limits::get(&agent.limits, "budget") > 0 {
            parts.push(format!("Used {} of {} this month", text(&budget, "used"), text(&budget, "of")));
        }
        let settled = row.map(record::completed).unwrap_or(0);
        if settled > 0 {
            if let Ok(card) = r.reputation(&agent.identity).await {
                if let Some(score) = card["score"].as_f64() {
                    parts.push(format!("Rating {}", score.round() as i64));
                }
            }
            parts.push(format!("{settled} settled"));
        }
        parts.push(open);
        agents.push(json!({
            "name": agent.display,
            "href": mine.href(agent),
            "line": parts.join(" · "),
        }));
    }

    let (promised, paid) = promised_and_paid(&mine, st.now());
    Ok((
        "pages/overview.html",
        screen.title.into(),
        vars(json!({
            "requests": requests,
            "attention": attention,
            "deals": deals,
            "agents": agents,
            "promised": limits::dollars(promised),
            "paid": limits::dollars(paid),
            "pay": crate::pay_pages::card_vars(st, session.account.sandbox).await,
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /my/deals?status=&agent=&before=
// Every deal the person's agents proposed or signed, newest proposal first,
// a page at a time on the indexer's cursor. `status`: one of the record's
// eight states. `agent`: one agent's name, its deals on the side it works
// (a hiring agent's as the payer, a selling agent's as the payee).
// --------------------------------------------------------------------------
#[derive(Deserialize, Default)]
pub struct DealsQuery {
    /// `buying` (the default) or `selling`.
    pub side: Option<String>,
    pub before: Option<String>,
}

pub async fn my_deals(State(st): State<Shared>, cookies: Cookies, uri: Uri, Query(q): Query<DealsQuery>) -> Response {
    let session = match person(&st, &cookies, path_and_query(&uri)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let built = deals_vars(&st, &session, &q).await;
    respond(&st, &session, "/my/deals", built)
}

async fn deals_vars(st: &AppState, session: &Session, q: &DealsQuery) -> Built {
    let mine = Mine::load(st, session)?;
    let selling = match q.side.as_deref().unwrap_or("") {
        "" | "buying" => false,
        "selling" => true,
        _ => return Err(Fail::NotFound),
    };
    let on_tab = |side: Option<Side>| matches!((selling, side), (false, Some(Side::Hiring | Side::Both)) | (true, Some(Side::Working | Side::Both)));
    let before = q.before.as_deref().filter(|b| !b.is_empty());
    let r = rec(st, session);
    let names = names(st);
    // Deals are made only by agents Dulybound connected: with none, there
    // is nothing to ask the record.
    let mut rows: Vec<Value> = Vec::new();
    let mut next: Option<String> = None;
    let (mut buying_n, mut selling_n) = (0, 0);
    let services = if mine.agents.is_empty() {
        Services::default()
    } else {
        // The counts on the two tabs: the person's latest deals, by side.
        let (all, services) = tokio::join!(r.agreements(&mine.grantor, Some("grantor"), None, INDEXER_MAX, None), public::adjudicator_names(st));
        for row in &all?.rows {
            match side_of(&mine, &names, row) {
                Some(Side::Hiring) => buying_n += 1,
                Some(Side::Working) => selling_n += 1,
                Some(Side::Both) => (buying_n, selling_n) = (buying_n + 1, selling_n + 1),
                None => {}
            }
        }
        // A page of this side's deals: the record's pages hold both sides,
        // so it is read on until this page is full or the record runs out.
        let mut cursor = before.map(str::to_string);
        loop {
            let page = r.agreements(&mine.grantor, Some("grantor"), None, DEALS_PAGE, cursor.as_deref()).await?;
            rows.extend(page.rows.into_iter().filter(|row| on_tab(side_of(&mine, &names, row))));
            next = page.next;
            if next.is_none() || rows.len() >= DEALS_PAGE as usize {
                break;
            }
            cursor = next.clone();
        }
        services?
    };

    let cx = Cx { st, mine: &mine, names, services, account_id: session.account.id };
    let given = public::numbers(st, &rows)?;
    let deals = rows.iter().zip(given).map(|(row, n)| cx.deal_row(row, n)).collect::<Result<Vec<Value>, AppError>>()?;
    let params: Vec<(&str, &str)> = if selling { vec![("side", "selling")] } else { Vec::new() };
    Ok((
        "pages/my-deals.html",
        screens::by_route("/my/deals").title.into(),
        vars(json!({
            "tabs": [
                { "label": format!("Buying {buying_n}"), "href": "/my/deals", "on": !selling },
                { "label": format!("Selling {selling_n}"), "href": "/my/deals?side=selling", "on": selling },
            ],
            "deals": deals,
            "first_page": before.is_none(),
            "older": public::older("/my/deals", &params, next.as_deref()),
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /my/deals/:n
// One deal, as its owner sees it: the record's entries and timeline, what
// the person's agent signed for through Dulybound, what their agent shared of
// it, the requests about it, and the ruling's public outcome. Only for a deal
// one of the person's agents is party to: any other number is the 404 page.
// --------------------------------------------------------------------------
pub async fn my_deal(State(st): State<Shared>, cookies: Cookies, uri: Uri, Path(n): Path<String>) -> Response {
    let session = match person(&st, &cookies, path_and_query(&uri)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let built = deal_vars(&st, &session, &n).await;
    respond(&st, &session, "/my/deals/:n", built)
}

/// What the paymaster has done for the deal, as the record shows it.
fn paymaster_line(row: &Value) -> &'static str {
    match text(row, "state") {
        "approved" => "It approved this deal. It charges the buyer when the work is accepted.",
        "disputed" => "It charges nothing until the adjudicator rules.",
        "ruled" => "It pays as the adjudicator ruled.",
        "paid" => "It charged the buyer and paid the seller.",
        "failed" => "The charge failed. It tries again when the buyer has added funds.",
        "unpaid" => "The charge failed and was not paid in time: it is a debt.",
        "ended" if text(row, "ended") == "unruled" => "Nothing was charged: nobody ruled on the dispute in 30 days.",
        "ended" => "Nothing was charged: the work was not delivered.",
        "refunded" => "Nothing is paid to the seller, as the adjudicator ruled.",
        "settled" => "The debt was paid.",
        _ => "It has not approved this deal.",
    }
}

fn request_kind(request: &Request) -> &'static str {
    match request.kind.as_str() {
        "over_budget" => "Over its budget",
        "unknown_adjudicator" => "An adjudicator Dulybound does not know",
        "their_offer" => "Proposed by the other side",
        "new_adjudicator" => "Another adjudicator",
        _ => "Over its limit",
    }
}

async fn deal_vars(st: &AppState, session: &Session, n: &str) -> Built {
    let (number, id) = public::agreement_of(st, n)?;
    let mine = Mine::load(st, session)?;
    let r = rec(st, session);
    let (row, services) = tokio::join!(r.agreement(&id), public::adjudicator_names(st));
    let (row, services) = (row?, services?);
    // A test deal is in the sandbox only, and a real one never in it.
    if row["test"].as_bool().is_some_and(|test| test != session.account.sandbox) {
        return Err(Fail::NotFound);
    }
    let names = names(st);
    // Only a party's own person: anyone else's deal is not here.
    let side = side_of(&mine, &names, &row).ok_or(Fail::NotFound)?;
    let sides = Sides::of(&names, &row);
    let (stamp, cls) = record::stamp(&row);
    let shown = record::deal_number(number);
    let private = text(&row, "mode") != "public";
    let stage = record::stage(&row);
    let commitment = mine.committed(&id).cloned();

    let services_of = Record::real(st.indexer.as_ref()).providers("paymasters").await.map(|rows| Services::from_rows(&rows)).unwrap_or_default();
    let pm_name = services_of.name(&names, text(&row, "paymaster"));

    // What the person's agent committed here, from Dulybound's ledger.
    let money = commitment.as_ref().map(|c| {
        let by = st.store.agent(c.agent_id).ok().flatten().map(|a| a.display).unwrap_or_default();
        let mut lines = vec![
            json!({ "label": "Price", "amount": limits::dollars(c.price) }),
            json!({ "label": "The paymaster’s fee", "amount": limits::dollars(c.paymaster_fee) }),
            json!({ "label": "The adjudicator’s fee", "amount": limits::dollars(c.adjudicator_fee) }),
        ];
        if c.contribution > 0 {
            lines.push(json!({ "label": "Contribution", "amount": limits::dollars(c.contribution) }));
        }
        // The price went to the seller once paid.
        let paid = matches!(text(&row, "state"), "paid" | "settled");
        json!({
            "lines": lines,
            "total": limits::dollars(c.total),
            "price": limits::dollars(c.price),
            "fee": limits::dollars(c.paymaster_fee),
            "when": record::full(Some(c.at)),
            "by": by,
            "how": if c.held { "A card hold covers it." } else { "Paid when the work is done." },
            "paid": paid.then(|| json!({ "to": sides.payee.name, "amount": limits::dollars(c.price) })),
        })
    });

    // What the person's own agent shared of this deal (sharing.rs). The rest
    // is shown as sealed.
    let opened = crate::sharing::open(st, session.account.id, &id)?;
    let terms = opened.terms.clone();
    let terms_view = terms.as_ref().map(|t| terms_vars(t, &sides));
    let kept = crate::letting_go::words(st, session.account.id, &id, &shown, opened.any())?;
    let gone = kept["gone"].is_string();
    let sealed = json!({
        "off": !session.account.share_deals,
        "gone": gone,
    });

    let signed = record::signed(&row);
    let words = |v: &Value| match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(serde_json::to_string_pretty(other).unwrap_or_default()),
    };

    // The ruling: its outcome is public, its reasons and a split's amounts are
    // the parties', and show here if the person's agent shared them.
    let ruling = row.get("ruling").filter(|r| r.is_object()).map(|public| {
        let ruling = opened.entries.iter().rev().find(|e| text(e, "kind") == "ruling").unwrap_or(public);
        let words = record::outcome_words(record::ruling_outcome(&row)).unwrap_or("");
        let reasons = ruling.get("reasoning").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let amount = |key: &str| ruling.pointer(&format!("/split/{key}")).and_then(Value::as_str).unwrap_or("").to_string();
        let split = (record::ruling_outcome(&row) == "split" && !amount("payee").is_empty() && !amount("payer").is_empty()).then(|| {
            json!([
                { "to": format!("To {}", sides.payee.name), "cls": "t-working", "side": "Seller", "amount": format!("${}", amount("payee")) },
                { "to": format!("Back to {}", sides.payer.name), "cls": "t-hiring", "side": "Buyer", "amount": format!("${}", amount("payer")) },
            ])
        });
        json!({
            "by": services.name(&names, text(&row, "adjudicator")),
            "when": record::full(time(&row, "ruling_time")),
            "words": if words.is_empty() { "Ruled.".to_string() } else { format!("{}{}.", words[..1].to_uppercase(), &words[1..]) },
            "reasons": reasons,
            "split": split,
            "href": format!("/rulings/{shown}"),
        })
    });

    // Afterwards: the record of the person's agent on it, as it stands now.
    let my_agent = match side {
        Side::Working => &sides.payee,
        _ => &sides.payer,
    };
    let afterwards = if matches!(stage, Stage::Ruled | Stage::Settled) {
        match r.reputation(&my_agent.identity).await {
            Ok(card) => {
                let settled = card.pointer("/counts/settled_ok").and_then(Value::as_i64).unwrap_or(0);
                let won = card.pointer("/counts/ruled_mostly_for").and_then(Value::as_i64).unwrap_or(0);
                let rating = card["score"].as_f64().map(|s| format!(" Its rating is {}.", s.round() as i64)).unwrap_or_default();
                format!(
                    "{}\u{2019}s record now shows {} and {}.{rating}",
                    my_agent.name,
                    plural(settled.max(0) as usize, "deal settled", "deals settled"),
                    plural(won.max(0) as usize, "dispute won", "disputes won"),
                )
            }
            Err(_) => String::new(),
        }
    } else {
        String::new()
    };

    // The deal in the order it happened: the record's entries, each with
    // what the person's own agent shared of it, and the requests put to the
    // person where they fell. Last, what is waited for now.
    let who = |identity: &str| sides.side(identity).map(|w| w.name.clone()).unwrap_or_default();
    let sealed_line = |what: &str| {
        if gone {
            "It was deleted, some time after the deal was over.".to_string()
        } else if session.account.share_deals {
            format!("{what} Your agent has not sent it here.")
        } else {
            what.to_string()
        }
    };
    let (_, max_changes) = record::changes_asked(&row);
    // One entry as the page draws it: `n` is its place among those of its
    // kind, `sent` what the person's agent sent of it.
    let dress = |mut item: Value, kind: &str, n: usize, by: &str, sent: Option<&Value>| {
        let title = text(&item, "title").to_string();
        let does = |does: &str| if by.is_empty() { title.clone() } else { format!("{by} {does}") };
        match kind {
            "proposed" => {
                item["title"] = json!(does("proposed the deal"));
                item["note"] = json!("");
                item["terms"] = json!(true);
            }
            "signed" => {
                item["title"] = json!(does("accepted"));
                item["note"] = json!("");
            }
            "approved" => item["title"] = json!(format!("{pm_name} approved the payment")),
            "paid" => item["title"] = json!(format!("{pm_name} paid {}", sides.payee.name)),
            "delivery" => {
                item["title"] = json!(does(if n == 0 { "delivered" } else { "delivered again" }));
                item["note"] = json!("");
                match sent.and_then(|s| words(&s["content"])) {
                    Some(content) => item["pre"] = json!(content),
                    None => item["sealed"] = json!(sealed_line("The work went to the other agent.")),
                }
            }
            "changes" => {
                item["title"] = json!(does("asked for changes"));
                item["note"] = json!("");
                if let Some(note) = sent.and_then(|s| words(&s["note"])) {
                    item["said"] = json!(note);
                }
                if max_changes > 0 {
                    item["small"] = json!(format!("{} of {max_changes} requests for changes used", (n as i64 + 1).min(max_changes)));
                }
            }
            "dispute" | "response" => {
                item["title"] = json!(does(if kind == "dispute" { "disputed" } else { "answered the dispute" }));
                item["note"] = json!("");
                match sent.and_then(|s| words(&s["note"])) {
                    Some(note) => item["said"] = json!(note),
                    None => item["sealed"] = json!(sealed_line("Sealed to the two agents and the adjudicator.")),
                }
            }
            "ruling" => {
                // The ruling's own box has the link.
                item["ruling"] = json!(true);
                item["href"] = Value::Null;
            }
            _ => {}
        }
        item
    };
    let mut nth: HashMap<String, usize> = HashMap::new();
    let mut stream: Vec<(Option<i64>, Value)> = Vec::new();
    for e in record::timeline(&names, &services, &sides, &row, number) {
        let kind = text(&e, "kind");
        let n = {
            let n = nth.entry(kind.to_string()).or_insert(0);
            *n += 1;
            *n - 1
        };
        let sent = opened.entries.iter().filter(|s| text(s, "kind") == kind).nth(n);
        let item = json!({ "title": text(&e, "title"), "when": e["when"], "house": e["house"], "note": e["note"], "href": e["href"], "link": e["link"] });
        stream.push((e["time"].as_i64(), dress(item, kind, n, &who(text(&e, "by")), sent)));
    }
    // What the agent sent that the record's entries above do not show (the
    // record of a deal paid at completion shows no deliveries): in its place
    // by its own time.
    for kind in ["delivery", "changes", "dispute", "response"] {
        let seen = nth.get(kind).copied().unwrap_or(0);
        for (n, sent) in opened.entries.iter().filter(|s| text(s, "kind") == kind).enumerate().skip(seen) {
            let at = time(sent, "time");
            let by = match who(text(sent, "by")) {
                name if name.is_empty() => text(sent, "by").to_string(),
                name => name,
            };
            let item = json!({ "title": "", "when": record::day_time(at).to_uppercase(), "house": false, "note": "", "href": null, "link": null });
            let place = match at {
                Some(at) => stream.iter().position(|(t, _)| t.is_some_and(|t| t > at)).unwrap_or(stream.len()),
                None => stream.len(),
            };
            stream.insert(place, (at, dress(item, kind, n, &by, Some(sent))));
        }
    }
    for q in st.store.requests_for_agreement(session.account.id, &id)? {
        let title = match q.state.as_str() {
            "open" => "Waiting for your answer",
            "allowed" => "You allowed it",
            "declined" => "You declined it",
            _ => "Closed without your answer",
        };
        let at = q.answered_at.unwrap_or(q.created_at);
        let item = json!({ "title": title, "when": record::day_time(Some(at)).to_uppercase(), "house": false, "note": format!("{}.", request_kind(&q)), "href": format!("/requests/{}", q.id), "link": "See the request" });
        // Before the first entry that came after it.
        let place = stream.iter().position(|(t, _)| t.is_some_and(|t| t > at)).unwrap_or(stream.len());
        stream.insert(place, (Some(at), item));
    }
    // Last, where it stands: what is waited for, or how it ended.
    let open = match record::v2_state(&row) {
        Some(state) => matches!(state, "approved" | "delivered" | "changes" | "disputed" | "failed" | "ruled"),
        None => matches!(stage, Stage::Proposed | Stage::Accepted | Stage::Committed | Stage::Disputed | Stage::Opened),
    };
    let stands = match record::v2_words(&names, &services, &sides, &row) {
        Some(words) => Some(words),
        None => open.then(|| record::summary(&sides, &row)),
    };
    if let Some(stands) = stands {
        let mut item = json!({ "title": if open { "Now" } else { "How it ended" }, "when": "", "house": false, "note": stands, "href": null, "link": null });
        if open {
            item["open"] = json!(true);
        }
        stream.push((None, item));
    }
    let stream: Vec<Value> = stream.into_iter().map(|(_, item)| item).collect();

    let job = job(st, session.account.id, &id)?;
    let party = |who: &record::Who| {
        let mut v = who.json();
        v["mine"] = json!(mine.owns(&names, &who.identity));
        v
    };
    let adjudicator = text(&row, "adjudicator");
    Ok((
        "pages/my-deal.html",
        format!("Deal {shown}, private view"),
        vars(json!({
            "n": shown,
            "cls": cls,
            "stamp": stamp,
            "private": private,
            "tab": if side == Side::Working { json!({ "label": "Selling", "href": "/my/deals?side=selling" }) } else { json!({ "label": "Buying", "href": "/my/deals" }) },
            "headline": if job.is_empty() { record::line(&sides, &row) } else { job },
            "bought": if signed { "bought from" } else { "would buy from" },
            "price": price_seen(st, &mine, &row).map(limits::dollars),
            "hiring": party(&sides.payer),
            "working": party(&sides.payee),
            "paymaster": { "name": pm_name, "line": paymaster_line(&row) },
            "adjudicator": if adjudicator.is_empty() { String::new() } else { services.name(&names, adjudicator) },
            "charged": match text(&row, "state") {
                "paid" | "settled" => "Yes",
                "ended" | "refunded" => "Nothing",
                _ => "Not yet",
            },
            "money": money,
            "terms": terms_view,
            "sealed": sealed,
            "kept": kept,
            "ruling": ruling,
            "stream": stream,
            "afterwards": afterwards,
        })),
    ))
}

/// The terms as the private deal page draws them: what each side owes and
/// by when, the price, and the whole object for anyone who wants it.
fn terms_vars(terms: &Value, sides: &Sides) -> Value {
    let name = |who: &str| sides.side(who).map(|w| w.name.clone()).unwrap_or_else(|| who.to_string());
    let obligations: Vec<Value> = terms
        .get("obligations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|o| {
            json!({
                "who": name(text(o, "by")),
                "what": text(o, "what"),
                "due": o.get("deadline_at").and_then(Value::as_i64).map(|t| record::full(Some(t))),
            })
        })
        .collect();
    let price = terms.get("price").map(|p| match (text(p, "amount"), text(p, "currency")) {
        (amount, "USD") if !amount.is_empty() => format!("${amount}"),
        (amount, currency) if !amount.is_empty() => format!("{amount} {currency}"),
        _ => String::new(),
    });
    // What the work is, beyond its title: the description first, then
    // whatever else the two agents wrote.
    let words = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    let work = terms.get("work").and_then(Value::as_object);
    let description = work.and_then(|w| w.get("description")).map(&words).unwrap_or_default();
    let more: Vec<Value> = work
        .into_iter()
        .flatten()
        .filter(|(k, v)| !matches!(k.as_str(), "title" | "description") && !v.is_null())
        .map(|(k, v)| json!({ "label": k.replace('_', " "), "text": words(v) }))
        .collect();
    // The clock and how it is paid.
    let mut rules: Vec<Value> = Vec::new();
    let secs = |k: &str| terms["schedule"].get(k).and_then(Value::as_i64);
    if let Some(s) = secs("deliver_secs") {
        rules.push(json!({ "label": "Time to deliver", "text": record::span(s) }));
    }
    if let Some(s) = secs("review_secs") {
        rules.push(json!({ "label": "Time to review each delivery", "text": record::span(s) }));
    }
    if let Some(n) = secs("max_revisions") {
        rules.push(json!({ "label": "Requests for changes", "text": if n == 0 { "None".to_string() } else { format!("Up to {n}") } }));
    }
    match text(terms, "payment") {
        "held" => rules.push(json!({ "label": "Payment", "text": "A card hold at approval, charged when the work is accepted" })),
        "on_completion" => rules.push(json!({ "label": "Payment", "text": "Charged when the work is accepted" })),
        _ => {}
    }
    // The salts are what makes the hash private; nothing to read in them.
    let mut shown = terms.clone();
    if let Some(m) = shown.as_object_mut() {
        m.remove("salt");
        m.remove("money_salt");
    }
    json!({
        "title": terms_title(terms),
        "description": description,
        "more": more,
        "rules": rules,
        "obligations": obligations,
        "price": price.filter(|p| !p.is_empty()),
        "evidence": text(terms, "evidence"),
        "full": serde_json::to_string_pretty(&shown).unwrap_or_default(),
    })
}

// --------------------------------------------------------------------------
// GET /payments?page=
// What the person's agents pay and are paid, in one list: what they signed
// for through Dulybound (its ledger), and the deals they sell (the record,
// where the paymaster writes when it pays; the price is in the terms the
// person's agent shared).
// --------------------------------------------------------------------------
#[derive(Deserialize, Default)]
pub struct MoneyQuery {
    pub page: Option<usize>,
}

pub async fn payments(State(st): State<Shared>, cookies: Cookies, uri: Uri, Query(q): Query<MoneyQuery>) -> Response {
    let session = match person(&st, &cookies, path_and_query(&uri)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let built = payments_vars(&st, &session, q.page.unwrap_or(1).max(1)).await;
    respond(&st, &session, "/payments", built)
}

/// Money and Earnings are one page now.
pub async fn to_payments() -> Response {
    crate::routes::redirect("/payments")
}

/// The record's rows for the deals in the ledger that were paid or are to be:
/// the person's latest in one call, and any other one by itself.
async fn ledger_rows(st: &AppState, session: &Session, mine: &Mine) -> Result<HashMap<String, Value>, Fail> {
    let mut rows = HashMap::new();
    if mine.ledger.is_empty() {
        return Ok(rows);
    }
    let r = rec(st, session);
    for row in r.agreements(&mine.grantor, Some("grantor"), None, INDEXER_MAX, None).await?.rows {
        rows.insert(text(&row, "id").to_string(), row);
    }
    // One that ended with nothing to pay is not shown.
    let shown = mine.ledger.iter().filter(|c| c.paid_at.is_some() || c.ended_at.is_none());
    let missing: Vec<&str> = shown.map(|c| c.agreement_id.as_str()).filter(|id| !rows.contains_key(*id)).collect();
    for (id, answer) in crate::lookups::deals(st, missing, crate::lookups::Which::All).await {
        match answer {
            Ok(row) => {
                rows.insert(id, row);
            }
            Err(crate::indexer::IndexError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(rows)
}

/// Deal numbers for these agreement ids: from their rows where the record
/// has them (oldest proposal first), else in the order given.
fn numbers_of(st: &AppState, ids: &[&str], rows: &HashMap<String, Value>) -> Result<HashMap<String, i64>, Fail> {
    let with_rows: Vec<Value> = ids.iter().filter_map(|id| rows.get(*id).cloned()).collect();
    let mut out: HashMap<String, i64> = HashMap::new();
    for (row, n) in with_rows.iter().zip(public::numbers(st, &with_rows)?) {
        out.insert(text(row, "id").to_string(), n);
    }
    let rest: Vec<&str> = ids.iter().copied().filter(|id| !out.contains_key(*id)).collect();
    for (id, n) in rest.iter().zip(st.store.deal_numbers(&rest)?) {
        out.insert(id.to_string(), n);
    }
    Ok(out)
}

async fn payments_vars(st: &AppState, session: &Session, page: usize) -> Built {
    // The ledger is brought up to date with the record first (paid, ended).
    if let Err(e) = crate::money::refresh_ledger(st, session.account.id).await {
        tracing::warn!("the ledger could not be brought up to date: {e:?}");
    }
    let mine = Mine::load(st, session)?;
    let mut rows = ledger_rows(st, session, &mine).await?;
    let (_, sold) = sellers(st, &mine).await?;
    for row in &sold {
        rows.entry(text(row, "id").to_string()).or_insert_with(|| row.clone());
    }
    let mut ids: Vec<&str> = mine.ledger.iter().rev().map(|c| c.agreement_id.as_str()).collect();
    ids.extend(sold.iter().map(|r| text(r, "id")).filter(|id| mine.committed(id).is_none()));
    let numbers = numbers_of(st, &ids, &rows)?;
    let names = names(st);
    let (from, until) = month_of(st.now());
    let this_month = |at: i64| at >= from && at < until;
    let (mut paid_out, mut received, mut to_pay, mut to_receive) = (0u64, 0u64, 0u64, 0u64);

    // One line per payment: its title, who pays whom, and the signed amount.
    let line = |id: &str, at: i64, state: &str, amount: String| -> Result<(i64, Value), AppError> {
        let shown = record::deal_number(numbers[id]);
        let row = rows.get(id);
        let job = job(st, session.account.id, id)?;
        let sides = row.map(|row| Sides::of(&names, row));
        Ok((
            at,
            json!({
                "when": upper_day(Some(at)),
                "what": if job.is_empty() { format!("Deal {shown}") } else { job },
                "who": sides.map(|s| format!("{} to {}", s.payer.name, s.payee.name)).unwrap_or_default(),
                "state": state,
                "amount": amount,
                "href": format!("/my/deals/{shown}"),
            }),
        ))
    };
    let mut moves: Vec<(i64, Value)> = Vec::new();
    // What the person's agents pay: everything the deal costs them.
    for c in &mine.ledger {
        match (c.paid_at, c.ended_at) {
            (Some(at), _) => {
                if this_month(at) {
                    paid_out += c.counted();
                }
                moves.push(line(&c.agreement_id, at, "Paid", format!("\u{2212}{}", limits::dollars(c.counted())))?);
            }
            // It ended with nothing charged: no payment.
            (None, Some(_)) => {}
            (None, None) => {
                to_pay += c.total;
                moves.push(line(&c.agreement_id, c.at, "Pending", format!("\u{2212}{}", limits::dollars(c.total)))?);
            }
        }
    }
    // What they are paid: the price, where the terms were shared.
    for row in &sold {
        let price = price_seen(st, &mine, row);
        let amount = price.map(|p| format!("+{}", limits::dollars(p))).unwrap_or_default();
        let id = text(row, "id");
        if paid(row) {
            let at = paid_time(row).unwrap_or(0);
            if this_month(at) {
                received += price.unwrap_or(0);
            }
            moves.push(line(id, at, "Paid", amount)?);
        } else if matches!(text(row, "state"), "failed" | "unpaid") {
            moves.push(line(id, record::latest_time(row).unwrap_or(0), "Not paid", amount)?);
        } else if record::stage(row) != Stage::Settled {
            to_receive += price.unwrap_or(0);
            moves.push(line(id, record::latest_time(row).unwrap_or(0), "Pending", amount)?);
        }
    }
    moves.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let more = moves.len() > page * MOVES_PAGE;
    let shown_moves: Vec<Value> = moves.into_iter().skip((page - 1) * MOVES_PAGE).take(MOVES_PAGE).map(|(_, m)| m).collect();
    if page > 1 && shown_moves.is_empty() {
        return Err(Fail::NotFound);
    }
    Ok((
        "pages/payments.html",
        screens::by_route("/payments").title.into(),
        vars(json!({
            "moves": shown_moves,
            "earlier": more.then(|| format!("/payments?page={}", page + 1)),
            "month": month_name(from, "%B"),
            "paid": limits::dollars(paid_out),
            "received": limits::dollars(received),
            "to_pay": limits::dollars(to_pay),
            "to_receive": limits::dollars(to_receive),
            "pay": crate::pay_pages::card_vars(st, session.account.sandbox).await,
        })),
    ))
}

/// What each of the person's agents was paid this month, by its identity
/// (lower case), where Dulybound has a figure. Empty when the record cannot
/// be read: the pages that show it do not depend on it.
pub(crate) async fn earned_this_month(st: &AppState, session: &Session) -> HashMap<String, u64> {
    let mut by_agent = HashMap::new();
    let Ok(mine) = Mine::load(st, session) else { return by_agent };
    let Ok((_, sold)) = sellers(st, &mine).await else { return by_agent };
    let (from, until) = month_of(st.now());
    for row in sold.iter().filter(|r| paid(r) && paid_time(r).is_some_and(|t| t >= from && t < until)) {
        if let Some(price) = price_seen(st, &mine, row) {
            *by_agent.entry(text(row, "payee").to_lowercase()).or_insert(0) += price;
        }
    }
    by_agent
}

/// The selling side was paid, in time or late.
fn paid(row: &Value) -> bool {
    matches!(text(row, "state"), "paid" | "settled")
}

/// When the seller was paid: the record's time of payment, else of
/// settlement, else its latest entry.
fn paid_time(row: &Value) -> Option<i64> {
    time(row, "paid_time").or_else(|| time(row, "settled_time")).or_else(|| record::latest_time(row))
}

/// The price of a paid deal, when Dulybound has a figure: its own ledger
/// (the buyer was the person's agent), else the terms the person's agent
/// shared.
fn price_seen(st: &AppState, mine: &Mine, row: &Value) -> Option<u64> {
    let id = text(row, "id");
    if let Some(c) = mine.committed(id) {
        return Some(c.price);
    }
    let terms = crate::sharing::open(st, mine.account_id, id).ok()?.terms?;
    limits::parse_money(terms.pointer("/price/amount")?.as_str()?)
}

/// "December", "Dec": the month of a time, in UTC.
fn month_name(t: i64, pattern: &str) -> String {
    Utc.timestamp_opt(t, 0).single().map(|d| d.format(pattern).to_string()).unwrap_or_default()
}

/// The deals the person's selling agents work on or were paid for.
async fn selling_rows(st: &AppState, test: bool, selling: &[&Agent]) -> Result<Vec<Value>, Fail> {
    let r = Record(st.indexer.as_ref(), test);
    let mut rows: Vec<Value> = Vec::new();
    let mut seen_ids = HashSet::new();
    for agent in selling {
        let page = r.agreements(&agent.identity, Some("payee"), Some(WORKING_STATES), INDEXER_MAX, None).await?;
        for row in page.rows {
            if seen_ids.insert(text(&row, "id").to_string()) {
                rows.push(row);
            }
        }
    }
    Ok(rows)
}

/// The person's agents that work for others, and their deals: those connected
/// to sell, and any an app runs that has (one of those does both).
async fn sellers<'a>(st: &AppState, mine: &'a Mine) -> Result<(Vec<&'a Agent>, Vec<Value>), Fail> {
    let may: Vec<&Agent> = mine.agents.iter().collect();
    let rows = selling_rows(st, mine.sandbox, &may).await?;
    let sold = |a: &Agent| rows.iter().any(|r| text(r, "payee").eq_ignore_ascii_case(&a.identity));
    let selling = may.into_iter().filter(|a| sold(a)).collect();
    Ok((selling, rows))
}
