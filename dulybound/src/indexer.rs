//! Reading the record through the index (`dulybound-index`, which serves what
//! the record's public entries say: deals, reputation, the directory).
//!
//! The index is an acceleration, never an authority: anyone can read the same
//! entries from the record and check them. Dulybound's public pages are a view
//! of it and decide nothing from it.
//!
//! [`Indexer`] is one GET that answers JSON, so tests boot the router with an
//! in-process fake and no network. [`HttpIndexer`] is the real one: timeouts,
//! a cache of a few seconds, and the one place that knows the index's own
//! routes and rows. The pages ask for agreements, agents, reputation and
//! providers; [`HttpIndexer`] turns each into the index's call, and its answer
//! into the row the pages read ([`agreement_row`] and the functions beside it).
//! [`Record`] is the typed surface the pages use: one method per question.
//!
//! Test deals and real deals are never counted together. A deal is a test
//! deal when its paymaster's card says it moves no real money; the index
//! tells which (`test` on a deal) and counts one kind or the other
//! (`test=true|false`). A [`Record`] is made for one kind: the public pages
//! read real deals, a person's own pages what their sandbox switch says.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

/// How long an answer is reused.
pub const CACHE_TTL: Duration = Duration::from_secs(5);
const CACHE_MAX_ENTRIES: usize = 512;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexError {
    /// 404: the indexer has no such thing.
    NotFound,
    /// 400: the indexer refused a parameter (a `before` that is not one of
    /// its cursors, say). The page was asked for something that is not there.
    Rejected,
    /// The indexer could not be reached, answered an error, or answered
    /// something that is not the shape it documents. The detail is for the log.
    Unavailable(String),
}

pub type IndexFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, IndexError>> + Send + 'a>>;

pub trait Indexer: Send + Sync {
    /// `GET <path>?<query>` → the JSON body. `path` starts with `/v1/`.
    fn get<'a>(&'a self, path: &'a str, query: &'a [(&'a str, String)]) -> IndexFuture<'a>;
}

/// The indexer over HTTP.
pub struct HttpIndexer {
    base: String,
    client: reqwest::Client,
    cache: Mutex<HashMap<String, (Instant, Value)>>,
}

impl HttpIndexer {
    /// `base`: the index's origin, e.g. `https://index.dulybound.org`.
    pub fn new(base: &str) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .user_agent("dulybound")
            .build()?;
        Ok(Self { base: base.trim_end_matches('/').to_string(), client, cache: Mutex::new(HashMap::new()) })
    }

    fn cached(&self, key: &str) -> Option<Value> {
        let cache = self.cache.lock().unwrap();
        cache.get(key).filter(|(at, _)| at.elapsed() < CACHE_TTL).map(|(_, v)| v.clone())
    }

    fn remember(&self, key: String, value: &Value) {
        let mut cache = self.cache.lock().unwrap();
        if cache.len() >= CACHE_MAX_ENTRIES {
            cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
            if cache.len() >= CACHE_MAX_ENTRIES {
                cache.clear();
            }
        }
        cache.insert(key, (Instant::now(), value.clone()));
    }
}

impl HttpIndexer {
    /// One of the index's own routes, as it answers it.
    async fn fetch(&self, path: &str, query: &[(&str, String)]) -> Result<Value, IndexError> {
        let unavailable = |e: &dyn std::fmt::Display| IndexError::Unavailable(format!("{path}: {e}"));
        let mut url = reqwest::Url::parse(&format!("{}{path}", self.base)).map_err(|e| unavailable(&e))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let key = url.to_string();
        if let Some(hit) = self.cached(&key) {
            return Ok(hit);
        }
        let res = self.client.get(url).send().await.map_err(|e| unavailable(&e))?;
        match res.status().as_u16() {
            200 => {}
            404 => return Err(IndexError::NotFound),
            400 => return Err(IndexError::Rejected),
            other => return Err(unavailable(&format!("status {other}"))),
        }
        let body: Value = res.json().await.map_err(|e| unavailable(&e))?;
        self.remember(key, &body);
        Ok(body)
    }

    async fn services(&self) -> Result<Vec<Value>, IndexError> {
        rows_of("/v1/services", &self.fetch("/v1/services", &[]).await?["services"])
    }

    async fn deals(&self, query: &[(&str, String)]) -> Result<Value, IndexError> {
        let body = self.fetch("/v1/deals", query).await?;
        let rows: Vec<Value> = rows_of("/v1/deals", &body["deals"])?.iter().map(agreement_row).collect();
        Ok(page_body(rows, &body))
    }

    async fn identities(&self, query: &[(&str, String)]) -> Result<Value, IndexError> {
        let body = self.fetch("/v1/identities", query).await?;
        let rows = rows_of("/v1/identities", &body["identities"])?;
        let services = self.services().await?;
        Ok(page_body(rows.iter().map(|r| identity_row(r, &services)).collect(), &body))
    }

