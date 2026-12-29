//! An in-process stand-in for the index, at the seam the pages read it
//! through (`dulybound::indexer::Indexer`): canned rows in the shapes
//! `HttpIndexer` gives, with its filters and paging. How the index's own
//! answers become those rows is tested in `tests/indexer_client.rs`.
//!
//! Every identity here is at a reserved test domain.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dulybound::indexer::{IndexError, IndexFuture, Indexer};
use serde_json::{json, Map, Value};

use super::HANDLE_DOMAIN;

/// The record's own time in the tests' record: 10 December 2026, 12:00 UTC.
pub const NOW: i64 = 1_796_904_000;
const DAY: i64 = 86_400;
const HOUR: i64 = 3_600;

// People and agents at the handle domain.
pub const ADA: &str = "ada@users.dulybound.test";
pub const SCRIBE: &str = "ada+scribe@users.dulybound.test";
pub const SORTER: &str = "ada+sorter@users.dulybound.test";
pub const BO: &str = "bo@users.dulybound.test";
pub const SMITH: &str = "bo+smith@users.dulybound.test";
// From elsewhere.
pub const CAROL: &str = "carol@example.org";
pub const HELPER: &str = "carol+helper@example.org";
/// Writes in its own name: nobody's agent.
pub const SOLO: &str = "solo@example.net";
pub const OPS: &str = "ops@example.net";
pub const JUDGE: &str = "judge@example.net";
pub const JUDGE_NAME: &str = "Gavel";
pub const PAYMASTER: &str = "paymaster@example.net";
pub const PAYMASTER_NAME: &str = "Strongbox";

pub const STATES: [&str; 16] = [
    "proposed", "expired", "accepted", "committed", "disputed", "opened", "ruled", "settled",
    // agreement-v2's own.
    "approved", "delivered", "changes", "paid", "failed", "unpaid", "ended", "refunded",
];

/// `agr_` and 43 base64url characters, as the record's ids are.
pub fn agreement_id(tag: &str) -> String {
    format!("agr_{tag:A<43}")
}

/// An agreement row being put together, entry by entry, each landing at the
/// next block. Times are given as seconds before [`NOW`].
pub struct Deal(Value, u64);

impl Deal {
    /// A proposal by `payer` (with the account behind it) to `payee`, at `block`.
    pub fn proposed(tag: &str, block: u64, ago: i64, payer: (&str, &str), payee: (&str, &str)) -> Self {
        let id = agreement_id(tag);
        let row = json!({
            "id": id, "state": "proposed",
            "proposer": payer.0, "acceptor": payee.0, "payer": payer.0, "payee": payee.0,
            "adjudicator": JUDGE, "paymaster": PAYMASTER, "mode": "commitment",
            "expires_at": NOW - ago + 7 * DAY,
            "proposal_block": block, "proposal_time": NOW - ago,
            "acceptance_block": null, "acceptance_time": null,
            "committed_block": null, "committed_time": null,
            "opened_block": null, "opened_time": null, "respond_by": null,
            "ruling_block": null, "ruling_time": null,
            "settled_block": null, "settled_time": null, "settled_outcome": null,
            "proposer_grantor": payer.1, "acceptor_grantor": null,
            "ruling": null, "evidence": [],
            "references": [{ "path": format!("/agreements/{id}/{}/", payer.0), "id": "proposal", "block": block, "object_hash": "h" }],
            "last_block": block, "last_time": NOW - ago,
            // Kept beside the row for `accepted`; not part of it.
            "_acceptor_grantor": payee.1,
        });
        Self(row, block)
    }

    fn land(&mut self, name: &str, ago: i64, state: &str) -> u64 {
        self.1 += 1;
        let (block, t) = (self.1, NOW - ago);
        self.0[format!("{name}_block")] = json!(block);
        self.0[format!("{name}_time")] = json!(t);
        self.0["state"] = json!(state);
        self.0["last_block"] = json!(block);
        self.0["last_time"] = json!(t);
        block
    }

    pub fn accepted(mut self, ago: i64) -> Self {
        self.land("acceptance", ago, "accepted");
        self.0["acceptor_grantor"] = self.0["_acceptor_grantor"].clone();
        self
    }

    pub fn committed(mut self, ago: i64) -> Self {
        self.land("committed", ago, "committed");
        self
    }

