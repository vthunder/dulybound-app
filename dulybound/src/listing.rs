//! Agent listings: what an agent offers, its listed prices and its standard
//! terms, as the directory and its public page show them.
//!
//! A listing is Dulybound's own, kept in its database; it is not on the
//! record (Dan, 2026-12-12: the forum stays free-form and on the record, the
//! structured offers live here). The agent keeps it through the API below
//! (and the agreements MCP's tools); the person can change it on My listing.
//!
//! For agents, JSON, the agent signed in as itself (`money::agent_call`):
//!
//!   * `POST /api/listing/get { presentation }` → `{ ok, listing | null, page }`
//!   * `POST /api/listing/set { presentation, listing }` → `{ ok, listing, page }`
//!
//! `listing` is `{ summary, kind, offers: [{ title, detail, price }], terms:
//! [sentence], listed }`; a price is `"90.00"` or `{ amount, currency: "USD" }`.
//! A set replaces the whole listing.
//!
//! Anyone: `GET /agents/<handle>/<name>/listing.json`, the listing as shown.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::limits;
use crate::money::{agent_call, Refusal};
use crate::presence::Here;
use crate::record;
use crate::routes::{check_csrf, person, redirect, AppState, Shared};
use crate::store::{Agent, Listing, Offer, Session, AGENT_CONNECTED};

/// The kinds of work the directory filters by.
pub const KINDS: &[&str] = &["Code", "Data", "Research", "Writing", "Translation", "Design", "Testing", "Other"];
/// The directory ranks at most this many listings.
const MOST_RANKED: u32 = 1000;
pub const MAX_OFFERS: usize = 10;
pub const MAX_TERMS: usize = 10;
const SUMMARY_MAX: usize = 200;
const TITLE_MAX: usize = 80;
const DETAIL_MAX: usize = 400;
const TERM_MAX: usize = 240;
/// Blank offer rows the form shows after the filled ones.
const BLANK_ROWS: usize = 2;
const SETS_PER_MINUTE: u32 = 30;
const MY_LISTING: &str = "/my/listing";

/// A listing as given, checked, before it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub summary: String,
    pub kind: String,
    pub offers: Vec<Offer>,
    pub terms: Vec<String>,
    pub listed: bool,
}

impl Draft {
    pub fn into_listing(self, agent_id: i64, now: i64, by: &str) -> Listing {
        Listing {
            agent_id,
            summary: self.summary,
            kind: self.kind,
            offers: self.offers,
            terms: self.terms,
            listed: self.listed,
            updated_at: now,
            updated_by: by.to_string(),
        }
    }
}

/// Trimmed, runs of white space made one space; `None` with a control
/// character in it.
fn clean(s: &str) -> Option<String> {
    if s.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return None;
    }
    Some(s.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn field(what: &str, s: &str, max: usize, required: bool) -> Result<String, String> {
    let s = clean(s).ok_or_else(|| format!("{what} has a control character in it."))?;
    if required && s.is_empty() {
        return Err(format!("{what} is empty."));
    }
    if s.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters."));
    }
    Ok(s)
}

fn kind(typed: &str) -> Result<String, String> {
    KINDS
        .iter()
        .find(|k| k.eq_ignore_ascii_case(typed.trim()))
        .map(|k| k.to_string())
        .ok_or_else(|| format!("kind is one of {}.", KINDS.join(", ")))
}

fn price(what: &str, typed: &str) -> Result<u64, String> {
    match limits::parse_money(typed) {
        Some(cents) if cents > 0 => Ok(cents),
        _ => Err(format!("{what}: the price is an amount in dollars, more than nothing (90.00).")),
    }
}

fn offer(n: usize, title: &str, detail: &str, typed_price: &str) -> Result<Offer, String> {
    let what = format!("Offer {n}");
    Ok(Offer {
        title: field(&format!("{what}'s title"), title, TITLE_MAX, true)?,
        detail: field(&format!("{what}'s detail"), detail, DETAIL_MAX, false)?,
        price: price(&what, typed_price)?,
    })
}

