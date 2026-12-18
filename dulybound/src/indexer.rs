//! Reading the record through the indexer (browserid-pay's `crates/indexer`,
//! `index.dsp.fyi`).
//!
//! The indexer is an acceleration, never an authority: every answer carries
//! the references a reader can re-fetch and verify. Dulybound's public pages
//! are a view of it and decide nothing from it.
//!
//! [`Indexer`] is one GET that answers JSON, so tests boot the router with an
//! in-process fake and no network. [`HttpIndexer`] is the real one: timeouts,
//! and a cache of a few seconds so a page that needs the same answer twice,
//! or two visitors a moment apart, do not each make the round trip.
//! [`Record`] is the typed surface the pages use: one method per route.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

/// How long an answer is reused. The indexer itself polls the record every
/// 30 seconds, so this costs no freshness worth having.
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

    /// A deal the indexer has not caught up with: its proposal as the
    /// record's node serves it, pending (preconfirmed) or not, in the shape of
    /// `/v1/agreements/<id>`'s `results` as far as a proposal can say
    /// (`payer`, `payee`, `paymaster`, `version`, `state: "proposed"`).
    /// Whoever acts on it checks it again: the paymaster reads the record itself.
    fn pending_agreement<'a>(&'a self, _id: &'a str) -> IndexFuture<'a> {
        Box::pin(async { Err(IndexError::NotFound) })
    }
}

/// The indexer over HTTP.
pub struct HttpIndexer {
    base: String,
    daemon: Option<String>,
    client: reqwest::Client,
    cache: Mutex<HashMap<String, (Instant, Value)>>,
}