    /// The pages' question, put to the index and answered in the pages' rows.
    async fn answer(&self, path: &str, query: &[(&str, String)]) -> Result<Value, IndexError> {
        let param = |name: &str| query.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
        // `limit`, `before` and `test` are the index's own words too.
        let mut q: Vec<(&str, String)> = ["limit", "before", "test"].into_iter().filter_map(|k| param(k).map(|v| (k, v))).collect();
        let test: Vec<(&str, String)> = param("test").map(|v| ("test", v)).into_iter().collect();
        match path {
            "/v1/stats" => Ok(stats_body(&self.fetch(path, &test).await?)),
            "/v1/agreements/recent" => self.deals(&q).await,
            "/v1/agreements" => {
                q.push(("who", param("party").ok_or(IndexError::Rejected)?));
                // `who` already matches the person a party acts for.
                if let Some(role) = param("role").filter(|r| r != "grantor") {
                    q.push(("role", role));
                }
                if let Some(status) = param("status") {
                    q.push(("state", status));
                }
                self.deals(&q).await
            }
            "/v1/agents" => {
                let person = param("grantor").ok_or(IndexError::Rejected)?;
                let mut which = vec![("person", person.clone()), ("limit", "200".into())];
                which.extend(test);
                let mut body = self.identities(&which).await?;
                if let Some(rows) = body["results"].as_array_mut() {
                    rows.retain(|r| r["identity"] != json!(person));
                }
                Ok(body)
            }
            "/v1/agents/directory" => {
                if let Some(search) = param("q") {
                    q.push(("q", search));
                }
                self.identities(&q).await
            }
            "/v1/reputation" => {
                let who = param("subject").ok_or(IndexError::Rejected)?;
                Ok(card_body(&self.fetch(&format!("/v1/reputation/{}", crate::record::encode_segment(&who)), &test).await?))
            }
            "/v1/providers/paymasters" => Ok(providers_body(&self.services().await?, "paymaster")),
            "/v1/providers/adjudicators" => Ok(providers_body(&self.services().await?, "adjudicator")),
            other => match other.strip_prefix("/v1/agreements/") {
                Some(id) if crate::money::is_agreement_id(id) => {
                    Ok(json!({ "results": agreement_row(&self.fetch(&format!("/v1/deals/{id}"), &[]).await?) }))
                }
                _ => Err(IndexError::NotFound),
            },
        }
    }
}

impl Indexer for HttpIndexer {
    fn get<'a>(&'a self, path: &'a str, query: &'a [(&'a str, String)]) -> IndexFuture<'a> {
        Box::pin(self.answer(path, query))
    }
}

// --------------------------------------------------------------------------
// The index's rows as the pages read them
// --------------------------------------------------------------------------

/// The index writes times in milliseconds; the pages read seconds.
fn secs(v: &Value) -> Value {
    v.as_i64().map_or(Value::Null, |ms| json!(ms / 1000))
}

fn page_body(rows: Vec<Value>, body: &Value) -> Value {
    json!({
        "results": rows,
        "next": body["next"].as_u64().map(|n| n.to_string()),
        "state_root": { "time": secs(&body["time_ms"]) },
    })
}

/// A deal. The record shows a deal in public from its approval on, and then
/// only what is public of it: the dispute, the ruling, the payment, a debt,
/// the end. Deliveries and what is said between the two sides are not there.
pub fn agreement_row(d: &Value) -> Value {
    let text = |path: &str| d.pointer(path).and_then(Value::as_str);
    let (payer, payee) = (text("/payer/identity"), text("/payee/identity"));
    let proposer = text("/proposer");
    let acceptor = if proposer == payer { payee } else { payer };
    // The person an agent acts for; nothing for one that acts as itself.
    let person = |who: Option<&str>| {
        let side = if who == payer { "/payer/person" } else { "/payee/person" };
        text(side).filter(|p| Some(*p) != who)
    };
    let steps: Vec<Value> = d["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| json!({ "kind": s["kind"], "by": s["by"], "block": s["place"], "time": secs(&s["time_ms"]) }))
        .collect();
    let place = |kind: &str| steps.iter().find(|s| s["kind"] == kind).map(|s| s["block"].clone()).unwrap_or(Value::Null);
    let ruled = d["ruling"].is_object();
    let state = text("/state").unwrap_or_default();
    let evidence = match &d["dispute"] {
        Value::Null => json!([]),
        raised => json!([{ "id": "dispute", "kind": "dispute", "by": raised["by"], "time": secs(&raised["raised_ms"]), "block": place("opened") }]),
    };
    json!({
        "id": d["id"], "version": 2, "mode": "commitment", "state": state,
        // Paid with test money: never shown or counted with real deals.
        "test": d["test"],
        "proposer": proposer, "acceptor": acceptor, "payer": payer, "payee": payee,
        "proposer_grantor": person(proposer), "acceptor_grantor": person(acceptor),
        "paymaster": d["paymaster"], "adjudicator": d["adjudicator"],
        // The proposal, the acceptance and the approval are one public entry.
        "proposal_time": secs(&d["proposed_ms"]), "proposal_block": place("approved"),
        "acceptance_time": secs(&d["accepted_ms"]), "acceptance_block": place("approved"),
        "approved_time": secs(&d["approved_ms"]), "approved_block": place("approved"),
        "opened_time": secs(&d["dispute"]["opened_ms"]), "opened_block": place("opened"),
        "ruling": if ruled { json!({ "outcome": d["ruling"]["outcome"] }) } else { Value::Null },
        "ruling_time": secs(&d["ruling"]["time_ms"]), "ruling_block": place("ruling"),
        "accepted": d["accepted"],
        "paid_time": secs(&d["paid_ms"]), "paid_block": place("paid"),
        "settled_time": secs(&d["debt"]["settled_ms"]),
        "settled_outcome": (ruled && matches!(state, "paid" | "refunded" | "unpaid" | "settled")).then_some("ruled"),
        "evidence": evidence, "steps": steps,
        "last_block": d["last_place"], "last_time": secs(&d["last_ms"]),
    })
}

/// An identity seen on the record, with the services it lists.
fn identity_row(r: &Value, services: &[Value]) -> Value {
    let listings: Vec<Value> = services
        .iter()
        .filter(|s| s["identity"] == r["identity"])
        .map(|s| json!({ "kind": if s["service"] == "paymaster" { "paymasters" } else { "adjudicators" }, "name": s["card"]["name"] }))
        .collect();
    json!({
        "identity": r["identity"],
        "grantor": r["person"].as_str().filter(|p| r["identity"].as_str() != Some(*p)),
        "first_seen": { "time": secs(&r["first_ms"]) }, "last_seen": { "time": secs(&r["last_ms"]) },
        "agreements": { "total": r["deals"], "by_status": r.get("states").cloned().unwrap_or_else(|| Value::Object(Map::new())) },
        "has_listing": !listings.is_empty(), "listings": listings,
        "score": r["score"],
    })
}

fn stats_body(s: &Value) -> Value {
    json!({
        "results": {
            "agreements": { "total": s["deals"], "by_status": s["by_state"] },
            "agents": s["identities"], "grantors": s["people"], "identities": s["identities"],
            "rulings": { "total": s["rulings"], "by_outcome": s["by_outcome"] },
        },
        "state_root": { "time": secs(&s["time_ms"]) },
    })
}

/// The scorecard. It is a person's, whichever of their agents is asked about.
fn card_body(card: &Value) -> Value {
    let mut counts = card["counts"].clone();
    if counts.is_object() {
        counts["settled_ok"] = counts["completed"].clone();
        counts["ruled_mostly_for"] = counts["rulings_for"].clone();
    }
    json!({
        "subject": card["subject"], "grantor": card["subject"], "score": card["score"], "counts": counts,
        "headline": { "completed": card["counts"]["completed"], "paid_on_time_pct": card["paid_on_time_pct"], "usual_band": card["usual_band"] },
    })
}

fn providers_body(services: &[Value], service: &str) -> Value {
    let rows: Vec<Value> =
        services.iter().filter(|s| s["service"] == service).map(|s| json!({ "name": s["identity"], "listing": s["card"] })).collect();
    json!({ "results": rows })
}

/// One page of a paged route.
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub rows: Vec<Value>,
    /// The cursor of the page after this one: pass it back as `before`.
    pub next: Option<String>,
    /// The record's own time when the indexer last read it (`state_root.time`).
    pub now: Option<i64>,
}

/// The indexer's routes, as the pages use them, for test deals (`true`) or
/// for real ones.
#[derive(Clone, Copy)]
pub struct Record<'a>(pub &'a dyn Indexer, pub bool);

fn malformed(path: &str) -> IndexError {
    IndexError::Unavailable(format!("{path}: not the documented shape"))
}

fn rows_of(path: &str, v: &Value) -> Result<Vec<Value>, IndexError> {
    v.as_array().cloned().ok_or_else(|| malformed(path))
}

fn paging(limit: u32, before: Option<&str>) -> Vec<(&'static str, String)> {
    let mut q = vec![("limit", limit.to_string())];
    if let Some(b) = before.filter(|b| !b.is_empty()) {
        q.push(("before", b.to_string()));
    }
    q
}

impl<'a> Record<'a> {
    /// The record's real deals: what every public page shows.
    pub fn real(index: &'a dyn Indexer) -> Self {
        Self(index, false)
    }