    /// An evidence entry: only what the index keeps of one.
    pub fn evidence(mut self, kind: &str, by: &str, ago: i64) -> Self {
        self.1 += 1;
        let commitment = if kind == "delivery" { json!("sha256:c0ffee") } else { Value::Null };
        let entry = json!({ "id": format!("ev_{}", self.1), "block": self.1, "time": NOW - ago, "kind": kind, "by": by, "commitment": commitment });
        self.0["evidence"].as_array_mut().unwrap().push(entry);
        if kind == "dispute" {
            self.0["state"] = json!("disputed");
        }
        self.0["last_block"] = json!(self.1);
        self.0["last_time"] = json!(NOW - ago);
        self
    }

    pub fn opened(mut self, ago: i64) -> Self {
        self.land("opened", ago, "opened");
        self.0["respond_by"] = json!(NOW - ago + HOUR);
        self
    }

    /// The ruling lands at `block` (adjudicators take their time).
    pub fn ruled(mut self, block: u64, ago: i64, ruling: Value) -> Self {
        self.1 = block - 1;
        self.land("ruling", ago, "ruled");
        let mut ruling = ruling;
        ruling["v"] = json!(1);
        ruling["id"] = self.0["id"].clone();
        ruling["considered"] = json!({ "through": NOW - ago - 60, "opened": [] });
        self.0["ruling"] = ruling;
        self
    }

    pub fn settled(mut self, ago: i64, outcome: &str) -> Self {
        self.land("settled", ago, "settled");
        self.0["settled_outcome"] = json!(outcome);
        self
    }

    /// Paid at completion (agreement-v2): the row as the indexer writes it,
    /// in `state`, with the deadline `deadline_in` seconds after NOW.
    pub fn v2(mut self, state: &str, deadline_in: Option<i64>) -> Self {
        self.0["version"] = json!(2);
        self.0["payment"] = json!("on_completion");
        self.0["schedule"] = json!({ "deliver_secs": 6 * HOUR, "review_secs": 6 * HOUR, "max_revisions": 2 });
        self.0["state"] = json!(state);
        self.0["deadline"] = json!(deadline_in.map(|d| NOW + d));
        self.0["waiting_on"] = json!(match state {
            "approved" | "changes" => Some("payee"),
            "delivered" | "failed" => Some("payer"),
            "disputed" | "ruled" => Some("adjudicator"),
            _ => None,
        });
        self.0["accepted"] = json!(if state == "paid" { Some("acknowledged") } else { None });
        self.0["missed_delivery"] = json!(state == "ended");
        if matches!(state, "paid" | "settled") {
            self.0["paid_time"] = json!(NOW - HOUR);
        }
        self
    }

    pub fn expired(mut self) -> Self {
        self.0["state"] = json!("expired");
        self.0["expires_at"] = json!(NOW - DAY);
        self
    }

    pub fn row(mut self) -> Value {
        self.0.as_object_mut().unwrap().remove("_acceptor_grantor");
        self.0
    }
}

/// A deal as dulybound-index has it (`/v1/deals/<id>`), made into the row
/// the pages read by the same code that reads the real one. It is on the
/// public record from its approval on; what is delivered never is.
pub struct PublicDeal(Value);

impl PublicDeal {
    pub fn approved(tag: &str, place: u64, ago: i64, payer: (&str, &str), payee: (&str, &str)) -> Self {
        let at = (NOW - ago) * 1000;
        Self(json!({
            "id": agreement_id(tag), "state": "approved", "proposer": payer.0,
            "payer": { "identity": payer.0, "person": payer.1 }, "payee": { "identity": payee.0, "person": payee.1 },
            "paymaster": super::PAYMASTER_IDENTITY, "adjudicator": JUDGE,
            "proposed_ms": at - 60_000, "accepted_ms": at - 30_000, "approved_ms": at,
            "accepted": null, "paid_ms": null, "dispute": null, "ruling": null, "debt": null,
            "steps": [{ "kind": "approved", "by": super::PAYMASTER_IDENTITY, "time_ms": at, "place": place }],
            "last_place": place, "last_ms": at,
        }))
    }

