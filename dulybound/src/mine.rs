//! The person's own views: Overview, My deals, one deal (the private view),
//! Money and Earnings.
//!
//! Three sources, and nothing else:
//!
//!   * the record, through the indexer: `/v1/agreements?party=<handle>&role=grantor`
//!     is every agreement any of the person's agents proposed or signed, since
//!     each writes with the person as its grantor; `/v1/agents?grantor=` counts
//!     them by state; `/v1/agreements/:id` is one of them;
//!   * Dulybound's own tables: the agents, the ledger of what the hiring
//!     agents committed through Dulybound (`commitments`: price, the two
//!     fees, the contribution), and the requests put to the person;
//!   * the paymaster: the account's status (the ceiling) and, for one deal,
//!     `GET /api/agreements/<id>` (`{ id, state, outcome, refused? }`: whether
//!     it holds the money and how it settled, with no amounts).
//!
//! The terms of a deal, the delivered work, what each side said in a
//! dispute and a sealed ruling's reasons and amounts are between the two
//! agents. Dulybound holds none of them, and the private view says so in
//! the place the canvas draws each. Where the canvas shows a figure none of
//! the sources has (a balance, test credit, payouts, receipts, what a selling
//! agent was paid), the page leaves it out.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use chrono::{Datelike, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::indexer::Record;
use crate::limits;
use crate::paymaster::PayError;
use crate::public::{self, Fail, UNAVAILABLE};
use crate::record::{self, count, text, time, Names, Services, Sides, Stage, STAGES, V2_STATES};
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
const PAID_LISTED: usize = 10;
const MONTHS_SHOWN: usize = 6;
/// The most the indexer gives in one page.
const INDEXER_MAX: u32 = 200;
/// How many deals in progress Earnings asks the paymaster about.
const PAYMASTER_ASKED: usize = 20;

/// The states in which the paymaster holds an escrow deal's money:
/// committed and not yet settled (v1).
const HELD_STATES: &str = "committed,disputed,opened,ruled";
/// The states of a deal a selling agent is working on or has been paid
/// for: escrow's, and paid at completion's (agreement-v2).
const WORKING_STATES: &str = "committed,disputed,opened,ruled,settled,approved,delivered,changes,paid,failed,unpaid";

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

fn rec(st: &AppState) -> Record<'_> {
    Record(st.indexer.as_ref())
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
    handle: String,
    /// `handle@<handle domain>`: the account every agent's entries name as grantor.
    grantor: String,
    /// Every agent the person has had, removed ones too: their deals stay the person's.
    agents: Vec<Agent>,
    /// What the person's hiring agents committed through Dulybound, newest first.
    ledger: Vec<Commitment>,
}