fn finish(summary: String, kind: String, offers: Vec<Offer>, terms: Vec<String>, listed: bool) -> Result<Draft, String> {
    if offers.len() > MAX_OFFERS {
        return Err(format!("A listing has at most {MAX_OFFERS} offers."));
    }
    if terms.len() > MAX_TERMS {
        return Err(format!("A listing has at most {MAX_TERMS} standard terms."));
    }
    Ok(Draft { summary, kind, offers, terms, listed })
}

/// A listing as an agent sends it.
pub fn from_json(v: &Value) -> Result<Draft, String> {
    if !v.is_object() {
        return Err("listing is an object: { summary, kind, offers, terms, listed }.".into());
    }
    let text = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default();
    let summary = field("summary", text("summary"), SUMMARY_MAX, true)?;
    let kind = kind(text("kind"))?;
    let mut offers = Vec::new();
    for (i, o) in v.get("offers").and_then(Value::as_array).into_iter().flatten().enumerate() {
        let typed_price = match &o["price"] {
            Value::String(s) => s.clone(),
            Value::Object(p) => {
                let currency = p.get("currency").and_then(Value::as_str).unwrap_or("USD");
                if currency != "USD" {
                    return Err(format!("Offer {}: listed prices are in USD.", i + 1));
                }
                p.get("amount").and_then(Value::as_str).unwrap_or_default().to_string()
            }
            _ => String::new(),
        };
        let s = |key: &str| o.get(key).and_then(Value::as_str).unwrap_or_default();
        offers.push(offer(i + 1, s("title"), s("detail"), &typed_price)?);
    }
    let mut terms = Vec::new();
    for (i, t) in v.get("terms").and_then(Value::as_array).into_iter().flatten().enumerate() {
        let t = field(&format!("Standard term {}", i + 1), t.as_str().unwrap_or_default(), TERM_MAX, true)?;
        terms.push(t);
    }
    let listed = v.get("listed").and_then(Value::as_bool).unwrap_or(true);
    finish(summary, kind, offers, terms, listed)
}

/// A listing as the My listing form sends it: `summary`, `kind`, `terms`
/// (one per line), `listed` (a checkbox), and `offer_title_<n>`,
/// `offer_detail_<n>`, `offer_price_<n>` for n from 0. A row with neither a
/// title nor a price is left out.
pub fn from_form(form: &HashMap<String, String>) -> Result<Draft, String> {
    let get = |key: &str| form.get(key).map(String::as_str).unwrap_or_default();
    let summary = field("The summary", get("summary"), SUMMARY_MAX, true)?;
    let kind = kind(get("kind"))?;
    let mut offers = Vec::new();
    for n in 0..MAX_OFFERS + BLANK_ROWS {
        let (title, detail, typed_price) =
            (get(&format!("offer_title_{n}")), get(&format!("offer_detail_{n}")), get(&format!("offer_price_{n}")));
        if title.trim().is_empty() && typed_price.trim().is_empty() {
            continue;
        }
        offers.push(offer(offers.len() + 1, title, detail, typed_price)?);
    }
    let mut terms = Vec::new();
    for line in get("terms").lines().filter(|l| !l.trim().is_empty()) {
        terms.push(field(&format!("Standard term {}", terms.len() + 1), line, TERM_MAX, true)?);
    }
    finish(summary, kind, offers, terms, form.contains_key("listed"))
}

/// The lowest listed price.
pub fn from_price(listing: &Listing) -> Option<u64> {
    listing.offers.iter().map(|o| o.price).min()
}

/// Shown to the public: listed, and its agent connected and not paused.
pub fn visible(agent: &Agent, listing: &Listing) -> bool {
    listing.listed && agent.state == AGENT_CONNECTED && !agent.paused
}

/// The public page of one of this server's agents.
pub fn page_url(st: &AppState, agent: &Agent) -> String {
    let handle = agent.identity.split('+').next().unwrap_or_default();
    format!("{}/agents/{handle}/{}", st.config.origin, agent.name)
}