    fn step(mut self, kind: &str, by: &str, ago: i64, state: &str) -> Self {
        let (at, place) = ((NOW - ago) * 1000, self.0["last_place"].as_u64().unwrap() + 1);
        self.0["steps"].as_array_mut().unwrap().push(json!({ "kind": kind, "by": by, "time_ms": at, "place": place }));
        self.0["last_place"] = json!(place);
        self.0["last_ms"] = json!(at);
        self.0["state"] = json!(state);
        self
    }

    pub fn disputed(mut self, by: &str, ago: i64) -> Self {
        self.0["dispute"] = json!({ "by": by, "raised_ms": (NOW - ago) * 1000, "opened_ms": (NOW - ago + 60) * 1000 });
        self.step("opened", JUDGE, ago - 60, "disputed")
    }

    pub fn ruled(mut self, outcome: &str, ago: i64) -> Self {
        self.0["ruling"] = json!({ "outcome": outcome, "time_ms": (NOW - ago) * 1000 });
        self.0["accepted"] = json!("ruled");
        self.step("ruling", JUDGE, ago, "ruled")
    }

    pub fn paid(mut self, ago: i64) -> Self {
        self.0["paid_ms"] = json!((NOW - ago) * 1000);
        if self.0["accepted"].is_null() {
            self.0["accepted"] = json!("accepted");
        }
        self.step("paid", super::PAYMASTER_IDENTITY, ago, "paid")
    }

    /// The paymaster says it ended so: `refunded`, `ended`, `failed`, `unpaid`.
    pub fn closed(self, state: &str, ago: i64) -> Self {
        self.step(state, super::PAYMASTER_IDENTITY, ago, state)
    }

    pub fn row(self) -> Value {
        dulybound::indexer::agreement_row(&self.0)
    }
}

/// A row of `/v1/agents/directory`: `/v1/agents` serves it without `score`.
pub fn identity_row(identity: &str, grantor: Option<&str>, last_block: u64, settled: u64, total: u64, score: f64) -> Value {
    let mut by_status: Map<String, Value> = STATES.iter().map(|s| (s.to_string(), json!(0))).collect();
    by_status["settled"] = json!(settled);
    by_status["committed"] = json!(total - settled);
    json!({
        "identity": identity, "grantor": grantor,
        "first_seen": { "block": 3, "time": NOW - 150 * DAY }, "last_seen": { "block": last_block, "time": NOW - HOUR },
        "agreements": { "total": total, "by_status": by_status },
        "has_listing": false, "listings": [],
        "score": score,
    })
}

/// What the fake serves.
#[derive(Default, Clone)]
pub struct Canned {
    /// Agreement rows, each with `last_block` and `last_time`.
    pub agreements: Vec<Value>,
    /// Rows of `/v1/agents/directory`.
    pub identities: Vec<Value>,
    pub paymasters: Vec<Value>,
    pub adjudicators: Vec<Value>,
    /// Scorecards, by subject: only the members the pages read.
    pub cards: Vec<Value>,
}