    fn which(&self) -> (&'static str, String) {
        ("test", self.1.to_string())
    }

    /// A route's answer. Only `/v1/agreements/<id>` has a 404 that means
    /// "no such thing"; from any other route it means the indexer does not
    /// serve that route (an older build), which is the record not being
    /// readable, not a page that does not exist.
    async fn body(&self, path: &str, query: &[(&str, String)]) -> Result<Value, IndexError> {
        match self.one(path, query).await {
            Err(IndexError::NotFound) => Err(IndexError::Unavailable(format!("{path}: the indexer has no such route"))),
            other => other,
        }
    }

    async fn one(&self, path: &str, query: &[(&str, String)]) -> Result<Value, IndexError> {
        let body = self.0.get(path, query).await?;
        if body.is_object() {
            Ok(body)
        } else {
            Err(malformed(path))
        }
    }

    async fn page(&self, path: &str, query: &[(&str, String)]) -> Result<Page, IndexError> {
        let body = self.body(path, query).await?;
        let results = body.get("results").ok_or_else(|| malformed(path))?;
        let rows = rows_of(path, results)?;
        Ok(Page {
            rows,
            next: body.get("next").and_then(Value::as_str).map(str::to_string),
            now: body.pointer("/state_root/time").and_then(Value::as_i64),
        })
    }