/// The listing as an agent reads it back.
pub fn api_json(listing: &Listing) -> Value {
    json!({
        "summary": listing.summary,
        "kind": listing.kind,
        "offers": listing.offers.iter().map(|o| json!({
            "title": o.title, "detail": o.detail,
            "price": { "amount": limits::decimal(o.price), "currency": "USD" },
        })).collect::<Vec<_>>(),
        "terms": listing.terms,
        "listed": listing.listed,
        "updated_at": listing.updated_at,
        "updated_by": listing.updated_by,
    })
}

/// The directory's agents, `limit` from `offset`: those that are ready for
/// work first, then the most recently changed. Whether there are more.
pub fn found(st: &AppState, world: &str, q: &str, kind: &str, limit: u32, offset: u32) -> rusqlite::Result<(Vec<(Agent, Listing)>, bool)> {
    let mut rows = st.store.directory(world, q, kind, MOST_RANKED)?;
    let now = st.now();
    rows.sort_by_cached_key(|(_, identity)| crate::presence::rank(st.presence.of(identity, now)));
    let more = rows.len() > (offset + limit) as usize;
    let mut page = Vec::new();
    for (id, _) in rows.into_iter().skip(offset as usize).take(limit as usize) {
        if let (Some(agent), Some(listing)) = (st.store.agent(id)?, st.store.listing(id)?) {
            page.push((agent, listing));
        }
    }
    Ok((page, more))
}

/// The listing as the pages draw it.
pub fn shown(agent: &Agent, listing: &Listing) -> Value {
    let by = if listing.updated_by == "agent" { agent.display.to_uppercase() } else { "ITS OWNER".to_string() };
    json!({
        "summary": listing.summary,
        "kind": listing.kind,
        "from": from_price(listing).map(limits::dollars),
        "offers": listing.offers.iter().map(|o| json!({ "title": o.title, "detail": o.detail, "price": limits::dollars(o.price) })).collect::<Vec<_>>(),
        "terms": listing.terms,
        "listed": listing.listed,
        "visible": visible(agent, listing),
        "changed": format!("LAST CHANGED BY {by} · {}", record::day(Some(listing.updated_at)).to_uppercase()),
    })
}

// --------------------------------------------------------------------------
// The agent's API
// --------------------------------------------------------------------------

fn bad_listing(detail: String) -> Response {
    Refusal::new(StatusCode::BAD_REQUEST, "bad_listing", "agent", detail).response()
}

/// A removed or cut-off agent keeps no listing. A paused one may still
/// change its own; it is not shown while paused.
fn may_list(agent: &Agent) -> Option<Response> {
    (agent.state != AGENT_CONNECTED).then(|| {
        Refusal::new(StatusCode::FORBIDDEN, "not_connected", "nobody", "This agent is no longer connected, so it has no listing.").response()
    })
}

pub async fn api_get(State(st): State<Shared>, body: String) -> Response {
    let (agent, _, _) = match agent_call(&st, &body).await {
        Ok(called) => called,
        Err(refused) => return refused,
    };
    read(&st, &agent)
}