impl Mine {
    fn load(st: &AppState, session: &Session) -> Result<Self, AppError> {
        let handle = session.account.handle.clone().unwrap_or_default();
        Ok(Self {
            grantor: format!("{handle}@{}", st.config.handle_domain),
            handle,
            agents: st.store.all_agents(session.account.id)?,
            ledger: st.store.commitments(session.account.id)?,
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

/// The job's title, when the person's agent gave one asking before signing
/// (or a request was made at commit): the only place Dulybound learns it.
fn job(st: &AppState, account_id: i64, agreement: &str) -> Result<String, AppError> {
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
        let (role, side_cls, pair) = match side_of(self.mine, &self.names, row) {
            Some(Side::Working) => ("Working", "t-working", format!("{}, for {}", sides.payee.name, sides.payer.name)),
            Some(Side::Both) => ("Both sides", "", format!("{} and {}", sides.payer.name, sides.payee.name)),
            _ => ("Hiring", "t-hiring", format!("{}, from {}", sides.payer.name, sides.payee.name)),
        };
        let line = record::line(&sides, row);
        let job = job(self.st, self.account_id, id)?;
        let shown = record::deal_number(n);
        Ok(json!({
            "cls": cls,
            "stamp": stamp,
            "what": if job.is_empty() { line.clone() } else { job },
            "line": line,
            "note": record::more(&self.names, &self.services, &sides, row),
            "side": side_cls,
            "role": role,
            "pair": pair,
            // The price, when one of the person's agents committed it here.
            "amount": self.mine.committed(id).map(|c| limits::dollars(c.price)).unwrap_or_default(),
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
    ["accepted", "committed", "disputed", "opened", "ruled", "approved", "delivered", "changes", "failed", "unpaid"]
        .iter()
        .map(|s| count(row, &format!("/agreements/by_status/{s}")))
        .sum()
}

/// Committed to escrow deals the paymaster still holds (v1): the ledger's
/// totals for the agreements the record shows held.
fn held(mine: &Mine, held_rows: &[Value]) -> u64 {
    let ids: HashSet<&str> = held_rows.iter().map(|r| text(r, "id")).collect();
    mine.ledger.iter().filter(|c| c.version == 1 && ids.contains(c.agreement_id.as_str())).map(|c| c.total).sum()
}

// --------------------------------------------------------------------------
// GET /overview
// An account with no agent has nothing to show yet: the canvas's
// OverviewEmpty. Otherwise the canvas's Overview, from the person's open
// requests, their deals on the record, their agents and the paymaster.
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
    let mine = Mine::load(st, session)?;
    // What waits for the person's answer.
    let requests = crate::requests::open_cards(st, session.account.id)?;
    // Deals are made only by agents Dulybound connected: no agent, no deals.
    if mine.agents.is_empty() {
        return Ok(("design/new-account.html", screen.title.into(), vars(json!({ "requests": requests }))));
    }
    let r = rec(st);
    let (recent, holding, seen, services) = tokio::join!(
        r.agreements(&mine.grantor, Some("grantor"), None, OVERVIEW_READ, None),
        r.agreements(&mine.grantor, Some("grantor"), Some(HELD_STATES), INDEXER_MAX, None),
        r.agents(&mine.grantor),
        public::adjudicator_names(st),
    );
    let (recent, holding, seen, services) = (recent?, holding?, by_identity(seen?), services?);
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
        if agent.kind == limits::SELLING {
            if let Ok(card) = r.reputation(&agent.identity).await {
                if let Some(score) = card["score"].as_f64() {
                    parts.push(format!("Rating {}", score.round() as i64));
                }
            }
            parts.push(format!("{} settled", row.map(|r| count(r, "/agreements/by_status/settled")).unwrap_or(0)));
        } else {
            let budget = crate::pay_pages::budget_vars(st, agent)?;
            if !budget.is_null() {
                parts.push(format!("Used {} of {} this month", text(&budget, "used"), text(&budget, "of")));
            }
        }
        parts.push(open);
        let selling = agent.kind == limits::SELLING;
        agents.push(json!({
            "name": agent.display,
            "href": mine.href(agent),
            "kind": if selling { "Working" } else { "Hiring" },
            "kind_cls": if selling { "t-working" } else { "t-hiring" },
            "line": parts.join(" · "),
        }));
    }

    Ok((
        "pages/overview.html",
        screen.title.into(),
        vars(json!({
            "requests": requests,
            "attention": attention,
            "deals": deals,
            "agents": agents,
            "held": limits::dollars(held(&mine, &holding.rows)),
            "any_held": held(&mine, &holding.rows) > 0,
            "ceiling": crate::pay_pages::ceiling_vars(st, session.account.id).await?,
            "pay": crate::pay_pages::card_vars(st, session).await?,
            "allowed": crate::my_agents::allowed_vars(st, session).await?,
            "csrf": session.csrf,
            "updated": false,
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
    pub status: Option<String>,
    pub agent: Option<String>,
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

/// `/my/deals` with these filters (the empty ones left off).
fn deals_href(status: &str, agent: &str) -> String {
    let mut params = Vec::new();
    if !status.is_empty() {
        params.push(format!("status={}", crate::routes::encode_query_value(status)));
    }
    if !agent.is_empty() {
        params.push(format!("agent={}", crate::routes::encode_query_value(agent)));
    }
    if params.is_empty() {
        "/my/deals".to_string()
    } else {
        format!("/my/deals?{}", params.join("&"))
    }
}

/// The agent wrote on this agreement: it proposed, or it signed. (An offer
/// made to it that it has not signed names nobody of the person's yet.)
fn written_by(row: &Value, identity: &str) -> bool {
    text(row, "proposer") == identity || (text(row, "acceptor") == identity && !text(row, "acceptor_grantor").is_empty())
}

async fn deals_vars(st: &AppState, session: &Session, q: &DealsQuery) -> Built {
    let mine = Mine::load(st, session)?;
    let status = q.status.as_deref().unwrap_or("");
    if !status.is_empty() && !STAGES.iter().any(|s| s.state() == status) && !V2_STATES.iter().any(|(s, _)| *s == status) {
        return Err(Fail::NotFound);
    }
    let agent_name = q.agent.as_deref().unwrap_or("");
    let agent = match agent_name {
        "" => None,
        name => Some(mine.agents.iter().find(|a| a.name == name).ok_or(Fail::NotFound)?),
    };
    let before = q.before.as_deref().filter(|b| !b.is_empty());
    let status_filter = (!status.is_empty()).then_some(status);
    let r = rec(st);
    let page = async {
        match agent {
            Some(a) => {
                let role = if a.kind == limits::SELLING { "payee" } else { "payer" };
                r.agreements(&a.identity, Some(role), status_filter, DEALS_PAGE, before).await
            }
            None => r.agreements(&mine.grantor, Some("grantor"), status_filter, DEALS_PAGE, before).await,
        }
    };
    // Deals are made only by agents Dulybound connected: with none, there
    // is nothing to ask the record.
    let (mut page, seen, services) = if mine.agents.is_empty() {
        (crate::indexer::Page::default(), HashMap::new(), Services::default())
    } else {
        let (page, seen, services) = tokio::join!(page, r.agents(&mine.grantor), public::adjudicator_names(st));
        (page?, by_identity(seen?), services?)
    };
    if let Some(a) = agent {
        page.rows.retain(|row| written_by(row, &a.identity));
    }

    // The counts on the buttons: what the record counts for each agent
    // (the agreements it proposed or signed for the person), by state.
    let counted: Vec<&Value> = match agent {
        Some(a) => seen.get(&a.identity).into_iter().collect(),
        None => mine.agents.iter().filter_map(|a| seen.get(&a.identity)).collect(),
    };
    let tally = |pointer: &str| counted.iter().map(|row| count(row, pointer)).sum::<i64>();
    let total = tally("/agreements/total");
    let mut statuses = vec![json!({ "label": format!("All {total}"), "href": deals_href("", agent_name), "on": status.is_empty() })];
    let escrow = STAGES.iter().map(|s| (s.state(), s.word()));
    // A v2 state that shares an escrow state's name is one button.
    let v2 = V2_STATES.iter().copied().filter(|(s, _)| !STAGES.iter().any(|x| x.state() == *s));
    for (state, word) in escrow.chain(v2) {
        let n = tally(&format!("/agreements/by_status/{state}"));
        if n > 0 || state == status {
            statuses.push(json!({ "label": format!("{word} {n}"), "href": deals_href(state, agent_name), "on": state == status }));
        }
    }
    let shown_total = match status {
        "" => total,
        s => tally(&format!("/agreements/by_status/{s}")),
    };
    let mut sides = vec![json!({ "label": "Both sides", "href": deals_href(status, ""), "on": agent.is_none() })];
    for a in mine.agents.iter().filter(|a| a.state != AGENT_REMOVED || seen.contains_key(&a.identity)) {
        let label = if a.kind == limits::SELLING { format!("Working, by {}", a.display) } else { format!("Hiring, by {}", a.display) };
        sides.push(json!({ "label": label, "href": deals_href(status, &a.name), "on": Some(a.id) == agent.map(|x| x.id) }));
    }

    let cx = Cx { st, mine: &mine, names: names(st), services, account_id: session.account.id };
    let given = public::numbers(st, &page.rows)?;
    let deals = page.rows.iter().zip(given).map(|(row, n)| cx.deal_row(row, n)).collect::<Result<Vec<Value>, AppError>>()?;
    let mut params = Vec::new();
    if !status.is_empty() {
        params.push(("status", status));
    }
    if !agent_name.is_empty() {
        params.push(("agent", agent_name));
    }
    Ok((
        "pages/my-deals.html",
        screens::by_route("/my/deals").title.into(),
        vars(json!({
            "statuses": statuses,
            "sides": sides,
            "heading": plural(shown_total.max(0) as usize, "deal", "deals"),
            "deals": deals,
            "filtered": !status.is_empty() || agent.is_some(),
            "first_page": before.is_none(),
            "older": public::older("/my/deals", &params, page.next.as_deref()),
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /my/deals/:n
// One deal, as its owner sees it: the record's entries and timeline, what
// the person's agent committed through Dulybound, the paymaster's account of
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

/// What the paymaster's `GET /api/agreements/<id>` says, in words.
fn paymaster_line(view: &Value) -> String {
    let refused = text(view, "refused");
    let line = match (text(view, "state"), text(view, "outcome")) {
        // Paid at completion (agreement-v2).
        ("approved" | "delivered" | "changes", _) => "It arranged payment for this deal. It charges the buyer when the work is accepted.",
        ("paid", _) => "It charged the buyer and paid the working side.",
        ("failed", _) => "The charge failed. It tries again, and has asked the buyer to pay.",
        ("unpaid", _) => "The charge failed and was not paid within 7 days: it is a debt.",
        ("ended", _) => "Nothing was charged: the work was not delivered.",
        ("refunded", _) => "It refunded the buyer after the ruling.",
        ("settled", _) if text(view, "outcome").is_empty() => "The debt was paid.",
        // Escrow (v1).
        ("committed", _) => "It holds the money for this deal.",
        ("disputed", _) => "It holds the money while the dispute is decided.",
        ("settled", "acknowledged") => "It has paid out: the work was accepted.",
        ("settled", "ruled") => "It has paid out as the adjudicator ruled.",
        ("settled", "abandoned") => "It closed the deal: nobody finished it.",
        ("settled", _) => "It has paid out.",
        _ => "It knows the deal.",
    };
    if refused.is_empty() {
        line.to_string()
    } else {
        format!("{line} It has not carried out the ruling on the record ({refused}).")
    }
}

fn request_state(request: &Request) -> &'static str {
    match request.state.as_str() {
        "open" => "Waiting for your answer",
        "allowed" => "Allowed",
        "declined" => "Declined",
        "expired" => "Closed unanswered",
        _ => "",
    }
}

fn request_kind(request: &Request) -> &'static str {
    match request.kind.as_str() {
        "over_ceiling" => "Over your ceiling",
        "over_budget" => "Over its budget",
        _ => "Over its limit",
    }
}

async fn deal_vars(st: &AppState, session: &Session, n: &str) -> Built {
    let (number, id) = public::agreement_of(st, n)?;
    let mine = Mine::load(st, session)?;
    let r = rec(st);
    let (row, services) = tokio::join!(r.agreement(&id), public::adjudicator_names(st));
    let (row, services) = (row?, services?);
    let names = names(st);
    // Only a party's own person: anyone else's deal is not here.
    let side = side_of(&mine, &names, &row).ok_or(Fail::NotFound)?;
    let sides = Sides::of(&names, &row);
    let (stamp, cls) = record::stamp(&row);
    let shown = record::deal_number(number);
    let private = text(&row, "mode") != "public";
    let stage = record::stage(&row);
    let commitment = mine.committed(&id).cloned();

    // The paymaster's account of the deal: asked only of the one Dulybound uses.
    let listing = st.paymaster.listing().await.ok();
    let pm_name = crate::my_agents::paymaster_name(st).await;
    let deal_paymaster = text(&row, "paymaster");
    let pm_line = match &listing {
        Some(l) if l.identity == deal_paymaster => match st.paymaster.agreement(&id).await {
            Ok(view) => paymaster_line(&view),
            Err(PayError::Refused { status: 404, .. }) => "It holds nothing for this deal.".to_string(),
            Err(e) => {
                tracing::warn!("the paymaster's view of {id} could not be read: {e:?}");
                "It could not be asked just now.".to_string()
            }
        },
        Some(_) if !deal_paymaster.is_empty() => {
            format!("This deal is paid through {deal_paymaster}, which Dulybound does not ask.")
        }
        _ => "It could not be asked just now.".to_string(),
    };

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
        if c.version == 2 {
            // Paid at completion: the price went to the working side once paid.
            let paid = matches!(text(&row, "state"), "paid" | "settled");
            let how = match (c.held, c.hold_expires_at) {
                (true, Some(t)) => format!("A card hold covers it until {}.", record::day_time(Some(t))),
                (true, None) => "A card hold covers it.".to_string(),
                _ => "Paid when the work is done.".to_string(),
            };
            return json!({
                "v2": true,
                "lines": lines,
                "total": limits::dollars(c.total),
                "price": limits::dollars(c.price),
                "fee": limits::dollars(c.paymaster_fee),
                "when": record::full(Some(c.at)),
                "by": by,
                "how": how,
                "paid": paid.then(|| json!({ "to": sides.payee.name, "amount": limits::dollars(c.price) })),
                "returned": Value::Null,
            });
        }
        // Settled by acknowledgement, the paymaster pays the price to the
        // working side and returns the adjudicator's fee (agreement-v1, "look").
        let settled_ack = stage == Stage::Settled && text(&row, "settled_outcome") == "acknowledged";
        json!({
            "v2": false,
            "how": "",
            "lines": lines,
            "total": limits::dollars(c.total),
            "price": limits::dollars(c.price),
            "fee": limits::dollars(c.paymaster_fee),
            "when": record::full(Some(c.at)),
            "by": by,
            "paid": settled_ack.then(|| json!({ "to": sides.payee.name, "amount": limits::dollars(c.price) })),
            "returned": (settled_ack && c.adjudicator_fee > 0).then(|| limits::dollars(c.adjudicator_fee)),
        })
    });

    // What either party's agent shared about this deal, as far as it
    // matches the record (sharing.rs). The rest is shown as sealed.
    let shares = st.store.shares(&id)?;
    let parties = [text(&row, "proposer"), text(&row, "acceptor")];
    let opened = crate::sharing::open(&row, &parties, |agent_id| st.store.agent(agent_id).ok().flatten().map(|a| a.identity), &shares);
    // A public proposal's terms are on the record.
    let terms = opened.terms.clone().or_else(|| row.get("terms").filter(|t| t.is_object()).cloned());
    let terms_view = terms.as_ref().map(|t| terms_vars(t, &sides));
    let sealed = json!({
        "off": !session.account.share_deals,
        "mismatch": opened.mismatch,
        "waiting": opened.waiting,
    });

    let signed = record::signed(&row);
    let terms_when = if signed {
        format!("SIGNED BY BOTH AGENTS · {}", record::day_time(time(&row, "acceptance_time")).to_uppercase())
    } else {
        format!("PROPOSED · {}", record::day_time(time(&row, "proposal_time")).to_uppercase())
    };
    // Every delivery on the record, with its content when an agent shared it.
    let deliveries: Vec<Value> = record::evidence(&row)
        .filter(|e| text(e, "kind") == "delivery")
        .map(|e| {
            let by = sides.side(text(e, "by")).map(|w| w.name.clone()).unwrap_or_else(|| text(e, "by").to_string());
            let content = opened.deliveries.get(text(e, "id")).map(|c| match c {
                Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other).unwrap_or_default(),
            });
            json!({ "when": format!("DELIVERED · {}", record::day_time(time(e, "time")).to_uppercase()), "by": by, "content": content })
        })
        .collect();
    let delivered = deliveries.last().cloned();

    // The dispute: who said what, and when. On a private deal what each
    // side said is sealed to the two of them and the adjudicator, and shows
    // here once either side's agent shares it; on a public one it is clear.
    let said: Vec<Value> = record::evidence(&row)
        .filter(|e| matches!(text(e, "kind"), "dispute" | "response"))
        .map(|e| {
            let by = text(e, "by");
            let hiring = by == sides.payer.identity;
            let who = sides.side(by).map(|w| w.name.clone()).unwrap_or_else(|| by.to_string());
            json!({
                "side": if hiring { "Hiring" } else { "Working" },
                "cls": if hiring { "t-hiring" } else { "t-working" },
                "who": format!("What {who}\u{2019}s side said"),
                "when": record::day_time(time(e, "time")).to_uppercase(),
                "note": opened.statements.get(text(e, "id")).cloned().or_else(|| e.get("note").and_then(Value::as_str).map(String::from)),
            })
        })
        .collect();
    let dispute = record::first_evidence(&row, "dispute")
        .map(|d| json!({ "when": format!("DISPUTED · {}", record::day_time(time(d, "time")).to_uppercase()), "said": said }));

    // The ruling: its outcome is public. A ruling written in the clear (the
    // record's first version) also carries its reasons and a split's amounts,
    // and the public ruling page shows them; a sealed one opens only with the
    // deal's private terms, which Dulybound does not hold.
    let ruling = row.get("ruling").filter(|r| r.is_object()).map(|ruling| {
        // A sealed ruling as the person's agent opened it and shared it.
        let ruling = opened.ruling.as_ref().unwrap_or(ruling);
        let words = record::outcome_words(record::ruling_outcome(&row)).unwrap_or("");
        let reasons = ruling.get("reasoning").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let amount = |key: &str| ruling.pointer(&format!("/split/{key}")).and_then(Value::as_str).unwrap_or("").to_string();
        let split = (record::ruling_outcome(&row) == "split" && !amount("payee").is_empty() && !amount("payer").is_empty()).then(|| {
            json!([
                { "to": format!("To {}", sides.payee.name), "cls": "t-working", "side": "Working", "amount": format!("${}", amount("payee")) },
                { "to": format!("Back to {}", sides.payer.name), "cls": "t-hiring", "side": "Hiring", "amount": format!("${}", amount("payer")) },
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

    // The requests put to the person about this deal.
    let requests: Vec<Value> = st
        .store
        .requests_for_agreement(session.account.id, &id)?
        .iter()
        .map(|q| json!({ "href": format!("/requests/{}", q.id), "what": request_kind(q), "state": request_state(q), "when": upper_day(Some(q.created_at)) }))
        .collect();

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

    let job = job(st, session.account.id, &id)?;
    let side_line = match side {
        Side::Hiring => "YOU ARE THE HIRING SIDE",
        Side::Working => "YOU ARE THE WORKING SIDE",
        Side::Both => "BOTH SIDES ARE YOURS",
    };
    let party = |who: &record::Who| {
        let mut v = who.json();
        v["mine"] = json!(mine.owns(&names, &who.identity));
        v
    };
    Ok((
        "pages/my-deal.html",
        format!("Deal {shown}, private view"),
        vars(json!({
            "n": shown,
            "cls": cls,
            "stamp": stamp,
            "private": private,
            "side_line": side_line,
            "headline": match terms.as_ref().map(|t| text(t, "title")).filter(|t| !t.is_empty()) {
                Some(title) => title.to_string(),
                None if job.is_empty() => record::line(&sides, &row),
                None => job,
            },
            "summary": match record::v2_words(&names, &services, &sides, &row) {
                Some(words) => format!("{} {words}", record::summary(&sides, &row)),
                None => record::summary(&sides, &row),
            },
            "hiring": party(&sides.payer),
            "working": party(&sides.payee),
            "paymaster": { "name": pm_name, "line": pm_line },
            "money": money,
            "terms_when": terms_when,
            "terms": terms_view,
            "sealed": sealed,
            "delivered": delivered,
            "deliveries": deliveries,
            "dispute": dispute,
            "ruling": ruling,
            "timeline": record::timeline(&names, &services, &sides, &row, number),
            "requests": requests,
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
    // The salts are what makes the hash private; nothing to read in them.
    let mut shown = terms.clone();
    if let Some(m) = shown.as_object_mut() {
        m.remove("salt");
        m.remove("money_salt");
    }
    json!({
        "title": text(terms, "title"),
        "obligations": obligations,
        "price": price.filter(|p| !p.is_empty()),
        "evidence": text(terms, "evidence"),
        "full": serde_json::to_string_pretty(&shown).unwrap_or_default(),
    })
}

// --------------------------------------------------------------------------
// GET /money?page=
// What the person's agents committed through Dulybound and what came back,
// from its ledger and the record; the ceiling from the paymaster.
// --------------------------------------------------------------------------
#[derive(Deserialize, Default)]
pub struct MoneyQuery {
    pub page: Option<usize>,
    /// Back from adding test credit: how it went.
    pub fund: Option<String>,
    /// Back from changing the ceiling.
    pub ceiling: Option<String>,
}

pub async fn money(State(st): State<Shared>, cookies: Cookies, uri: Uri, Query(q): Query<MoneyQuery>) -> Response {
    let session = match person(&st, &cookies, path_and_query(&uri)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let built = money_vars(&st, &session, q.page.unwrap_or(1).max(1), &q).await;
    respond(&st, &session, "/money", built)
}

/// The record's rows for every agreement in the ledger: the person's deals
/// the paymaster holds or has settled, in two calls, and any other one by itself.
async fn ledger_rows(st: &AppState, mine: &Mine) -> Result<HashMap<String, Value>, Fail> {
    let mut rows = HashMap::new();
    if mine.ledger.is_empty() {
        return Ok(rows);
    }
    let r = rec(st);
    let (holding, settled) = tokio::join!(
        r.agreements(&mine.grantor, Some("grantor"), Some(HELD_STATES), INDEXER_MAX, None),
        r.agreements(&mine.grantor, Some("grantor"), Some("settled"), INDEXER_MAX, None),
    );
    for row in holding?.rows.into_iter().chain(settled?.rows) {
        rows.insert(text(&row, "id").to_string(), row);
    }
    for c in &mine.ledger {
        if rows.contains_key(&c.agreement_id) {
            continue;
        }
        match r.agreement(&c.agreement_id).await {
            Ok(row) => {
                rows.insert(c.agreement_id.clone(), row);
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

async fn money_vars(st: &AppState, session: &Session, page: usize, said: &MoneyQuery) -> Built {
    // The ledger is brought up to date with the record first (paid, ended).
    if let Err(e) = crate::money::refresh_ledger(st, session.account.id).await {
        tracing::warn!("the ledger could not be brought up to date: {e:?}");
    }
    let mine = Mine::load(st, session)?;
    let rows = ledger_rows(st, &mine).await?;
    let ids: Vec<&str> = mine.ledger.iter().rev().map(|c| c.agreement_id.as_str()).collect();
    let numbers = numbers_of(st, &ids, &rows)?;
    let names = names(st);
    let services = if mine.ledger.is_empty() { Services::default() } else { public::adjudicator_names(st).await? };

    let mut moves: Vec<(i64, Value)> = Vec::new();
    let (mut held, mut committed, mut returned) = (0u64, 0u64, 0u64);
    for c in &mine.ledger {
        let shown = record::deal_number(numbers[&c.agreement_id]);
        let row = rows.get(&c.agreement_id);
        let story = row.map(|row| {
            let sides = Sides::of(&names, row);
            format!("{}. {}", record::line(&sides, row), record::more(&names, &services, &sides, row))
        });
        let contribution = if c.contribution > 0 { format!(", and a contribution of {}", limits::dollars(c.contribution)) } else { String::new() };
        let fees = if c.fee_released {
            format!(
                "Includes the paymaster\u{2019}s fee of {}{contribution}. No dispute, so no adjudicator\u{2019}s fee.",
                limits::dollars(c.paymaster_fee),
            )
        } else {
            format!(
                "Includes the paymaster\u{2019}s fee of {} and the adjudicator\u{2019}s fee of {}{contribution}.",
                limits::dollars(c.paymaster_fee),
                limits::dollars(c.adjudicator_fee),
            )
        };
        if c.version == 2 {
            // Paid at completion: approved, then paid when the work is done.
            let (what, at) = match (c.paid_at, c.ended_at) {
                (Some(at), _) => (format!("Paid for deal {shown}"), at),
                (None, Some(at)) => (format!("Deal {shown} ended, nothing charged"), at),
                (None, None) => (format!("Deal {shown} under way, paid when the work is done"), c.at),
            };
            moves.push((
                at,
                json!({
                    "when": upper_day(Some(at)),
                    "what": what,
                    "note": match &story { Some(s) => format!("{s} {fees}"), None => fees.clone() },
                    "amount": match (c.paid_at, c.ended_at) {
                        (Some(_), _) => format!("\u{2212}{}", limits::dollars(c.counted())),
                        (None, Some(_)) => limits::dollars(0),
                        (None, None) => format!("({})", limits::dollars(c.total)),
                    },
                    "href": format!("/my/deals/{shown}"),
                }),
            ));
            continue;
        }
        committed += c.total;
        if row.is_some_and(|row| !matches!(record::stage(row), Stage::Settled)) {
            held += c.total;
        }
        moves.push((
            c.at,
            json!({
                "when": upper_day(Some(c.at)),
                "what": format!("Committed to deal {shown}"),
                "note": match &story { Some(s) => format!("{s} {fees}"), None => fees.clone() },
                "amount": format!("\u{2212}{}", limits::dollars(c.total)),
                "href": format!("/my/deals/{shown}"),
            }),
        ));
        // Settled by acknowledgement: the adjudicator's fee comes back
        // (agreement-v1, "look"). How a ruling divided the money is sealed.
        if let Some(row) = row.filter(|row| record::stage(row) == Stage::Settled && text(row, "settled_outcome") == "acknowledged") {
            if c.adjudicator_fee > 0 {
                let at = time(row, "settled_time").unwrap_or(c.at);
                returned += c.adjudicator_fee;
                moves.push((
                    at,
                    json!({
                        "when": upper_day(Some(at)),
                        "what": format!("Returned from deal {shown}"),
                        "note": "Delivered and accepted, so the adjudicator\u{2019}s fee came back.",
                        "amount": format!("+{}", limits::dollars(c.adjudicator_fee)),
                        "href": format!("/my/deals/{shown}"),
                    }),
                ));
            }
        }
    }
    moves.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let more = moves.len() > page * MOVES_PAGE;
    let shown_moves: Vec<Value> = moves.into_iter().skip((page - 1) * MOVES_PAGE).take(MOVES_PAGE).map(|(_, m)| m).collect();
    if page > 1 && shown_moves.is_empty() {
        return Err(Fail::NotFound);
    }

    // What the paymaster says of the account (pay:read): the balance and
    // what needs the person. Its words are shown escaped, and nothing it
    // sends is followed as a link.
    let standing = crate::manager::Standing::load(st, session.account.id)?;
    let status = match crate::money::pay_account(st, session.account.id, &standing).await {
        crate::money::PayAccount::Known(status) => Some(status),
        _ => None,
    };
    let needs: Vec<Value> = status
        .iter()
        .flat_map(|s| s.needs.iter())
        .map(|n| {
            let deal = n.agreement.as_deref().filter(|a| mine.committed(a).is_some()).and_then(|a| numbers.get(a)).map(|n| format!("/my/deals/{}", record::deal_number(*n)));
            json!({ "kind": n.kind, "words": crate::pay_pages::need_words(n), "deal": deal })
        })
        .collect();
    let listing = st.paymaster.listing().await.ok();
    let may_fund = listing.as_ref().is_some_and(|l| l.may_fund()) && standing.money().is_some_and(|g| g.carries(crate::manager::PAY_FUND));
    let fund_said = match said.fund.as_deref() {
        Some("done") => "Test credit added.",
        Some("wait") => "One at a time: try again in a minute.",
        Some("most") => "That would go past the most test credit the paymaster gives.",
        Some("bad") => "Type an amount, like 50.00.",
        Some("not_allowed") => "Allow Dulybound again to add test credit.",
        Some("down") => "The paymaster is not answering. Try again in a moment.",
        Some("refused") => "The paymaster did not add test credit.",
        _ => "",
    };
    let ceiling_said = match said.ceiling.as_deref() {
        Some("done") => "Ceiling changed.",
        Some("bad") => "Type an amount, like 100.00.",
        _ => "",
    };
    let earned = earned_total(st, &mine).await.ok();

    Ok((
        "pages/money.html",
        screens::by_route("/money").title.into(),
        vars(json!({
            "moves": shown_moves,
            "first_page": page == 1,
            "earlier": more.then(|| format!("/money?page={}", page + 1)),
            "held": limits::dollars(held),
            "any_held": held > 0 || committed > 0,
            "committed": limits::dollars(committed),
            "returned": limits::dollars(returned),
            "since": mine.ledger.last().map(|c| record::day_year(Some(c.at))).unwrap_or_default(),
            "balance": status.as_ref().and_then(|s| s.balance).map(limits::dollars),
            "can_pay": status.as_ref().map(|s| s.can_pay),
            "needs": needs,
            "earned": earned.map(limits::dollars),
            "may_fund": may_fund,
            "fund_said": fund_said,
            "ceiling_said": ceiling_said,
            "ceiling": crate::pay_pages::ceiling_vars(st, session.account.id).await?,
            "pay": crate::pay_pages::card_vars(st, session).await?,
            "allowed": crate::my_agents::allowed_vars(st, session).await?,
            "csrf": session.csrf,
            "updated": false,
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /earnings
// The selling side: the deals the person's selling agents were hired for,
// from the record (which the paymaster writes when it pays), and what the
// paymaster holds for those still running. How much each was paid is in the
// terms, sealed between the two agents: Dulybound has no figure for it.
// --------------------------------------------------------------------------
pub async fn earnings(State(st): State<Shared>, cookies: Cookies, uri: Uri) -> Response {
    let session = match person(&st, &cookies, path_and_query(&uri)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let built = earnings_vars(&st, &session).await;
    respond(&st, &session, "/earnings", built)
}

/// The working side was paid: accepted and paid, or paid in full or in
/// part as ruled; for a deal paid at completion, `paid` or `settled` (a
/// late payment), unless the ruling refunded the buyer.
fn paid(row: &Value) -> bool {
    if record::is_v2(row) {
        return matches!(text(row, "state"), "paid" | "settled");
    }
    record::stage(row) == Stage::Settled
        && match text(row, "settled_outcome") {
            "acknowledged" => true,
            "ruled" => matches!(record::ruling_outcome(row), "payee" | "split"),
            _ => false,
        }
}

/// When the working side was paid: the record's time of payment, else of
/// settlement, else its latest entry.
fn paid_time(row: &Value) -> Option<i64> {
    time(row, "paid_time").or_else(|| time(row, "settled_time")).or_else(|| record::latest_time(row))
}

/// The price of a paid deal, when Dulybound has a figure: its own ledger
/// (the buyer was the person's agent), else terms one of the two agents
/// shared that match the record.
fn price_seen(st: &AppState, mine: &Mine, row: &Value) -> Option<u64> {
    let id = text(row, "id");
    if let Some(c) = mine.committed(id) {
        return Some(c.price);
    }
    let shares = st.store.shares(id).ok()?;
    let parties = [text(row, "proposer"), text(row, "acceptor")];
    let opened = crate::sharing::open(row, &parties, |agent_id| st.store.agent(agent_id).ok().flatten().map(|a| a.identity), &shares);
    let terms = opened.terms.or_else(|| row.get("terms").filter(|t| t.is_object()).cloned())?;
    limits::parse_money(terms.pointer("/price/amount")?.as_str()?)
}

/// The first second of the month `back` months before the one holding `now`,
/// and its short name.
fn month_back(now: i64, back: u32) -> (i64, String) {
    let at = Utc.timestamp_opt(now, 0).single().unwrap_or_else(Utc::now);
    let mut months = at.year() * 12 + at.month0() as i32 - back as i32;
    if months < 0 {
        months = 0;
    }
    let (year, month) = (months / 12, months % 12 + 1);
    let start = Utc.with_ymd_and_hms(year, month as u32, 1, 0, 0, 0).single().map(|d| d.timestamp()).unwrap_or(now);
    (start, month_name(start, "%b").to_uppercase())
}

/// "December", "Dec": the month of a time, in UTC.
fn month_name(t: i64, pattern: &str) -> String {
    Utc.timestamp_opt(t, 0).single().map(|d| d.format(pattern).to_string()).unwrap_or_default()
}

/// The deals the person's selling agents work on or were paid for.
async fn selling_rows(st: &AppState, selling: &[&Agent]) -> Result<Vec<Value>, Fail> {
    let r = rec(st);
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

/// Earned by the person's selling agents: the prices Dulybound has a figure
/// for, of their paid deals.
async fn earned_total(st: &AppState, mine: &Mine) -> Result<u64, Fail> {
    let selling: Vec<&Agent> = mine.agents.iter().filter(|a| a.kind == limits::SELLING).collect();
    if selling.is_empty() {
        return Ok(0);
    }
    let rows = selling_rows(st, &selling).await?;
    Ok(rows.iter().filter(|r| paid(r)).filter_map(|r| price_seen(st, mine, r)).sum())
}

async fn earnings_vars(st: &AppState, session: &Session) -> Built {
    let mine = Mine::load(st, session)?;
    let selling: Vec<&Agent> = mine.agents.iter().filter(|a| a.kind == limits::SELLING).collect();
    let rows = selling_rows(st, &selling).await?;
    let services = if selling.is_empty() { Services::default() } else { public::adjudicator_names(st).await? };
    let names = names(st);
    let now = st.now();

    let mut paid_rows: Vec<&Value> = rows.iter().filter(|r| paid(r)).collect();
    paid_rows.sort_by_key(|r| std::cmp::Reverse(paid_time(r).unwrap_or(0)));
    let running: Vec<&Value> = rows.iter().filter(|r| record::stage(r) != Stage::Settled).collect();
    let prices: Vec<u64> = paid_rows.iter().filter_map(|r| price_seen(st, &mine, r)).collect();
    let earned: u64 = prices.iter().sum();

    // The paymaster's own account of the deals still running: how many it holds.
    let listing = st.paymaster.listing().await.ok();
    let mut holding = None;
    if let Some(listing) = &listing {
        let mut n = 0;
        let mut answered = false;
        for row in running.iter().filter(|r| text(r, "paymaster") == listing.identity).take(PAYMASTER_ASKED) {
            if let Ok(view) = st.paymaster.agreement(text(row, "id")).await {
                answered = true;
                if matches!(text(&view, "state"), "committed" | "disputed") {
                    n += 1;
                }
            }
        }
        if answered {
            holding = Some(n);
        }
    }

    // Deals paid in each of the last months, this one last.
    let (this_month, _) = month_back(now, 0);
    let mut months = Vec::new();
    for back in (0..MONTHS_SHOWN as u32).rev() {
        let (start, name) = month_back(now, back);
        let (end, _) = if back == 0 { (i64::MAX, String::new()) } else { month_back(now, back - 1) };
        let n = paid_rows.iter().filter(|r| paid_time(r).is_some_and(|t| t >= start && t < end)).count();
        months.push((name, n, back == 0));
    }
    let most = months.iter().map(|m| m.1).max().unwrap_or(0).max(1);
    let months: Vec<Value> = months
        .into_iter()
        .map(|(name, n, current)| {
            json!({
                "name": name,
                "w": format!("{}%", n * 100 / most),
                "value": plural(n, "deal", "deals"),
                "fill": if current { "#cf4127" } else { "#b3a88f" },
            })
        })
        .collect();

    let this_month_paid = paid_rows.iter().filter(|r| paid_time(r).is_some_and(|t| t >= this_month)).count();
    let first_paid = paid_rows.iter().filter_map(|r| paid_time(r)).min();

    let listed_rows: Vec<Value> = paid_rows.iter().take(PAID_LISTED).map(|r| (*r).clone()).collect();
    let given = public::numbers(st, &listed_rows)?;
    let paid_list = listed_rows
        .iter()
        .zip(given)
        .map(|(row, n)| {
            let sides = Sides::of(&names, row);
            let (stamp, cls) = record::stamp(row);
            let job = job(st, session.account.id, text(row, "id"))?;
            let shown = record::deal_number(n);
            Ok(json!({
                "cls": cls,
                "stamp": stamp,
                "line": if job.is_empty() { format!("{} for {}", sides.payee.name, sides.payer.name) } else { format!("{job}, for {}", sides.payer.name) },
                "note": record::more(&names, &services, &sides, row),
                // A figure only when the hiring side was the person's own agent.
                "amount": price_seen(st, &mine, row).map(limits::dollars).unwrap_or_default(),
                "id": shown,
                "when": upper_day(paid_time(row)),
                "n": shown,
            }))
        })
        .collect::<Result<Vec<Value>, AppError>>()?;

    let who = match selling.as_slice() {
        [] => String::new(),
        [one] => one.display.clone(),
        many => {
            let (last, rest) = many.split_last().unwrap();
            format!("{} and {}", rest.iter().map(|a| a.display.as_str()).collect::<Vec<_>>().join(", "), last.display)
        }
    };
    let all_href = match selling.as_slice() {
        [one] => deals_href("", &one.name),
        _ => "/my/deals".to_string(),
    };
    let pay = crate::pay_pages::card_vars(st, session).await?;
    Ok((
        "pages/earnings.html",
        screens::by_route("/earnings").title.into(),
        vars(json!({
            "who": who,
            "many": selling.len() > 1,
            "any": !selling.is_empty(),
            "this_month": { "n": this_month_paid, "name": month_name(this_month, "%B") },
            "to_date": {
                "n": paid_rows.len(),
                "since": first_paid.map(|t| month_name(t, if t >= month_back(now, 11).0 { "%B" } else { "%B %Y" })).unwrap_or_default(),
            },
            "running": { "n": running.len(), "holding": holding },
            "earned": limits::dollars(earned),
            "earned_n": prices.len(),
            "months": months,
            "any_paid": !paid_rows.is_empty(),
            "paid": paid_list,
            "paid_total": paid_rows.len(),
            "all_href": all_href,
            "pay": pay,
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_count_back_across_a_year() {
        let t = |y, m, d| Utc.with_ymd_and_hms(y, m, d, 9, 0, 0).unwrap().timestamp();
        let first = |y, m| Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0).unwrap().timestamp();
        assert_eq!(month_back(t(2026, 12, 10), 0), (first(2026, 12), "DEC".to_string()));
        assert_eq!(month_back(t(2026, 12, 10), 5), (first(2026, 7), "JUL".to_string()));
        assert_eq!(month_back(t(2027, 2, 3), 3), (first(2026, 11), "NOV".to_string()));
    }

    #[test]
    fn deal_filters_make_links() {
        assert_eq!(deals_href("", ""), "/my/deals");
        assert_eq!(deals_href("settled", ""), "/my/deals?status=settled");
        assert_eq!(deals_href("", "scribe"), "/my/deals?agent=scribe");
        assert_eq!(deals_href("ruled", "scribe"), "/my/deals?status=ruled&agent=scribe");
    }
}