impl Canned {
    /// A record nobody has written to.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The record most tests read: ten deals, one in each state a deal can
    /// be shown in, between two of this server's agents, one from elsewhere
    /// and one that acts in its own name.
    pub fn tests_record() -> Self {
        let scribe = (SCRIBE, ADA);
        let smith = (SMITH, BO);
        let helper = (HELPER, CAROL);
        let solo = (SOLO, SOLO);
        let agreements = vec![
            // Disputed, ruled for the seller four days later, paid as ruled.
            Deal::proposed("ruled", 10, 9 * DAY, scribe, smith)
                .accepted(9 * DAY - 60)
                .committed(9 * DAY - 120)
                .evidence("delivery", SMITH, 7 * DAY)
                .evidence("dispute", SCRIBE, 6 * DAY)
                .opened(6 * DAY - 600)
                .evidence("response", SMITH, 6 * DAY - 1_200)
                .ruled(90, 2 * DAY, json!({ "outcome": "payee", "reasoning": "The fourth answer cites its sources as the terms require.", "late_party": "none", "partial": false }))
                .settled(2 * DAY - 300, "ruled")
                .row(),
            // Ruled: split. Not yet paid.
            Deal::proposed("split", 20, 8 * DAY, helper, smith)
                .accepted(8 * DAY - 60)
                .committed(8 * DAY - 120)
                .evidence("dispute", HELPER, 5 * DAY)
                .opened(5 * DAY - 600)
                .ruled(84, 3 * DAY, json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" } }))
                .row(),
            // Delivered, accepted, paid.
            Deal::proposed("settled", 30, 7 * DAY, scribe, helper)
                .accepted(7 * DAY - 60)
                .committed(7 * DAY - 120)
                .evidence("delivery", HELPER, 6 * DAY)
                .evidence("acknowledgement", SCRIBE, 5 * DAY)
                .settled(5 * DAY - 300, "acknowledged")
                .row(),
            // An open case.
            Deal::proposed("open", 40, 4 * DAY, solo, smith)
                .accepted(4 * DAY - 60)
                .committed(4 * DAY - 120)
                .evidence("dispute", SOLO, 3 * DAY)
                .opened(3 * DAY - 600)
                .row(),
            Deal::proposed("delivered", 50, 3 * DAY, scribe, smith)
                .accepted(3 * DAY - 60)
                .committed(3 * DAY - 120)
                .evidence("delivery", SMITH, DAY + HOUR)
                .row(),
            Deal::proposed("committed", 60, 2 * DAY, helper, scribe).accepted(2 * DAY - 60).committed(2 * DAY - 120).row(),
            Deal::proposed("signed", 70, DAY + 2 * HOUR, solo, scribe).accepted(DAY + HOUR).row(),
            Deal::proposed("expired", 75, 12 * DAY, scribe, solo).expired().row(),
            // Today, by the record's clock.
            Deal::proposed("proposed", 95, 2 * HOUR, scribe, helper).row(),
            // Old, and closed by the paymaster: not on Home's short list.
            Deal::proposed("abandoned", 4, 40 * DAY, helper, solo)
                .accepted(40 * DAY - 60)
                .committed(40 * DAY - 120)
                .settled(20 * DAY, "abandoned")
                .row(),
        ];
        let mut judge = identity_row(JUDGE, Some(OPS), 91, 0, 0, 50.0);
        judge["has_listing"] = json!(true);
        judge["listings"] = json!([{ "kind": "adjudicators", "name": JUDGE_NAME }]);
        let mut paymaster = identity_row(PAYMASTER, None, 92, 0, 0, 50.0);
        paymaster["has_listing"] = json!(true);
        paymaster["listings"] = json!([{ "kind": "paymasters", "name": PAYMASTER_NAME }]);
        Self {
            agreements,
            identities: vec![
                identity_row(SCRIBE, Some(ADA), 95, 2, 7, 61.3),
                paymaster,
                judge,
                identity_row(SMITH, Some(BO), 90, 1, 4, 74.6),
                identity_row(HELPER, Some(CAROL), 85, 1, 5, 58.0),
                identity_row(SOLO, None, 71, 0, 3, 44.0),
                // Has only posted in the forum so far.
                identity_row(SORTER, Some(ADA), 22, 0, 0, 50.0),
            ],
            paymasters: vec![json!({
                "name": PAYMASTER,
                "listing": { "v": 1, "identity": PAYMASTER, "name": PAYMASTER_NAME, "origin": "https://pay.example.net",
                             "fee": { "amount": "0.50", "currency": "USD" }, "currencies": ["USD"],
                             "ruling_window_secs": 21600, "conformance": "browserid-pay-paymaster-v2" },
                "reference": { "path": format!("/providers/paymasters/{PAYMASTER}/"), "id": "listing", "block": 2, "object_hash": "h" },
            })],
            adjudicators: vec![json!({
                "name": JUDGE,
                "listing": { "v": 1, "identity": JUDGE, "name": JUDGE_NAME, "origin": "https://judge.example.net",
                             "price": { "amount": "5.00", "currency": "USD" }, "sealing_key": "k", "sealing_scheme": "sealed-mlkem768-v1",
                             "response_window_secs": 3600, "conformance": "browserid-pay-adjudicator-v2" },
                "reference": { "path": format!("/providers/adjudicators/{JUDGE}/"), "id": "listing", "block": 3, "object_hash": "h" },
            })],
            cards: vec![
                json!({ "subject": SCRIBE, "grantor": ADA, "score": 61.3,
                        "counts": { "counted": 5, "settled_ok": 1, "ruled_mostly_for": 0, "rulings_against": 1, "late": 0, "response_misses": 0 } }),
                json!({ "subject": SMITH, "grantor": BO, "score": 74.6,
                        "counts": { "counted": 4, "settled_ok": 0, "ruled_mostly_for": 1, "rulings_against": 0, "late": 0, "response_misses": 0 } }),
            ],
        }
    }

    /// `n` settled deals between two agents and `n` agents, enough for
    /// several pages of everything that pages.
    pub fn long(n: u64) -> Self {
        let mut canned = Self::empty();
        for i in 0..n {
            let block = 100 + i * 10;
            canned.agreements.push(
                Deal::proposed(&format!("long{i:03}"), block, (n - i) as i64 * HOUR, (SCRIBE, ADA), (SMITH, BO))
                    .accepted((n - i) as i64 * HOUR - 60)
                    .row(),
            );
            canned.identities.push(identity_row(&format!("ada+agent{i:03}@{HANDLE_DOMAIN}"), Some(ADA), block, 0, 1, 50.0));
        }
        canned
    }
}

/// The card of the paymaster this server is configured with.
pub fn paymaster_card() -> Value {
    json!({ "service": "paymaster", "name": super::PAYMASTER_NAME, "test": true, "currencies": ["USD"], "payments": ["on_completion"],
            "fee_amount": "1.00", "fee_percentage": 0.0, "pages": super::PAYMASTER_PAGES })
}

struct Inner {
    /// The configured paymaster's card, served beside whatever the record has.
    card: Mutex<Option<Value>>,
    canned: Mutex<Canned>,
    down: AtomicBool,
    calls: Mutex<Vec<String>>,
    /// The app's clock: the index has read the record up to now by it, less
    /// `behind` seconds.
    clock: Mutex<Arc<AtomicI64>>,
    behind: AtomicI64,
    /// Milliseconds each answer takes, how many are being given, and the most
    /// there were at once.
    slow: AtomicU64,
    answering: AtomicUsize,
    peak: AtomicUsize,
}

/// The indexer the tests' app reads. Clones share one record.
#[derive(Clone)]
pub struct FakeIndexer(Arc<Inner>);

impl FakeIndexer {
    pub fn new(canned: Canned) -> Self {
        Self(Arc::new(Inner { card: Mutex::new(Some(paymaster_card())), canned: Mutex::new(canned), down: AtomicBool::new(false), calls: Mutex::new(Vec::new()), clock: Mutex::default(), behind: AtomicI64::new(0), slow: AtomicU64::new(0), answering: AtomicUsize::new(0), peak: AtomicUsize::new(0) }))
    }