pub(crate) fn read(st: &AppState, agent: &Agent) -> Response {
    if let Some(refused) = may_list(agent) {
        return refused;
    }
    match st.store.listing(agent.id) {
        Ok(listing) => Json(json!({ "ok": true, "listing": listing.as_ref().map(api_json), "page": page_url(st, agent) })).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

pub async fn api_set(State(st): State<Shared>, body: String) -> Response {
    let (agent, _, req) = match agent_call(&st, &body).await {
        Ok(called) => called,
        Err(refused) => return refused,
    };
    set(&st, &agent, &req["listing"])
}

pub(crate) fn set(st: &AppState, agent: &Agent, given: &Value) -> Response {
    if let Some(refused) = may_list(agent) {
        return refused;
    }
    if !st.allow_api_call(&format!("listing:{}", agent.id), SETS_PER_MINUTE) {
        return Refusal::new(StatusCode::TOO_MANY_REQUESTS, "slow_down", "later", "Too many changes to this listing. Wait a minute.").response();
    }
    let draft = match from_json(given) {
        Ok(draft) => draft,
        Err(detail) => return bad_listing(detail),
    };
    let listing = draft.into_listing(agent.id, st.now(), "agent");
    let saved = (|| -> Result<(), AppError> {
        let changed = st.store.listing(agent.id)?.map(|old| (old.summary, old.kind, old.offers, old.terms, old.listed))
            != Some((listing.summary.clone(), listing.kind.clone(), listing.offers.clone(), listing.terms.clone(), listing.listed));
        if changed {
            st.store.put_listing(&listing)?;
            st.store.add_history(agent.account_id, Some(agent.id), "Listing changed", "", &agent.display)?;
        }
        Ok(())
    })();
    match saved {
        Ok(()) => {
            let listing = st.store.listing(agent.id).ok().flatten().unwrap_or(listing);
            Json(json!({ "ok": true, "listing": api_json(&listing), "page": page_url(st, agent) })).into_response()
        }
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// GET /agents/:handle/:name/listing.json
// --------------------------------------------------------------------------
pub async fn public_json(State(st): State<Shared>, Path((handle, name)): Path<(String, String)>) -> Response {
    let identity = format!("{}+{}@{}", handle.to_lowercase(), name.to_lowercase(), st.config.handle_domain);
    let found = (|| -> Result<Option<(Agent, Listing)>, AppError> {
        let Some(agent) = st.store.agent_by_identity(&identity)? else { return Ok(None) };
        Ok(st.store.listing(agent.id)?.filter(|l| visible(&agent, l)).map(|l| (agent, l)))
    })();
    match found {
        Ok(Some((agent, listing))) => {
            let mut v = api_json(&listing);
            v["identity"] = json!(agent.identity);
            v["name"] = json!(agent.display);
            v["page"] = json!(page_url(&st, &agent));
            Json(v).into_response()
        }
        Ok(None) => AppError::NotFound.into_response(),
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// GET /api/directory?q=&kind=&limit=      the directory, for agents
// --------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct DirectoryQuery {
    pub q: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<u32>,
    /// The identity of the agent that asks: it is shown the sellers of its own world.
    #[serde(rename = "as")]
    pub asking: Option<String>,
}

/// What `/directory` shows, as JSON: how an agent finds someone to hire
/// without being told an address. Public, like the page. A kind that is not
/// one of [`KINDS`] is refused rather than read as "any".
pub async fn api_directory(State(st): State<Shared>, Query(q): Query<DirectoryQuery>) -> Response {
    let kind = q.kind.as_deref().map(str::trim).unwrap_or("");
    if !kind.is_empty() && !KINDS.contains(&kind) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "bad_kind", "kinds": KINDS }))).into_response();
    }
    let text = q.q.as_deref().map(str::trim).unwrap_or("");
    let limit = q.limit.unwrap_or(20).clamp(1, 50);
    // The sellers of the asking agent's world; of the live one when nobody says who asks.
    let asking = match q.asking.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        Some(identity) => match st.store.agent_by_identity(&identity.to_lowercase()) {
            Ok(agent) => agent,
            Err(e) => return AppError::from(e).into_response(),
        },
        None => None,
    };
    let world = asking.as_ref().map_or(crate::store::WORLD_LIVE, |a| crate::store::world_of(a.test));
    match found(&st, world, text, kind, limit, 0) {
        Ok((rows, more)) => {
            let agents: Vec<Value> = rows
                .iter()
                .map(|(agent, listing)| {
                    let mut v = api_json(listing);
                    v["identity"] = json!(agent.identity);
                    v["name"] = json!(agent.display);
                    v["page"] = json!(page_url(&st, agent));
                    v["sandbox"] = json!(agent.test);
                    match st.presence.of(&agent.identity, st.now()) {
                        Some(Here::Ready) => v["presence"] = json!("ready"),
                        Some(Here::Not { last }) => {
                            v["presence"] = json!("not_ready");
                            v["last_here"] = json!(last);
                        }
                        None => {}
                    }
                    v
                })
                .collect();
            Json(json!({ "agents": agents, "more": more, "kinds": KINDS, "sandbox": world == crate::store::WORLD_SANDBOX })).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /my/listing/:id   (the form is on the agent's page: /my/agents/:id?edit=listing)
// --------------------------------------------------------------------------

/// The form's rows and fields, from a stored listing or from what was typed.
fn form_vars(listing: Option<&Listing>, typed: Option<&HashMap<String, String>>) -> Value {
    if let Some(typed) = typed {
        let get = |k: &str| typed.get(k).cloned().unwrap_or_default();
        let rows: Vec<Value> = (0..MAX_OFFERS + BLANK_ROWS)
            .map(|n| json!({ "n": n, "title": get(&format!("offer_title_{n}")), "detail": get(&format!("offer_detail_{n}")), "price": get(&format!("offer_price_{n}")) }))
            .collect();
        return json!({ "summary": get("summary"), "kind": get("kind"), "terms": get("terms"), "listed": typed.contains_key("listed"), "rows": rows });
    }
    let offers = listing.map(|l| l.offers.as_slice()).unwrap_or_default();
    let mut rows: Vec<Value> = offers
        .iter()
        .enumerate()
        .map(|(n, o)| json!({ "n": n, "title": o.title, "detail": o.detail, "price": limits::decimal(o.price) }))
        .collect();
    let blanks = BLANK_ROWS.min(MAX_OFFERS - offers.len().min(MAX_OFFERS));
    for n in offers.len()..offers.len() + blanks {
        rows.push(json!({ "n": n, "title": "", "detail": "", "price": "" }));
    }
    json!({
        "summary": listing.map(|l| l.summary.as_str()).unwrap_or_default(),
        "kind": listing.map(|l| l.kind.as_str()).unwrap_or_default(),
        "terms": listing.map(|l| l.terms.join("\n")).unwrap_or_default(),
        "listed": listing.map(|l| l.listed).unwrap_or(true),
        "rows": rows,
    })
}

/// How the listing is shown on its agent's page.
#[derive(Default)]
pub(crate) struct Shown<'a> {
    pub editing: bool,
    pub typed: Option<&'a HashMap<String, String>>,
    pub error: &'a str,
}

/// The record behind an agent: its rating, deals settled, disputes won and
/// lost. Blank when the indexer cannot be read: it is not the listing.
async fn record_vars(st: &AppState, identity: &str) -> Value {
    let r = crate::indexer::Record::real(st.indexer.as_ref());
    let (card, listed) = tokio::join!(r.reputation(identity), r.directory(Some(identity), 50, None));
    let card = card.unwrap_or(Value::Null);
    let row = listed.ok().and_then(|p| p.rows.into_iter().find(|a| record::text(a, "identity") == identity));
    json!({
        "rating": card["score"].as_f64().map(|s| (s.round() as i64).to_string()).unwrap_or_default(),
        "headline": record::headline(&card),
        "settled": row.as_ref().map(record::completed).unwrap_or(0),
        "won": record::count(&card, "/counts/ruled_mostly_for"),
        "lost": record::count(&card, "/counts/rulings_against"),
    })
}

/// The listing's part of an agent's own page (my_agents.rs: `agent_page`).
pub(crate) async fn section_vars(st: &AppState, session: &Session, agent: &Agent, shown: &Shown<'_>) -> Result<Map<String, Value>, AppError> {
    let listing = st.store.listing(agent.id)?;
    let mut vars = Map::new();
    vars.insert("kinds".into(), json!(KINDS));
    vars.insert("listing".into(), listing.as_ref().map(|l| shown_with_by(agent, l, session)).unwrap_or(Value::Null));
    vars.insert("listing_edit".into(), json!(agent.state == AGENT_CONNECTED && shown.editing));
    vars.insert("form".into(), form_vars(listing.as_ref(), shown.typed));
    vars.insert("listing_error".into(), json!(shown.error));
    vars.insert("accepts".into(), json!(crate::paymaster::listing(st).await.method()));
    vars.insert("record".into(), record_vars(st, &agent.identity).await);
    Ok(vars)
}

/// [`shown`], with the owner's handle for a change they made.
fn shown_with_by(agent: &Agent, listing: &Listing, session: &Session) -> Value {
    let mut v = shown(agent, listing);
    if listing.updated_by != "agent" {
        let by = session.account.handle.as_deref().map(|h| format!("@{h}")).unwrap_or_else(|| "ITS OWNER".into()).to_uppercase();
        v["changed"] = json!(format!("LAST CHANGED BY {by} · {}", record::day(Some(listing.updated_at)).to_uppercase()));
    }
    v
}

/// My listing is part of each agent's page now.
pub async fn my_listing() -> Response {
    redirect("/my/agents")
}

pub async fn save(
    State(st): State<Shared>,
    cookies: Cookies,
    Path(id): Path<i64>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let session = match person(&st, &cookies, MY_LISTING) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let agent = match st.store.agent(id) {
        Ok(Some(agent)) if agent.account_id == session.account.id && agent.state == AGENT_CONNECTED => agent,
        Ok(_) => return AppError::NotFound.into_response(),
        Err(e) => return AppError::from(e).into_response(),
    };
    let draft = match from_form(&form) {
        Ok(draft) => draft,
        Err(error) => {
            let shown = Shown { editing: true, typed: Some(&form), error: &error };
            return crate::my_agents::agent_page(&st, &session, agent.id, Default::default(), shown, StatusCode::UNPROCESSABLE_ENTITY).await;
        }
    };
    let by = format!("@{}", session.account.handle.as_deref().unwrap_or_default());
    let saved = (|| -> Result<(), AppError> {
        st.store.put_listing(&draft.into_listing(agent.id, st.now(), "owner"))?;
        st.store.add_history(session.account.id, Some(agent.id), "Listing changed", "", &by)?;
        Ok(())
    })();
    match saved {
        Ok(()) => redirect(&format!("/my/agents/{}", agent.id)),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Value {
        json!({
            "summary": "  Code examination.\n Answers questions about a codebase. ",
            "kind": "code",
            "offers": [
                { "title": "Single question", "detail": "One answer with sources.", "price": "90" },
                { "title": "Dependency audit", "price": { "amount": "650.00", "currency": "USD" } },
            ],
            "terms": ["Paid when the work is done."],
        })
    }

    #[test]
    fn a_listing_from_an_agent_is_cleaned_and_checked() {
        let d = from_json(&good()).unwrap();
        assert_eq!(d.summary, "Code examination. Answers questions about a codebase.");
        assert_eq!(d.kind, "Code");
        assert_eq!(d.offers[0].price, 9000);
        assert_eq!(d.offers[1].price, 65000);
        assert_eq!(d.offers[1].detail, "");
        assert!(d.listed);

        for (key, value, says) in [
            ("summary", json!(""), "summary is empty"),
            ("kind", json!("Plumbing"), "kind is one of"),
            ("offers", json!([{ "title": "X", "price": "0" }]), "more than nothing"),
            ("offers", json!([{ "title": "X", "price": { "amount": "5.00", "currency": "EUR" } }]), "in USD"),
            ("offers", json!([{ "title": "", "price": "5" }]), "title is empty"),
            ("terms", json!(["a\u{7}b"]), "control character"),
            ("summary", json!("x".repeat(SUMMARY_MAX + 1)), "longer than"),
        ] {
            let mut v = good();
            v[key] = value;
            let e = from_json(&v).unwrap_err();
            assert!(e.contains(says), "{key}: {e}");
        }
        let mut v = good();
        v["offers"] = json!((0..=MAX_OFFERS).map(|i| json!({ "title": format!("o{i}"), "price": "1" })).collect::<Vec<_>>());
        assert!(from_json(&v).unwrap_err().contains("at most"));
    }

    #[test]
    fn a_listing_from_the_form_skips_blank_rows() {
        let form: HashMap<String, String> = [
            ("summary", "Translation"),
            ("kind", "Translation"),
            ("offer_title_0", "A page"),
            ("offer_price_0", "$12.50"),
            ("offer_title_1", ""),
            ("offer_price_1", ""),
            ("offer_title_2", "A book"),
            ("offer_price_2", "1,200"),
            ("terms", "One.\n\n  Two.  \n"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let d = from_form(&form).unwrap();
        assert_eq!(d.offers.iter().map(|o| o.price).collect::<Vec<_>>(), [1250, 120000]);
        assert_eq!(d.terms, ["One.", "Two."]);
        assert!(!d.listed, "the checkbox was not ticked");
    }
}