    /// `/v1/stats`: `{ agreements: { total, by_status }, agents, grantors, identities, rulings }`.
    pub async fn stats(&self) -> Result<Value, IndexError> {
        let body = self.body("/v1/stats", &[self.which()]).await?;
        body.get("results").filter(|r| r.is_object()).cloned().ok_or_else(|| malformed("/v1/stats"))
    }

    /// The record's time when the index last read it, in seconds.
    pub async fn read_to(&self) -> Result<Option<i64>, IndexError> {
        Ok(self.body("/v1/stats", &[self.which()]).await?.pointer("/state_root/time").and_then(Value::as_i64))
    }

    /// `/v1/agreements/recent`: everyone's agreements by their latest entry, newest first.
    pub async fn recent(&self, limit: u32, before: Option<&str>) -> Result<Page, IndexError> {
        let mut q = paging(limit, before);
        q.push(self.which());
        self.page("/v1/agreements/recent", &q).await
    }

    /// `/v1/agreements/<id>`: one agreement row, test deal or not (its `test` says).
    pub async fn agreement(&self, id: &str) -> Result<Value, IndexError> {
        let path = format!("/v1/agreements/{id}");
        let body = self.one(&path, &[]).await?;
        body.get("results").filter(|r| r.is_object()).cloned().ok_or_else(|| malformed(&path))
    }

    /// `/v1/agreements?party=`: an identity's agreements, newest proposal
    /// first, one page at a time. `role` and `status` narrow it.
    pub async fn agreements(
        &self,
        party: &str,
        role: Option<&str>,
        status: Option<&str>,
        limit: u32,
        before: Option<&str>,
    ) -> Result<Page, IndexError> {
        let mut q = vec![("party", party.to_string())];
        if let Some(role) = role {
            q.push(("role", role.to_string()));
        }
        if let Some(status) = status {
            q.push(("status", status.to_string()));
        }
        q.extend(paging(limit, before));
        q.push(self.which());
        self.page("/v1/agreements", &q).await
    }

    /// `/v1/agents?grantor=`: the identities seen writing under that account's grant.
    pub async fn agents(&self, grantor: &str) -> Result<Vec<Value>, IndexError> {
        Ok(self.page("/v1/agents", &[("grantor", grantor.to_string()), self.which()]).await?.rows)
    }

    /// `/v1/agents/directory`: every identity seen writing, latest first, with its score.
    pub async fn directory(&self, q: Option<&str>, limit: u32, before: Option<&str>) -> Result<Page, IndexError> {
        let mut query = paging(limit, before);
        if let Some(q) = q.filter(|q| !q.is_empty()) {
            query.push(("q", q.to_string()));
        }
        query.push(self.which());
        self.page("/v1/agents/directory", &query).await
    }

    /// `/v1/reputation?subject=`: the indexer's scorecard for a subject (the
    /// card is the whole body; there is no envelope).
    pub async fn reputation(&self, subject: &str) -> Result<Value, IndexError> {
        self.body("/v1/reputation", &[("subject", subject.to_string()), self.which()]).await
    }

    /// `/v1/providers/<kind>`: the listings, `kind` being `paymasters` or `adjudicators`.
    pub async fn providers(&self, kind: &str) -> Result<Vec<Value>, IndexError> {
        Ok(self.page(&format!("/v1/providers/{kind}"), &[]).await?.rows)
    }
}