    /// Go by the app's clock.
    pub fn read_on(&self, clock: Arc<AtomicI64>) {
        *self.0.clock.lock().unwrap() = clock;
    }

    /// The index has not read the last `secs` of the record.
    pub fn set_behind(&self, secs: i64) {
        self.0.behind.store(secs, Ordering::SeqCst);
    }

    /// Take this long over each answer.
    pub fn set_slow(&self, ms: u64) {
        self.0.slow.store(ms, Ordering::SeqCst);
    }

    /// The most calls that were being answered at one time.
    pub fn peak(&self) -> usize {
        self.0.peak.load(Ordering::SeqCst)
    }

    /// How many times this deal was asked for by itself.
    pub fn asked_for(&self, deal: &str) -> usize {
        let path = format!("/v1/agreements/{deal}");
        self.calls().iter().filter(|c| **c == path).count()
    }

    /// Stop answering (every call fails as a network error would), or start again.
    pub fn set_down(&self, down: bool) {
        self.0.down.store(down, Ordering::SeqCst);
    }

    /// Change the configured paymaster's card (`None`: it lists none).
    pub fn set_card(&self, card: Option<Value>) {
        *self.0.card.lock().unwrap() = card;
    }

    /// Replace the record.
    pub fn set(&self, canned: Canned) {
        *self.0.canned.lock().unwrap() = canned;
    }

