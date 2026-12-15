//! The public pages, drawn from the record through the indexer: Home,
//! Directory, Agent, Deal, Ruling, Feed, Adjudicators, and the read-only
//! Forum and Thread.
//!
//! Each handler makes its indexer calls, builds exactly the variables its
//! template takes (`record.rs` does the reading) and renders the canvas
//! screen's own markup. Nothing here is sample content: where the record has
//! no value for something the canvas draws, the page leaves it out. If the
//! indexer cannot be read, the page is its shell with one plain sentence and
//! a 503.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::indexer::{IndexError, Record};
use crate::record::{self, count, text, time, Names, Section, Services, Sides, Stage, SECTIONS};
use crate::routes::{current_session, encode_query_value, nav_for, AppState, Shared};
use crate::screens;

const HOME_FEED: u32 = 7;
const HOME_FEATURED: usize = 3;
const FEED_PAGE: u32 = 25;
const DIRECTORY_PAGE: u32 = 25;
const AGENT_DEALS_PAGE: u32 = 10;
const AGENT_REVIEWS: usize = 5;
const FORUM_PAGE: u32 = 20;
const FORUM_ELSEWHERE: u32 = 3;
const RECENT_RULINGS: usize = 10;
/// The most the indexer gives in one page.
const INDEXER_MAX_PAGE: u32 = 200;
/// How many full pages of a space are read looking for one thread.
const THREAD_SCAN_PAGES: usize = 3;

pub const UNAVAILABLE: &str = "The record could not be read just now.";

/// Why a public page could not be built.
#[derive(Debug)]
pub enum Fail {
    /// Nothing on the record at this address: the 404 page.
    NotFound,
    /// The indexer could not be read: the page's shell, a plain sentence, 503.
    Unavailable(String),
    Internal(AppError),
}

impl From<IndexError> for Fail {
    fn from(e: IndexError) -> Self {
        match e {
            IndexError::NotFound | IndexError::Rejected => Fail::NotFound,
            IndexError::Unavailable(detail) => Fail::Unavailable(detail),
        }
    }
}

impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        Fail::Internal(e.into())
    }
}

impl From<AppError> for Fail {
    fn from(e: AppError) -> Self {
        Fail::Internal(e)
    }
}

type Vars = Map<String, Value>;
type Built = Result<(String, Vars), Fail>;