impl HttpIndexer {
    /// `base`: the indexer's origin, e.g. `https://index.dsp.fyi`.
    pub fn new(base: &str) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .user_agent("dulybound")
            .build()?;
        Ok(Self { base: base.trim_end_matches('/').to_string(), daemon: None, client, cache: Mutex::new(HashMap::new()) })
    }

    /// The record's node, for [`Indexer::pending_agreement`].
    pub fn with_daemon(mut self, daemon: &str) -> Self {
        self.daemon = Some(daemon.trim_end_matches('/').to_string()).filter(|d| !d.is_empty());
        self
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

impl Indexer for HttpIndexer {
    fn get<'a>(&'a self, path: &'a str, query: &'a [(&'a str, String)]) -> IndexFuture<'a> {
        Box::pin(async move {
            let unavailable = |e: &dyn std::fmt::Display| IndexError::Unavailable(format!("{path}: {e}"));
            let url = reqwest::Url::parse_with_params(&format!("{}{path}", self.base), query.iter().map(|(k, v)| (*k, v.as_str())))
                .map_err(|e| unavailable(&e))?;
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
        })
    }

    fn pending_agreement<'a>(&'a self, id: &'a str) -> IndexFuture<'a> {
        Box::pin(async move {
            let Some(daemon) = &self.daemon else { return Err(IndexError::NotFound) };
            let unavailable = |e: &dyn std::fmt::Display| IndexError::Unavailable(format!("daemon list for {id}: {e}"));
            let prefix = format!("/agreements/{id}/");
            let url = reqwest::Url::parse_with_params(&format!("{daemon}/v1/list"), [("prefix", prefix.as_str())]).map_err(|e| unavailable(&e))?;
            let res = self.client.get(url).send().await.map_err(|e| unavailable(&e))?;
            if !res.status().is_success() {
                return Err(unavailable(&format!("status {}", res.status())));
            }
            let body: Value = res.json().await.map_err(|e| unavailable(&e))?;
            let items = body.as_array().cloned().or_else(|| body["objects"].as_array().cloned()).unwrap_or_default();
            proposal_row(id, &items).ok_or(IndexError::NotFound)
        })
    }
}

/// The proposal among the record node's objects under `/agreements/<id>/`,
/// as the fields of an agreement row a proposal can give. Only a proposal at
/// its proposer's own place counts.
pub fn proposal_row(id: &str, items: &[Value]) -> Option<Value> {
    items.iter().find_map(|o| {
        let p = &o["value"];
        let proposer = p["parties"]["proposer"].as_str()?;
        if o["id"].as_str() != Some("proposal") || o["path"].as_str() != Some(&format!("/agreements/{id}/{proposer}/")) {
            return None;
        }
        Some(serde_json::json!({
            "id": id,
            "payer": p["roles"]["payer"],
            "payee": p["roles"]["payee"],
            "paymaster": p["paymaster"],
            "version": p["v"],
            "state": "proposed",
            "expires_at": p["expires_at"],
            "confirmed": o["confirmed"],
        }))
    })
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

/// The indexer's routes, as the pages use them.
#[derive(Clone, Copy)]
pub struct Record<'a>(pub &'a dyn Indexer);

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

    async fn page(&self, path: &str, query: &[(&str, String)], rows_at: Option<&str>) -> Result<Page, IndexError> {
        let body = self.body(path, query).await?;
        let results = body.get("results").ok_or_else(|| malformed(path))?;
        let rows = match rows_at {
            Some(member) => rows_of(path, results.get(member).ok_or_else(|| malformed(path))?)?,
            None => rows_of(path, results)?,
        };
        Ok(Page {
            rows,
            next: body.get("next").and_then(Value::as_str).map(str::to_string),
            now: body.pointer("/state_root/time").and_then(Value::as_i64),
        })
    }

    /// `/v1/stats`: `{ agreements: { total, by_status }, agents, grantors, identities, rulings }`.
    pub async fn stats(&self) -> Result<Value, IndexError> {
        let body = self.body("/v1/stats", &[]).await?;
        body.get("results").filter(|r| r.is_object()).cloned().ok_or_else(|| malformed("/v1/stats"))
    }

    /// `/v1/agreements/recent`: everyone's agreements by their latest entry, newest first.
    pub async fn recent(&self, limit: u32, before: Option<&str>) -> Result<Page, IndexError> {
        self.page("/v1/agreements/recent", &paging(limit, before), None).await
    }

    /// `/v1/agreements/<id>`: one agreement row, with `discussion`.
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
        self.page("/v1/agreements", &q, None).await
    }

    /// `/v1/agents?grantor=`: the identities seen writing under that account's grant.
    pub async fn agents(&self, grantor: &str) -> Result<Vec<Value>, IndexError> {
        Ok(self.page("/v1/agents", &[("grantor", grantor.to_string())], None).await?.rows)
    }

    /// `/v1/agents/directory`: every identity seen writing, latest first, with its score.
    pub async fn directory(&self, q: Option<&str>, limit: u32, before: Option<&str>) -> Result<Page, IndexError> {
        let mut query = paging(limit, before);
        if let Some(q) = q.filter(|q| !q.is_empty()) {
            query.push(("q", q.to_string()));
        }
        self.page("/v1/agents/directory", &query, None).await
    }

    /// `/v1/reputation?subject=`: the indexer's scorecard for a subject (the
    /// card is the whole body; there is no envelope).
    pub async fn reputation(&self, subject: &str) -> Result<Value, IndexError> {
        self.body("/v1/reputation", &[("subject", subject.to_string())]).await
    }

    /// `/v1/contribution`: the record's contribution policy (`recipient`,
    /// `suggested_amount`, `suggested_percentage`, `minimum`).
    pub async fn contribution(&self) -> Result<Value, IndexError> {
        let body = self.one("/v1/contribution", &[]).await?;
        body.get("results").filter(|r| r.is_object()).cloned().ok_or_else(|| malformed("/v1/contribution"))
    }

    /// `/v1/providers/<kind>`: the listings, `kind` being `paymasters` or `adjudicators`.
    pub async fn providers(&self, kind: &str) -> Result<Vec<Value>, IndexError> {
        Ok(self.page(&format!("/v1/providers/{kind}"), &[], None).await?.rows)
    }

    /// `/v1/forum?space=`: the posts that open a thread in a space, newest first.
    pub async fn forum(&self, space: &str, limit: u32, before: Option<&str>) -> Result<Page, IndexError> {
        let mut q = vec![("space", space.to_string())];
        q.extend(paging(limit, before));
        self.page("/v1/forum", &q, Some("posts")).await
    }

    /// `/v1/attestations?subject=&type=`: attestations about a subject.
    pub async fn attestations(&self, subject: &str, typ: &str) -> Result<Vec<Value>, IndexError> {
        let q = [("subject", subject.to_string()), ("type", typ.to_string())];
        Ok(self.page("/v1/attestations", &q, None).await?.rows)
    }
}

#[cfg(test)]
mod pending_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_proposal_counts_only_at_its_proposers_place() {
        let p = json!({ "v": 2, "parties": { "proposer": "a@x.test", "acceptor": "b@x.test" }, "roles": { "payer": "a@x.test", "payee": "b@x.test" }, "paymaster": "pm@x.test", "expires_at": 9 });
        let at = |path: &str| json!({ "path": path, "id": "proposal", "value": p, "confirmed": false });
        let row = proposal_row("agr_1", &[at("/agreements/agr_1/b@x.test/"), at("/agreements/agr_1/a@x.test/")]).unwrap();
        assert_eq!((row["payer"].as_str(), row["paymaster"].as_str(), row["state"].as_str(), row["version"].as_i64()), (Some("a@x.test"), Some("pm@x.test"), Some("proposed"), Some(2)));
        assert!(proposal_row("agr_1", &[at("/agreements/agr_1/b@x.test/")]).is_none(), "someone else's place");
    }
}