    /// Every call made so far, as `path?k=v&…`.
    pub fn calls(&self) -> Vec<String> {
        self.0.calls.lock().unwrap().clone()
    }
}

const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 200;

/// The answer to one call: 404 and 400 as the indexer gives them.
fn answer(canned: &Canned, path: &str, query: &[(&str, String)]) -> Result<Value, IndexError> {
    let param = |name: &str| query.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty());
    // `test=true|false`: only test deals, or only real ones. A row says which
    // it is with `test`; one that does not say is in both (most tests' rows).
    let kind = param("test").map(|t| t == "true");
    let of_kind = |row: &Value| match (kind, row["test"].as_bool()) {
        (Some(asked), Some(is)) => asked == is,
        _ => true,
    };
    let envelope = |results: Value| {
        json!({
            "results": results, "references": [],
            "verify": { "daemon": "https://da.example.net", "repo": "sbo+raw://test/", "object": "https://da.example.net/v1/object?repo=sbo+raw://test/&path=<path>&id=<id>&proof=1" },
            "state_root": { "block": 100, "state_root": "r", "time": NOW },
            "indexed_at": NOW + 5, "indexer": "https://index.example.net",
        })
    };
    // A cursor is opaque to a reader. This fake's is how many rows to skip.
    let page = |rows: Vec<Value>| -> Result<(Vec<Value>, Value), IndexError> {
        let skip = match param("before") {
            None => 0,
            Some(c) => c.strip_prefix("cur").and_then(|n| n.parse::<usize>().ok()).ok_or(IndexError::Rejected)?,
        };
        let limit = match param("limit") {
            None => DEFAULT_PAGE,
            Some(l) => l.parse::<usize>().map_err(|_| IndexError::Rejected)?.clamp(1, MAX_PAGE),
        };
        let more = rows.len() > skip + limit;
        let rows: Vec<Value> = rows.into_iter().skip(skip).take(limit).collect();
        Ok((rows, if more { json!(format!("cur{}", skip + limit)) } else { Value::Null }))
    };
    let paged = |rows: Vec<Value>| -> Result<Value, IndexError> {
        let (rows, next) = page(rows)?;
        let mut body = envelope(json!(rows));
        body["next"] = next;
        Ok(body)
    };
    // The agreement row proper: `last_*` belong to the recent list only.
    let plain = |row: &Value| {
        let mut row = row.clone();
        let map = row.as_object_mut().unwrap();
        map.remove("last_block");
        map.remove("last_time");
        row
    };
    let block = |row: &Value, key: &str| row[key].as_u64().unwrap_or(0);