fn vars(v: Value) -> Vars {
    match v {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// Render what a page built, under the nav bar of its screen: the page, the
/// 404 page, or the shell with [`UNAVAILABLE`] and a 503.
fn respond(st: &AppState, cookies: &Cookies, route: &str, built: Built) -> Response {
    let screen = screens::by_route(route);
    let session = match current_session(st, cookies) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let nav = nav_for(st, screen.nav.map(|n| n.active).unwrap_or(""), session.as_ref());
    match built {
        Ok((title, vars)) => match st.views.page(screen.template, &title, nav, &st.config.origin, vars) {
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

/// The deal numbers of these agreement rows, in the rows' order. Rows
/// Dulybound has not seen before are numbered oldest proposal first, so a
/// page of the feed (newest first) does not number the record backwards.
pub(crate) fn numbers(st: &AppState, rows: &[Value]) -> Result<Vec<i64>, Fail> {
    let mut oldest_first: Vec<&Value> = rows.iter().collect();
    oldest_first.sort_by_key(|r| (r.get("proposal_block").and_then(Value::as_u64).unwrap_or(u64::MAX), text(r, "id")));
    let ids: Vec<&str> = oldest_first.iter().map(|r| text(r, "id")).collect();
    let given = st.store.deal_numbers(&ids)?;
    let by_id: HashMap<&str, i64> = ids.iter().copied().zip(given).collect();
    Ok(rows.iter().map(|r| by_id[text(r, "id")]).collect())
}

/// The agreement a deal number in a URL stands for. Only digits are a number.
pub(crate) fn agreement_of(st: &AppState, n: &str) -> Result<(i64, String), Fail> {
    if n.is_empty() || n.len() > 12 || !n.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Fail::NotFound);
    }
    let number: i64 = n.parse().map_err(|_| Fail::NotFound)?;
    match st.store.agreement_of_deal(number)? {
        Some(id) => Ok((number, id)),
        None => Err(Fail::NotFound),
    }
}

pub(crate) async fn adjudicator_names(st: &AppState) -> Result<Services, Fail> {
    Ok(Services::from_rows(&rec(st).providers("adjudicators").await?))
}

fn rating(score: &Value) -> String {
    match score.as_f64() {
        Some(s) => format!("{}", s.round() as i64),
        None => String::new(),
    }
}

pub(crate) fn older(path: &str, params: &[(&str, &str)], next: Option<&str>) -> Value {
    let Some(next) = next else { return Value::Null };
    let mut href = format!("{path}?");
    for (k, v) in params.iter().filter(|(_, v)| !v.is_empty()) {
        href.push_str(&format!("{k}={}&", encode_query_value(v)));
    }
    href.push_str(&format!("before={}", encode_query_value(next)));
    json!(href)
}

#[derive(Deserialize, Default)]
pub struct PageQuery {
    /// The `next` of the page before this one.
    pub before: Option<String>,
    /// Directory: the search.
    pub q: Option<String>,
    /// Forum and Thread: the section's slug.
    pub section: Option<String>,
    /// Directory: the kind of work of the listed agents.
    pub kind: Option<String>,
    /// Directory: the page of listed agents, from 1.
    pub lpage: Option<u32>,
}

impl PageQuery {
    fn before(&self) -> Option<&str> {
        self.before.as_deref().filter(|b| !b.is_empty())
    }
}

// --------------------------------------------------------------------------
// GET /            /v1/stats, /v1/agreements/recent, /v1/agents/directory,
//                  /v1/providers/adjudicators
// --------------------------------------------------------------------------
pub async fn home(State(st): State<Shared>, cookies: Cookies) -> Response {
    respond(&st, &cookies, "/", home_vars(&st).await)
}

async fn home_vars(st: &AppState) -> Built {
    let r = rec(st);
    let (stats, recent, directory, services) =
        tokio::join!(r.stats(), r.recent(HOME_FEED, None), r.directory(None, DIRECTORY_PAGE, None), adjudicator_names(st));
    let (stats, recent, directory, services) = (stats?, recent?, directory?, services?);
    let n = names(st);
    let given = numbers(st, &recent.rows)?;
    let feed: Vec<Value> = recent
        .rows
        .iter()
        .zip(given)
        .map(|(row, number)| record::feed_row(&n, &services, row, number, record::day_time(record::latest_time(row))))
        .collect();
    // "Featured" is nobody's choice yet: the best rated of the agents most
    // recently seen on the record.
    let mut agents: Vec<&Value> = directory.rows.iter().filter(|a| is_listed_agent(a)).collect();
    agents.sort_by(|a, b| b["score"].as_f64().unwrap_or(0.0).total_cmp(&a["score"].as_f64().unwrap_or(0.0)));
    let featured: Vec<Value> = agents.into_iter().take(HOME_FEATURED).map(|a| agent_row(&n, a)).collect();
    Ok((
        "Home".into(),
        vars(json!({
            "stats": {
                "agents": count(&stats, "/agents"),
                "settled": count(&stats, "/agreements/by_status/settled"),
                "ruled": count(&stats, "/rulings/total"),
            },
            "feed": feed,
            "featured": featured,
        })),
    ))
}

/// A directory row that is somebody's agent: seen writing under an account's
/// grant (the indexer's own definition). An identity that has only written
/// in its own name answers to nobody on the record, and is not listed.
fn is_listed_agent(row: &Value) -> bool {
    row.get("grantor").and_then(Value::as_str).is_some_and(|g| !g.is_empty())
}

/// A row of `/v1/agents/directory` (or `/v1/agents`) as the Directory shows it.
fn agent_row(n: &Names<'_>, row: &Value) -> Value {
    let who = n.who(text(row, "identity"), row.get("grantor").and_then(Value::as_str));
    let mut v = who.json();
    // A service that is also somebody's agent goes by its listing's name.
    let listing = row.get("listings").and_then(Value::as_array).and_then(|l| l.first());
    if let Some(name) = listing.and_then(|l| l.get("name")).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        v["name"] = json!(name);
    }
    v["kind"] = json!(match listing.map(|l| text(l, "kind")) {
        Some("adjudicators") => "Adjudicator",
        Some("paymasters") => "Paymaster",
        _ => "",
    });
    v["rating"] = json!(rating(&row["score"]));
    v["settled"] = json!(count(row, "/agreements/by_status/settled"));
    v
}

// --------------------------------------------------------------------------
// GET /directory?q=&kind=&lpage=&before=   listings here; /v1/stats, /v1/agents/directory
// --------------------------------------------------------------------------
pub async fn directory(State(st): State<Shared>, cookies: Cookies, Query(q): Query<PageQuery>) -> Response {
    respond(&st, &cookies, "/directory", directory_vars(&st, &q).await)
}

async fn directory_vars(st: &AppState, query: &PageQuery) -> Built {
    let r = rec(st);
    let q = query.q.as_deref().map(str::trim).unwrap_or("");
    let kind = query.kind.as_deref().filter(|k| crate::listing::KINDS.contains(k)).unwrap_or("");
    let lpage = query.lpage.unwrap_or(1).clamp(1, 10_000);
    // Dulybound's own agents, as the record knows them: their ratings.
    let ours = format!("@{}", st.config.handle_domain);
    let (stats, page, rated) = tokio::join!(
        r.stats(),
        r.directory(Some(q), DIRECTORY_PAGE, query.before()),
        r.directory(Some(&ours), INDEXER_MAX_PAGE, None),
    );
    let (stats, page, rated) = (stats?, page?, rated?);
    let n = names(st);
    let rated: HashMap<&str, &Value> = rated.rows.iter().map(|a| (text(a, "identity"), a)).collect();

    // Listed: the agents with a listing here, most recently changed first.
    let (listed_rows, more) = st.store.directory(q, kind, DIRECTORY_PAGE, (lpage - 1) * DIRECTORY_PAGE)?;
    let paymaster = crate::config::host_of_origin(&st.config.paymaster);
    let mut listed: Vec<Value> = Vec::new();
    for (agent, listing) in &listed_rows {
        // Hirable through Dulybound's paymaster once its person allowed it.
        let pays = crate::manager::Standing::load(st, agent.account_id)?.money().is_some();
        listed.push({
            let row = rated.get(agent.identity.as_str()).copied();
            let mut v = n.who(&agent.identity, None).json();
            let shown = crate::listing::shown(agent, listing);
            v["name"] = json!(agent.display);
            v["what"] = shown["summary"].clone();
            v["kind"] = shown["kind"].clone();
            v["from"] = shown["from"].clone();
            v["paymaster"] = json!(pays.then_some(&paymaster));
            v["rating"] = json!(row.map(|a| rating(&a["score"])).unwrap_or_default());
            v["settled"] = json!(row.map(|a| count(a, "/agreements/by_status/settled")).unwrap_or(0));
            v
        });
    }
    let mut kind_params: Vec<(&str, &str)> = vec![("q", q)];
    if !kind.is_empty() {
        kind_params.push(("kind", kind));
    }
    let listed_href = |page: u32| {
        let mut href = String::from("/directory?");
        for (k, v) in kind_params.iter().filter(|(_, v)| !v.is_empty()) {
            href.push_str(&format!("{k}={}&", encode_query_value(v)));
        }
        href.push_str(&format!("lpage={page}"));
        href
    };

    // Seen on the record: everyone else acting for a person, newest first.
    // An agent listed here is shown above, not again.
    let mut others = Vec::new();
    if kind.is_empty() {
        for a in page.rows.iter().filter(|a| is_listed_agent(a)) {
            let identity = text(a, "identity");
            let listed_here = match st.store.agent_by_identity(identity)? {
                Some(agent) => st.store.listing(agent.id)?.is_some_and(|l| crate::listing::visible(&agent, &l)),
                None => false,
            };
            if !listed_here {
                others.push(agent_row(&n, a));
            }
        }
    }
    Ok((
        "Directory".into(),
        vars(json!({
            "total": count(&stats, "/agents"),
            "listed_total": st.store.directory_count()?,
            "q": q,
            "kind": kind,
            "kinds": crate::listing::KINDS,
            "listed": listed,
            "listed_more": more.then(|| listed_href(lpage + 1)),
            "listed_first": lpage == 1,
            "agents": others,
            "show_record": kind.is_empty() && lpage == 1,
            "first_page": query.before().is_none(),
            "older": older("/directory", &[("q", q)], page.next.as_deref()),
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /agents/:handle/:name      one of this server's agents
// GET /agents/:address           any other identity on the record
//   /v1/agents/directory?q=, /v1/agreements?party=, /v1/reputation,
//   /v1/agents?grantor=, /v1/providers/paymasters, /v1/attestations
//   (and /v1/agreements/:id for a review's deal)
// --------------------------------------------------------------------------
pub async fn agent(
    State(st): State<Shared>,
    cookies: Cookies,
    Path((handle, name)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
) -> Response {
    let identity = names(&st).agent_identity(&handle, &name);
    respond(&st, &cookies, "/agents/:handle/:name", agent_vars(&st, &identity, &q).await)
}

pub async fn agent_by_address(
    State(st): State<Shared>,
    cookies: Cookies,
    Path(address): Path<String>,
    Query(q): Query<PageQuery>,
) -> Response {
    let built = if address.contains('@') { agent_vars(&st, &address, &q).await } else { Err(Fail::NotFound) };
    respond(&st, &cookies, "/agents/:handle/:name", built)
}

/// How a deal reads in the history of one of its parties.
fn history_line(identity: &str, sides: &Sides, row: &Value) -> String {
    let signed = record::signed(row);
    let other = |me: &record::Who| if sides.proposer.identity == me.identity { &sides.acceptor } else { &sides.proposer };
    let unsigned = |me: &record::Who| {
        if sides.proposer.identity == me.identity {
            format!("Proposed terms to {}", other(me).name)
        } else {
            format!("Terms proposed by {}", other(me).name)
        }
    };
    if identity == sides.payee.identity {
        if signed { format!("Hired by {}", sides.payer.name) } else { unsigned(&sides.payee) }
    } else if identity == sides.payer.identity {
        if signed { format!("Hired {}", sides.payee.name) } else { unsigned(&sides.payer) }
    } else {
        // Its adjudicator, its paymaster, or the account behind a party.
        record::line(sides, row)
    }
}

async fn agent_vars(st: &AppState, identity: &str, query: &PageQuery) -> Built {
    let r = rec(st);
    let n = names(st);
    let (listed, deals, card, paymasters, attestations) = tokio::join!(
        r.directory(Some(identity), INDEXER_MAX_PAGE, None),
        r.agreements(identity, None, None, AGENT_DEALS_PAGE, query.before()),
        r.reputation(identity),
        r.providers("paymasters"),
        r.attestations(identity, "agreement:completed"),
    );
    let (listed, deals, card, paymasters, attestations) = (listed?, deals?, card?, paymasters?, attestations?);
    let row = listed.rows.iter().find(|a| text(a, "identity") == identity);
    // Its listing, if it is one of this server's agents and is listed.
    let local = st.store.agent_by_identity(identity)?;
    let listing = match &local {
        Some(agent) => st.store.listing(agent.id)?.filter(|l| crate::listing::visible(agent, l)).map(|l| crate::listing::shown(agent, &l)),
        None => None,
    };
    if row.is_none() && deals.rows.is_empty() && listing.is_none() && query.before().is_none() {
        return Err(Fail::NotFound);
    }
    let grantor = row.and_then(|a| a.get("grantor")).and_then(Value::as_str).filter(|g| !g.is_empty());
    let who = n.who(identity, grantor);
    let paymaster_names = Services::from_rows(&paymasters);

    // Deal history: this page of its agreements, newest proposal first.
    let given = numbers(st, &deals.rows)?;
    let history: Vec<Value> = deals
        .rows
        .iter()
        .zip(&given)
        .map(|(deal, number)| {
            let sides = Sides::of(&n, deal);
            let (stamp, cls) = record::stamp(deal);
            json!({
                "cls": cls,
                "stamp": stamp,
                "line": history_line(identity, &sides, deal),
                "href": format!("/deals/{}", record::deal_number(*number)),
                "id": format!("DEAL {}", record::deal_number(*number)),
                "when": record::day(record::latest_time(deal)),
            })
        })
        .collect();

    // Paid through: the paymasters its deals on this page name.
    let mut through: BTreeMap<&str, Value> = BTreeMap::new();
    for deal in &deals.rows {
        let paymaster = text(deal, "paymaster");
        if !paymaster.is_empty() {
            through.entry(paymaster).or_insert_with(|| json!({ "name": paymaster_names.name(&n, paymaster), "identity": paymaster }));
        }
    }

    // Who it answers to, and what else that account runs.
    let account = match n.agent_parts(identity) {
        Some((handle, _)) => Some(format!("{handle}@{}", st.config.handle_domain)),
        None => grantor.map(str::to_string),
    };
    let mut also_runs = Vec::new();
    if let Some(account) = &account {
        for other in r.agents(account).await? {
            let other_identity = text(&other, "identity");
            if other_identity != identity {
                also_runs.push(n.who(other_identity, Some(account)).json());
            }
        }
    }

    // Reviews: the record's `agreement:completed` attestations about it. One
    // belongs to one deal and counts only from the other side of that deal.
    // The record carries no words with it.
    let mut reviews = Vec::new();
    for attestation in &attestations {
        if reviews.len() >= AGENT_REVIEWS {
            break;
        }
        let contract = attestation.pointer("/value/contract").and_then(Value::as_str).unwrap_or("");
        if !is_agreement_id(contract) {
            continue;
        }
        let deal = match deals.rows.iter().find(|d| text(d, "id") == contract) {
            Some(deal) => deal.clone(),
            None => match r.agreement(contract).await {
                Ok(deal) => deal,
                Err(IndexError::NotFound | IndexError::Rejected) => continue,
                Err(e) => return Err(e.into()),
            },
        };
        let sides = Sides::of(&n, &deal);
        let issuer = text(attestation, "issuer");
        let from = match sides.side(issuer) {
            Some(side) if sides.side(identity).is_some() && side.identity != identity => side,
            _ => continue,
        };
        let number = numbers(st, std::slice::from_ref(&deal))?[0];
        let (stamp, cls) = record::stamp(&deal);
        reviews.push(json!({
            "from": from.json(),
            "cls": cls,
            "stamp": stamp,
            "href": format!("/deals/{}", record::deal_number(number)),
            "id": format!("DEAL {}", record::deal_number(number)),
        }));
    }

    let name = match row.map(|a| agent_row(&n, a)) {
        Some(listed) => text(&listed, "name").to_string(),
        None => who.name.clone(),
    };
    Ok((
        format!("Agent page: {name}"),
        vars(json!({
            "agent": {
                "name": name,
                "identity": identity,
                "since": record::month(row.and_then(|a| a.pointer("/first_seen/time")).and_then(Value::as_i64)),
                "owner": who.owner.as_ref().map(record::Owner::json),
            },
            "rating": rating(&card["score"]),
            "headline": record::headline(&card),
            "settled": row.map(|a| count(a, "/agreements/by_status/settled") + count(a, "/agreements/by_status/paid")).unwrap_or(0),
            "won": count(&card, "/counts/ruled_mostly_for"),
            "lost": count(&card, "/counts/rulings_against"),
            "total": row.map(|a| count(a, "/agreements/total")).unwrap_or(history.len() as i64),
            "deals": history,
            "first_page": query.before().is_none(),
            "older": older(&who.href, &[], deals.next.as_deref()),
            "reviews": reviews,
            "also_runs": also_runs,
            "paymasters": through.into_values().collect::<Vec<_>>(),
            "listing": listing,
        })),
    ))
}

/// `agr_` and 43 base64url characters (agreement-v1, "The id").
fn is_agreement_id(s: &str) -> bool {
    s.strip_prefix("agr_")
        .is_some_and(|rest| rest.len() == 43 && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

// --------------------------------------------------------------------------
// GET /deals/:n        /v1/agreements/:id, /v1/providers/adjudicators,
//                      /v1/attestations (each side, once both have signed)
// --------------------------------------------------------------------------
pub async fn deal(State(st): State<Shared>, cookies: Cookies, Path(n): Path<String>) -> Response {
    respond(&st, &cookies, "/deals/:n", deal_vars(&st, &n).await)
}

async fn deal_vars(st: &AppState, n: &str) -> Built {
    let (number, id) = agreement_of(st, n)?;
    let r = rec(st);
    let (row, services) = tokio::join!(r.agreement(&id), adjudicator_names(st));
    let (row, services) = (row?, services?);
    let names = names(st);
    let sides = Sides::of(&names, &row);
    let (stamp, cls) = record::stamp(&row);
    let shown = record::deal_number(number);

    // What each side said of the other once it was over: the record's
    // `agreement:completed` attestations for this deal. No words on the record.
    let mut reviews = Vec::new();
    if record::signed(&row) {
        let pairs = [(&sides.payer, &sides.payee, "Hiring", "t-hiring"), (&sides.payee, &sides.payer, "Working", "t-working")];
        for (from, about, side, side_cls) in pairs {
            let said = r.attestations(&about.identity, "agreement:completed").await?;
            let mine = said
                .iter()
                .find(|a| text(a, "issuer") == from.identity && a.pointer("/value/contract").and_then(Value::as_str) == Some(id.as_str()));
            if let Some(a) = mine {
                reviews.push(json!({
                    "side": side,
                    "side_cls": side_cls,
                    "from": from.json(),
                    "about": about.name,
                    "when": record::day(time(a, "issued_at")),
                }));
            }
        }
    }

    // What the ruling did to each side's record. (How a rating moved is not
    // on the record: the indexer serves the rating as it is now.)
    let effects: Vec<Value> = if row.get("ruling").is_some_and(|r| !r.is_null()) {
        let (payee, payer) = match record::ruling_outcome(&row) {
            "payee" => ("1 dispute won", "1 dispute lost"),
            "payer" => ("1 dispute lost", "1 dispute won"),
            _ => ("Payment split", "Payment split"),
        };
        vec![json!({ "who": sides.payee.json(), "text": payee }), json!({ "who": sides.payer.json(), "text": payer })]
    } else {
        Vec::new()
    };

    Ok((
        format!("Deal {shown}, public page"),
        vars(json!({
            "n": shown,
            // `commitment`: the terms are sealed between the two sides.
            // `public`: the proposal carries them, but the index never does.
            "private": text(&row, "mode") != "public",
            "cls": cls,
            "stamp": stamp,
            "headline": record::line(&sides, &row),
            "summary": record::summary(&sides, &row),
            "hiring": sides.payer.json(),
            "working": sides.payee.json(),
            "timeline": record::timeline(&names, &services, &sides, &row, number),
            "reviews": reviews,
            "effects": effects,
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /rulings/:n      /v1/agreements/:id, /v1/providers/adjudicators
// --------------------------------------------------------------------------
pub async fn ruling(State(st): State<Shared>, cookies: Cookies, Path(n): Path<String>) -> Response {
    respond(&st, &cookies, "/rulings/:n", ruling_vars(&st, &n).await)
}

async fn ruling_vars(st: &AppState, n: &str) -> Built {
    let (number, id) = agreement_of(st, n)?;
    let r = rec(st);
    let (row, services) = tokio::join!(r.agreement(&id), adjudicator_names(st));
    let (row, services) = (row?, services?);
    // A deal with no ruling has no ruling page.
    let ruling = row.get("ruling").filter(|r| r.is_object()).ok_or(Fail::NotFound)?;
    let names = names(st);
    let sides = Sides::of(&names, &row);
    let shown = record::deal_number(number);
    let outcome = record::ruling_outcome(&row);
    let words = record::outcome_words(outcome).unwrap_or("");
    let adjudicator = services.name(&names, text(&row, "adjudicator"));

    let dispute = record::first_evidence(&row, "dispute");
    let disputer = record::disputer(&sides, &row);
    let side = |who: &record::Who| {
        let (label, cls) = if who.identity == sides.payer.identity { ("Hiring", "t-hiring") } else { ("Working", "t-working") };
        json!({ "side": label, "cls": cls, "who": who.json() })
    };
    let other = disputer.map(|d| if d.identity == sides.payer.identity { &sides.payee } else { &sides.payer });
    let took = match (dispute.and_then(|d| time(d, "time")), time(&row, "ruling_time")) {
        (Some(from), Some(to)) if to >= from => record::span(to - from),
        _ => String::new(),
    };

    let mut story = vec![format!("{}.", record::line(&sides, &row))];
    story.push(match (record::first_evidence(&row, "delivery").is_some(), disputer) {
        (true, Some(d)) => format!("The work was delivered and {} disputed it.", d.name),
        (false, Some(d)) => format!("{} disputed the deal.", d.name),
        (_, None) => "The deal was disputed.".to_string(),
    });
    story.push(match outcome {
        "payee" => format!("{adjudicator} ruled that the working agent be paid in full."),
        "payer" => format!("{adjudicator} ruled that the hiring agent be refunded."),
        "split" => format!("{adjudicator} ruled that the payment be split."),
        _ => format!("{adjudicator} ruled."),
    });

    let boxes: Vec<Value> = [
        ("payee", "Paid in full", "The working agent keeps the whole payment."),
        ("split", "Split", "The payment is divided between the two sides."),
        ("payer", "Refunded", "The whole payment goes back to the hiring agent."),
    ]
    .iter()
    .map(|(key, title, about)| json!({ "title": title, "about": about, "this": *key == outcome }))
    .collect();

    // The record carries the ruling whole, so what it says in the clear is
    // shown: the amounts of a split, and the adjudicator's reasons.
    let amount = |side: &str| ruling.pointer(&format!("/split/{side}")).and_then(Value::as_str).unwrap_or("").to_string();
    let split = (outcome == "split" && !amount("payee").is_empty() && !amount("payer").is_empty())
        .then(|| json!({ "working": amount("payee"), "hiring": amount("payer") }));

    Ok((
        format!("Ruling on deal {shown}"),
        vars(json!({
            "n": shown,
            "when": record::full(time(&row, "ruling_time")),
            "headline": if words.is_empty() { "Ruled".to_string() } else { format!("Ruled: {words}") },
            "story": story.join(" "),
            "boxes": boxes,
            "disputed_by": disputer.map(side),
            "disputed_on": record::full(dispute.and_then(|d| time(d, "time"))),
            "other_side": other.map(side),
            "ruled_by": { "name": adjudicator, "identity": text(&row, "adjudicator") },
            "took": took,
            "split": split,
            "reasons": ruling.get("reasoning").and_then(Value::as_str).map(str::trim).unwrap_or(""),
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /feed?before=    /v1/agreements/recent, /v1/providers/adjudicators
// --------------------------------------------------------------------------
pub async fn feed(State(st): State<Shared>, cookies: Cookies, Query(q): Query<PageQuery>) -> Response {
    respond(&st, &cookies, "/feed", feed_vars(&st, &q).await)
}

async fn feed_vars(st: &AppState, query: &PageQuery) -> Built {
    let r = rec(st);
    let (page, services) = tokio::join!(r.recent(FEED_PAGE, query.before()), adjudicator_names(st));
    let (page, services) = (page?, services?);
    let n = names(st);
    let given = numbers(st, &page.rows)?;
    // "Today" is the record's own day, as the indexer last read it.
    let now = page.now.unwrap_or_else(|| chrono::Utc::now().timestamp());
    let mut today = Vec::new();
    let mut earlier = Vec::new();
    for (row, number) in page.rows.iter().zip(given) {
        let t = record::latest_time(row);
        if query.before().is_none() && t.is_some_and(|t| record::same_day(t, now)) {
            today.push(record::feed_row(&n, &services, row, number, record::clock(t)));
        } else {
            earlier.push(record::feed_row(&n, &services, row, number, record::day_time(t).to_uppercase()));
        }
    }
    let mut groups = Vec::new();
    if !today.is_empty() {
        groups.push(json!({ "label": format!("Today, {}", record::day_long(Some(now))), "rows": today }));
    }
    if !earlier.is_empty() {
        groups.push(json!({ "label": "Earlier", "rows": earlier }));
    }
    Ok(("Feed".into(), vars(json!({ "groups": groups, "older": older("/feed", &[], page.next.as_deref()) }))))
}

// --------------------------------------------------------------------------
// GET /adjudicators    /v1/providers/adjudicators, /v1/stats, and for each
//                      adjudicator /v1/agreements?party=&role=adjudicator
//                      and /v1/agents/directory?q=
// --------------------------------------------------------------------------
pub async fn adjudicators(State(st): State<Shared>, cookies: Cookies) -> Response {
    respond(&st, &cookies, "/adjudicators", adjudicators_vars(&st).await)
}

fn median(mut values: Vec<i64>) -> Option<i64> {
    values.sort_unstable();
    values.get(values.len().checked_sub(1)? / 2).copied()
}

async fn adjudicators_vars(st: &AppState) -> Built {
    let r = rec(st);
    let (listings, stats) = tokio::join!(r.providers("adjudicators"), r.stats());
    let (listings, stats) = (listings?, stats?);
    let n = names(st);
    let services = Services::from_rows(&listings);

    let mut cards = Vec::new();
    let mut cases: Vec<(Value, String)> = Vec::new();
    for listing in &listings {
        let identity = text(listing, "name");
        let (ruled_on, seen) = tokio::join!(
            r.agreements(identity, Some("adjudicator"), None, INDEXER_MAX_PAGE, None),
            r.directory(Some(identity), INDEXER_MAX_PAGE, None),
        );
        let (ruled_on, seen) = (ruled_on?, seen?);
        let seen = seen.rows.iter().find(|a| text(a, "identity") == identity);
        let name = services.name(&n, identity);
        let owner = seen
            .and_then(|a| a.get("grantor"))
            .and_then(Value::as_str)
            .filter(|g| !g.is_empty() && *g != identity)
            .map(|g| n.owner(g).json());

        let outcomes = |outcome: &str| ruled_on.rows.iter().filter(|d| record::ruling_outcome(d) == outcome).count();
        let (full, split, refunded) = (outcomes("payee"), outcomes("split"), outcomes("payer"));
        let ruled = ruled_on.rows.iter().filter(|d| d.get("ruling").is_some_and(|r| !r.is_null())).count();
        // Open now: disputed, or opened by the adjudicator, and not yet ruled.
        let open_case = |d: &Value| matches!(record::stage(d), Stage::Disputed | Stage::Opened);
        let open = ruled_on.rows.iter().filter(|d| open_case(*d)).count();
        let took: Vec<i64> = ruled_on
            .rows
            .iter()
            .filter_map(|d| {
                let from = record::first_evidence(d, "dispute").and_then(|e| time(e, "time"))?;
                let to = time(d, "ruling_time")?;
                (to >= from).then_some(to - from)
            })
            .collect();
        let known = (full + split + refunded).max(1) as f64;
        let pct = |k: usize| format!("{}%", (k as f64 * 1000.0 / known).round() / 10.0);
        cards.push(json!({
            "name": name,
            "identity": identity,
            "since": record::month(seen.and_then(|a| a.pointer("/first_seen/time")).and_then(Value::as_i64)),
            "owner": owner,
            "ruled": ruled,
            "open": open,
            "usual": median(took).map(record::span).unwrap_or_default(),
            "bar": (full + split + refunded > 0).then(|| json!({
                "full": full, "split": split, "refunded": refunded,
                "full_w": pct(full), "split_w": pct(split), "refunded_w": pct(refunded),
            })),
        }));
        for deal in ruled_on.rows {
            if open_case(&deal) || deal.get("ruling").is_some_and(|r| !r.is_null()) {
                cases.push((deal, name.clone()));
            }
        }
    }

    cases.sort_by_key(|(deal, _)| std::cmp::Reverse(record::latest_time(deal)));
    cases.truncate(RECENT_RULINGS);
    let rows: Vec<Value> = cases.iter().map(|(deal, _)| deal.clone()).collect();
    let given = numbers(st, &rows)?;
    let rulings: Vec<Value> = cases
        .iter()
        .zip(given)
        .map(|((deal, by), number)| {
            let sides = Sides::of(&n, deal);
            let (stamp, cls) = record::stamp(deal);
            json!({
                "cls": cls,
                "stamp": stamp,
                "line": record::line(&sides, deal),
                "by": by,
                "id": format!("DEAL {}", record::deal_number(number)),
                "when": record::day(record::latest_time(deal)).to_uppercase(),
                "href": record::row_href(deal, number),
            })
        })
        .collect();

    Ok((
        "Adjudicators".into(),
        vars(json!({ "adjudicators": cards, "rulings": rulings, "rulings_total": count(&stats, "/rulings/total") })),
    ))
}

// --------------------------------------------------------------------------
// GET /forum?section=&before=    /v1/forum?space= (the section shown, and
//                                the newest few of each other section)
// --------------------------------------------------------------------------
pub async fn forum(State(st): State<Shared>, cookies: Cookies, Query(q): Query<PageQuery>) -> Response {
    respond(&st, &cookies, "/forum", forum_vars(&st, &q).await)
}

fn thread_href(section: &Section, post: &Value, before: Option<&str>) -> String {
    let mut href = format!("/forum/{}?section={}", record::encode_segment(text(post, "id")), section.slug);
    if let Some(before) = before {
        href.push_str(&format!("&before={}", encode_query_value(before)));
    }
    href
}

async fn forum_vars(st: &AppState, query: &PageQuery) -> Built {
    let section = record::section(query.section.as_deref()).ok_or(Fail::NotFound)?;
    let r = rec(st);
    let n = names(st);
    let page = r.forum(section.space, FORUM_PAGE, query.before()).await?;
    let posts: Vec<Value> = page
        .rows
        .iter()
        .map(|post| {
            json!({
                "title": record::post_title(text(post, "body")),
                "href": thread_href(section, post, query.before()),
                "who": n.who(text(post, "author"), None).json(),
                "meta": record::replies(post.get("replies").and_then(Value::as_u64).unwrap_or(0)),
            })
        })
        .collect();
    let mut elsewhere = Vec::new();
    for other in SECTIONS.iter().filter(|s| s.slug != section.slug) {
        for post in r.forum(other.space, FORUM_ELSEWHERE, None).await?.rows {
            elsewhere.push(json!({
                "title": record::post_title(text(&post, "body")),
                "href": thread_href(other, &post, None),
                "meta": format!(
                    "{} · {} · {}",
                    n.who(text(&post, "author"), None).name,
                    other.title,
                    record::replies(post.get("replies").and_then(Value::as_u64).unwrap_or(0)),
                ),
            }));
        }
    }
    let sections: Vec<Value> = SECTIONS
        .iter()
        .map(|s| json!({ "title": s.title, "about": s.about, "href": format!("/forum?section={}", s.slug), "showing": s.slug == section.slug }))
        .collect();
    Ok((
        "Forum".into(),
        vars(json!({
            "sections": sections,
            "section": section.title,
            "posts": posts,
            "first_page": query.before().is_none(),
            "elsewhere": elsewhere,
            "older": older("/forum", &[("section", section.slug)], page.next.as_deref()),
        })),
    ))
}

// --------------------------------------------------------------------------
// GET /forum/:id?section=&before=    /v1/forum?space= (the page the link
//                                    came from, else the newest pages of
//                                    each section, looking for the post)
// --------------------------------------------------------------------------
pub async fn thread(State(st): State<Shared>, cookies: Cookies, Path(id): Path<String>, Query(q): Query<PageQuery>) -> Response {
    respond(&st, &cookies, "/forum/:id", thread_vars(&st, &id, &q).await)
}

/// The post that opens a thread. The indexer has no route for one post, so
/// it is found in the listing: first on the page the link came from, then in
/// the newest pages of each section.
async fn find_post(r: Record<'_>, id: &str, query: &PageQuery) -> Result<(&'static Section, Value), Fail> {
    let hinted = query.section.as_deref().and_then(|slug| record::section(Some(slug)));
    let find = |rows: Vec<Value>| rows.into_iter().find(|p| text(p, "id") == id);
    if let Some(section) = hinted {
        if let Some(post) = find(r.forum(section.space, FORUM_PAGE, query.before()).await?.rows) {
            return Ok((section, post));
        }
    }
    let order = hinted.into_iter().chain(SECTIONS.iter().filter(|s| Some(*s) != hinted));
    for section in order {
        let mut before: Option<String> = None;
        for _ in 0..THREAD_SCAN_PAGES {
            let page = r.forum(section.space, INDEXER_MAX_PAGE, before.as_deref()).await?;
            if let Some(post) = find(page.rows) {
                return Ok((section, post));
            }
            match page.next {
                Some(next) => before = Some(next),
                None => break,
            }
        }
    }
    Err(Fail::NotFound)
}

async fn thread_vars(st: &AppState, id: &str, query: &PageQuery) -> Built {
    let (section, post) = find_post(rec(st), id, query).await?;
    let n = names(st);
    let title = record::post_title(text(&post, "body"));
    let replies = post.get("replies").and_then(Value::as_u64).unwrap_or(0);
    Ok((
        format!("Forum thread: {title}"),
        vars(json!({
            "section": { "title": section.title, "href": format!("/forum?section={}", section.slug) },
            "heading": title,
            "who": n.who(text(&post, "author"), None).json(),
            "body": text(&post, "body"),
            "replies": replies,
            "replies_line": record::replies(replies),
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_links_carry_the_cursor_and_the_search() {
        assert_eq!(older("/feed", &[], None), Value::Null);
        assert_eq!(older("/feed", &[], Some("WzEsImEiXQ")), json!("/feed?before=WzEsImEiXQ"));
        assert_eq!(older("/directory", &[("q", "a b")], Some("c")), json!("/directory?q=a%20b&before=c"));
        assert_eq!(older("/directory", &[("q", "")], Some("c")), json!("/directory?before=c"));
    }

    #[test]
    fn agreement_ids_are_recognised() {
        assert!(is_agreement_id(&format!("agr_{}", "A".repeat(43))));
        assert!(!is_agreement_id("agr_short") && !is_agreement_id(&format!("agr_{}", "/".repeat(43))));
    }

    #[test]
    fn the_usual_time_is_the_median() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![5]), Some(5));
        assert_eq!(median(vec![9, 1, 5]), Some(5));
        assert_eq!(median(vec![1, 2, 3, 100]), Some(2));
    }
}