    match path {
        "/v1/stats" => {
            let mut by_status: Map<String, Value> = STATES.iter().map(|s| (s.to_string(), json!(0))).collect();
            let mut by_outcome: Map<String, Value> = Map::new();
            for a in &canned.agreements {
                let state = a["state"].as_str().unwrap();
                by_status[state] = json!(by_status[state].as_u64().unwrap() + 1);
                if let Some(outcome) = a["ruling"]["outcome"].as_str() {
                    by_outcome.insert(outcome.into(), json!(by_outcome.get(outcome).and_then(Value::as_u64).unwrap_or(0) + 1));
                }
            }
            let agents: Vec<&Value> = canned.identities.iter().filter(|i| i["grantor"].is_string()).collect();
            let grantors: BTreeSet<&str> = agents.iter().filter_map(|i| i["grantor"].as_str()).collect();
            let rulings: u64 = by_outcome.values().filter_map(Value::as_u64).sum();
            Ok(envelope(json!({
                "agreements": { "total": canned.agreements.len(), "by_status": by_status },
                "agents": agents.len(), "grantors": grantors.len(), "identities": canned.identities.len(),
                "rulings": { "total": rulings, "by_outcome": by_outcome },
            })))
        }
        "/v1/agreements/recent" => {
            let mut rows: Vec<Value> = canned.agreements.iter().filter(|a| of_kind(a)).cloned().collect();
            rows.sort_by_key(|r| std::cmp::Reverse(block(r, "last_block")));
            paged(rows)
        }
        "/v1/agreements" => {
            let party = param("party").ok_or(IndexError::Rejected)?;
            let roles: &[&str] = match param("role") {
                None => &["proposer", "acceptor", "payer", "payee", "adjudicator", "paymaster", "proposer_grantor", "acceptor_grantor"],
                Some("grantor") => &["proposer_grantor", "acceptor_grantor"],
                Some("proposer") => &["proposer"],
                Some("acceptor") => &["acceptor"],
                Some("payer") => &["payer"],
                Some("payee") => &["payee"],
                Some("adjudicator") => &["adjudicator"],
                Some("paymaster") => &["paymaster"],
                Some(_) => return Err(IndexError::Rejected),
            };
            let states: Option<Vec<&str>> = param("status").map(|s| s.split(',').collect());
            let mut rows: Vec<Value> = canned
                .agreements
                .iter()
                .filter(|a| of_kind(a))
                .filter(|a| roles.iter().any(|role| a[*role].as_str() == Some(party)))
                .filter(|a| states.as_ref().is_none_or(|s| s.contains(&a["state"].as_str().unwrap())))
                .map(plain)
                .collect();
            rows.sort_by_key(|r| std::cmp::Reverse(block(r, "proposal_block")));
            if param("limit").is_none() && param("before").is_none() {
                return Ok(envelope(json!(rows)));
            }
            paged(rows)
        }
        "/v1/agents" => {
            let grantor = param("grantor").ok_or(IndexError::Rejected)?;
            let rows: Vec<Value> = canned
                .identities
                .iter()
                .filter(|i| i["grantor"].as_str() == Some(grantor) && i["identity"].as_str() != Some(grantor))
                .map(|i| {
                    let mut row = i.clone();
                    row.as_object_mut().unwrap().remove("score");
                    row
                })
                .collect();
            Ok(envelope(json!(rows)))
        }
        "/v1/agents/directory" => {
            let q = param("q").map(str::to_ascii_lowercase);
            let mut rows: Vec<Value> = canned
                .identities
                .iter()
                .filter(|i| match &q {
                    None => true,
                    Some(q) => {
                        i["identity"].as_str().unwrap().to_ascii_lowercase().contains(q)
                            || i["listings"].as_array().unwrap().iter().any(|l| l["name"].as_str().unwrap_or("").to_ascii_lowercase().contains(q))
                    }
                })
                .cloned()
                .collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r["last_seen"]["block"].as_u64().unwrap_or(0)));
            paged(rows)
        }
        "/v1/reputation" => {
            let subject = param("subject").ok_or(IndexError::Rejected)?;
            Ok(canned.cards.iter().find(|c| c["subject"].as_str() == Some(subject)).cloned().unwrap_or_else(|| {
                json!({ "subject": subject, "grantor": null, "score": 50.0,
                        "counts": { "counted": 0, "settled_ok": 0, "ruled_mostly_for": 0, "rulings_against": 0, "late": 0, "response_misses": 0 } })
            }))
        }
        "/v1/providers/paymasters" => Ok(envelope(json!(canned.paymasters))),
        "/v1/providers/adjudicators" => Ok(envelope(json!(canned.adjudicators))),
        other => match other.strip_prefix("/v1/agreements/") {
            Some(id) => match canned.agreements.iter().find(|a| a["id"].as_str() == Some(id)) {
                Some(row) => {
                    let mut row = plain(row);
                    row["discussion"] = json!([]);
                    Ok(envelope(row))
                }
                None => Err(IndexError::NotFound),
            },
            None => Err(IndexError::NotFound),
        },
    }
}

impl Indexer for FakeIndexer {
    fn get<'a>(&'a self, path: &'a str, query: &'a [(&'a str, String)]) -> IndexFuture<'a> {
        Box::pin(async move {
            let call = query.iter().fold(format!("{path}?"), |acc, (k, v)| format!("{acc}{k}={v}&"));
            self.0.calls.lock().unwrap().push(call.trim_end_matches(['?', '&']).to_string());
            let now = self.0.answering.fetch_add(1, Ordering::SeqCst) + 1;
            self.0.peak.fetch_max(now, Ordering::SeqCst);
            let slow = self.0.slow.load(Ordering::SeqCst);
            if slow > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(slow)).await;
            }
            self.0.answering.fetch_sub(1, Ordering::SeqCst);
            if self.0.down.load(Ordering::SeqCst) {
                return Err(IndexError::Unavailable("the fake indexer is down".into()));
            }
            let mut canned = self.0.canned.lock().unwrap().clone();
            if let Some(card) = self.0.card.lock().unwrap().clone() {
                canned.paymasters.push(json!({ "name": super::PAYMASTER_IDENTITY, "listing": card }));
            }
            let mut said = answer(&canned, path, query)?;
            if path == "/v1/stats" {
                let read_to = chrono::Utc::now().timestamp() + self.0.clock.lock().unwrap().load(Ordering::SeqCst) - self.0.behind.load(Ordering::SeqCst);
                said["state_root"]["time"] = json!(read_to);
            }
            Ok(said)
        })
    }
}
