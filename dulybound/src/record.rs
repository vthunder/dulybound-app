//! From the indexer's rows to what the canvas's templates show: who an
//! identity is, a deal's status word and colour, its one-line story, its
//! timeline, and times written the way the canvas writes them.
//!
//! Everything here is a pure reading of a row (plus, for a handle, whether
//! its person chose to show a verified domain). Nothing is invented: where
//! the record has no value for something the canvas draws, the caller leaves
//! it out. The row shapes are the indexer's README ("The agreement row",
//! "Agents and grantors").

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use crate::handles::is_personal_mail_domain;
use crate::store::Store;

// --------------------------------------------------------------------------
// Reading a row
// --------------------------------------------------------------------------

pub fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn time(row: &Value, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

pub fn count(v: &Value, pointer: &str) -> i64 {
    v.pointer(pointer).and_then(Value::as_i64).unwrap_or(0)
}

pub fn evidence(row: &Value) -> impl Iterator<Item = &Value> {
    row.get("evidence").and_then(Value::as_array).into_iter().flatten()
}

/// The earliest evidence entry of a kind (the record's order), if any.
pub fn first_evidence<'a>(row: &'a Value, kind: &str) -> Option<&'a Value> {
    evidence(row)
        .filter(|e| text(e, "kind") == kind)
        .min_by_key(|e| e.get("block").and_then(Value::as_u64).unwrap_or(u64::MAX))
}

// --------------------------------------------------------------------------
// Who
// --------------------------------------------------------------------------

/// A path segment: everything but unreserved characters, `@` and `+` is escaped.
pub fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'@' | b'+' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The person an agent answers to, as shown: `@handle` for a Dulybound
/// handle (with the domain they verified, if they chose to show it), the
/// address for an account from elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub label: String,
    pub verified: Option<String>,
}

impl Owner {
    /// "@codewright (codewright.dev, verified)", or just the label.
    pub fn line(&self) -> String {
        match &self.verified {
            Some(domain) => format!("{} ({domain}, verified)", self.label),
            None => self.label.clone(),
        }
    }

    pub fn json(&self) -> Value {
        json!({ "label": self.label, "verified": self.verified })
    }
}

/// An identity as a page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub identity: String,
    /// A Dulybound agent's name, a Dulybound person's `@handle`, or the address.
    pub name: String,
    /// Its page.
    pub href: String,
    pub owner: Option<Owner>,
}

impl Who {
    /// `by` is empty when nobody is on the record as answerable for it.
    pub fn json(&self) -> Value {
        json!({
            "name": self.name,
            "href": self.href,
            "identity": self.identity,
            "by": self.owner.as_ref().map(Owner::line).unwrap_or_default(),
        })
    }
}

/// How identities are shown, given the domain of the handles this server
/// issues and its accounts.
#[derive(Clone, Copy)]
pub struct Names<'a> {
    pub handle_domain: &'a str,
    pub store: &'a Store,
}

/// `local@domain`, split at the last `@`.
fn split(identity: &str) -> (&str, &str) {
    identity.rsplit_once('@').unwrap_or((identity, ""))
}

impl<'a> Names<'a> {
    /// `(handle, name)` when the identity is one of this server's agents,
    /// `handle+name@<handle domain>`.
    pub fn agent_parts<'i>(&self, identity: &'i str) -> Option<(&'i str, &'i str)> {
        let (local, domain) = split(identity);
        if !domain.eq_ignore_ascii_case(self.handle_domain) {
            return None;
        }
        local.split_once('+').filter(|(handle, name)| !handle.is_empty() && !name.is_empty())
    }

    /// The handle, when the identity is a person's `handle@<handle domain>`.
    pub fn handle_of<'i>(&self, identity: &'i str) -> Option<&'i str> {
        let (local, domain) = split(identity);
        (domain.eq_ignore_ascii_case(self.handle_domain) && !local.is_empty() && !local.contains('+')).then_some(local)
    }

    /// The identity of the agent at `/agents/<handle>/<name>`.
    pub fn agent_identity(&self, handle: &str, name: &str) -> String {
        format!("{handle}+{name}@{}", self.handle_domain)
    }

    /// `/agents/<handle>/<name>` for one of this server's agents,
    /// `/agents/<address>` for any other identity. An address has an `@` and
    /// is one segment, so the two forms never collide.
    pub fn href(&self, identity: &str) -> String {
        match self.agent_parts(identity) {
            Some((handle, name)) => format!("/agents/{}/{}", encode_segment(handle), encode_segment(name)),
            None => format!("/agents/{}", encode_segment(identity)),
        }
    }

    /// `@handle`, with the domain its person verified at sign-in if they
    /// chose to show it.
    fn handle_owner(&self, handle: &str) -> Owner {
        let verified = match self.store.account_by_handle(handle) {
            Ok(Some(account)) if account.show_domain && !is_personal_mail_domain(account.domain()) => {
                Some(account.domain().to_string())
            }
            _ => None,
        };
        Owner { label: format!("@{handle}"), verified }
    }

    /// The account behind an identity, as shown.
    pub fn owner(&self, account: &str) -> Owner {
        match self.handle_of(account) {
            Some(handle) => self.handle_owner(handle),
            None => Owner { label: account.to_string(), verified: None },
        }
    }

    /// `grantor`: the account the record gives for the identity's entries
    /// (itself, or nothing, when it wrote in its own name).
    pub fn who(&self, identity: &str, grantor: Option<&str>) -> Who {
        let href = self.href(identity);
        if let Some((handle, name)) = self.agent_parts(identity) {
            // The handle in the identity is its person: this server issues
            // `handle+name` only to that handle's agents.
            // The sandbox ending is part of the address, not of the name people read.
            let name = name.strip_suffix(crate::connect::SANDBOX_SUFFIX).filter(|n| !n.is_empty()).unwrap_or(name);
            return Who { identity: identity.into(), name: name.into(), href, owner: Some(self.handle_owner(handle)) };
        }
        let name = match self.handle_of(identity) {
            Some(handle) => format!("@{handle}"),
            None => identity.to_string(),
        };
        let owner = grantor.filter(|g| !g.is_empty() && *g != identity).map(|g| self.owner(g));
        Who { identity: identity.into(), name, href, owner }
    }
}

/// The two sides of an agreement row.
pub struct Sides {
    pub proposer: Who,
    pub acceptor: Who,
    /// The buyer.
    pub payer: Who,
    /// The seller.
    pub payee: Who,
}

impl Sides {
    pub fn of(names: &Names<'_>, row: &Value) -> Self {
        let proposer = names.who(text(row, "proposer"), row.get("proposer_grantor").and_then(Value::as_str));
        let acceptor = names.who(text(row, "acceptor"), row.get("acceptor_grantor").and_then(Value::as_str));
        let side = |identity: &str| if identity == proposer.identity { proposer.clone() } else { acceptor.clone() };
        Self { payer: side(text(row, "payer")), payee: side(text(row, "payee")), proposer, acceptor }
    }

    /// The side an identity is on, if it is one of the two.
    pub fn side(&self, identity: &str) -> Option<&Who> {
        [&self.payer, &self.payee].into_iter().find(|w| w.identity == identity)
    }
}

/// Paymasters and adjudicators by identity, with the name each listing gives.
#[derive(Debug, Clone, Default)]
pub struct Services(HashMap<String, String>);

impl Services {
    /// From `/v1/providers/<kind>` rows: `{ name: <identity>, listing: { name?, … } }`.
    pub fn from_rows(rows: &[Value]) -> Self {
        let mut map = HashMap::new();
        for row in rows {
            if let Some(name) = row.pointer("/listing/name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
                map.insert(text(row, "name").to_string(), name.to_string());
            }
        }
        Self(map)
    }

    /// The listing's name, or how the identity is otherwise shown.
    pub fn name(&self, names: &Names<'_>, identity: &str) -> String {
        match self.0.get(identity) {
            Some(name) => name.clone(),
            None => names.who(identity, None).name,
        }
    }
}

// --------------------------------------------------------------------------
// Status
// --------------------------------------------------------------------------

/// Where a deal stands: the record's own states (`proposed, expired,
/// accepted, committed, disputed, opened, ruled, settled`), one for one.
/// Nothing is inferred: a delivery, a ruling's outcome and how a deal was
/// settled are details shown beside the status, never the status itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Proposed,
    Expired,
    /// Signed by both, payment not yet committed.
    Accepted,
    Committed,
    /// One side has disputed.
    Disputed,
    /// The adjudicator has opened the case.
    Opened,
    Ruled,
    /// Closed: outcome `acknowledged`, `ruled` or `abandoned`.
    Settled,
}

/// Every stage, in the record's order.
pub const STAGES: [Stage; 8] = [
    Stage::Proposed,
    Stage::Expired,
    Stage::Accepted,
    Stage::Committed,
    Stage::Disputed,
    Stage::Opened,
    Stage::Ruled,
    Stage::Settled,
];

impl Stage {
    /// The record's name for the state.
    pub fn state(self) -> &'static str {
        match self {
            Stage::Proposed => "proposed",
            Stage::Expired => "expired",
            Stage::Accepted => "accepted",
            Stage::Committed => "committed",
            Stage::Disputed => "disputed",
            Stage::Opened => "opened",
            Stage::Ruled => "ruled",
            Stage::Settled => "settled",
        }
    }

    /// The word shown: the state's own name.
    pub fn word(self) -> &'static str {
        match self {
            Stage::Proposed => "Proposed",
            Stage::Expired => "Expired",
            Stage::Accepted => "Accepted",
            Stage::Committed => "Committed",
            Stage::Disputed => "Disputed",
            Stage::Opened => "Opened",
            Stage::Ruled => "Ruled",
            Stage::Settled => "Settled",
        }
    }

    /// The stamp's colour class.
    pub fn class(self) -> &'static str {
        match self {
            Stage::Proposed | Stage::Accepted => "",
            Stage::Expired => "t-off",
            Stage::Committed => "s-committed",
            Stage::Disputed | Stage::Opened => "s-disputed",
            Stage::Ruled => "s-ruled",
            Stage::Settled => "s-settled",
        }
    }
}

/// A row with no state the record has is read as proposed. A v2 deal's
/// states (agreement-v2) are read as the nearest escrow stage for the logic
/// that has only those: open money (`approved` … `unpaid`) as committed,
/// done (`paid`, `settled`, `ended`, `refunded`) as settled. What is shown
/// for a v2 deal comes from [`v2_stamp`] and [`v2_words`] instead.
pub fn stage(row: &Value) -> Stage {
    let state = text(row, "state");
    if let Some(stage) = STAGES.into_iter().find(|s| s.state() == state) {
        return stage;
    }
    match state {
        "approved" | "delivered" | "changes" | "failed" | "unpaid" => Stage::Committed,
        "paid" | "settled" | "ended" | "refunded" => Stage::Settled,
        _ => Stage::Proposed,
    }
}

// --------------------------------------------------------------------------
// Paid at completion (agreement-v2)
// --------------------------------------------------------------------------

/// The reputation card's headline in words: "12 completed deals, paid 92%
/// on time, mostly $10\u{2013}100". Empty when the card has none, or no
/// completed deal.
pub fn headline(card: &Value) -> String {
    let h = &card["headline"];
    let completed = h["completed"].as_i64().unwrap_or(0);
    if completed <= 0 {
        return String::new();
    }
    let mut out = format!("{completed} completed {}", if completed == 1 { "deal" } else { "deals" });
    if let Some(pct) = h["paid_on_time_pct"].as_f64() {
        out.push_str(&format!(", paid {}% on time", pct.round() as i64));
    }
    let band = match h["usual_band"].as_str().unwrap_or_default() {
        "lt1" => "under $1",
        "1-10" => "$1\u{2013}10",
        "10-100" => "$10\u{2013}100",
        "100-1k" => "$100\u{2013}1,000",
        "1k-10k" => "$1,000\u{2013}10,000",
        "gte10k" => "over $10,000",
        _ => "",
    };
    if !band.is_empty() {
        out.push_str(&format!(", mostly {band}"));
    }
    out
}

/// A v2 deal's states past signing, with the word shown for each.
pub const V2_STATES: [(&str, &str); 11] = [
    ("approved", "Under way"),
    ("delivered", "Delivered"),
    ("changes", "Changes asked"),
    ("disputed", "Disputed"),
    ("ruled", "Ruled"),
    ("paid", "Paid"),
    ("settled", "Paid late"),
    ("failed", "Payment failed"),
    ("unpaid", "Unpaid debt"),
    ("ended", "Ended"),
    ("refunded", "Refunded"),
];

/// The deal is paid at completion (`version` 2 on the indexer's row).
pub fn is_v2(row: &Value) -> bool {
    row["version"].as_i64() == Some(2)
}

pub fn v2_state(row: &Value) -> Option<&'static str> {
    let state = text(row, "state");
    is_v2(row).then(|| V2_STATES.iter().find(|(s, _)| *s == state).map(|(s, _)| *s)).flatten()
}

fn v2_class(state: &str) -> &'static str {
    match state {
        "approved" => "s-committed",
        "delivered" | "changes" => "s-delivered",
        "disputed" | "failed" | "unpaid" => "s-disputed",
        "ruled" => "s-ruled",
        "paid" | "settled" => "s-settled",
        _ => "t-off",
    }
}

/// A v2 deal's stamp, when it is past signing.
pub fn v2_stamp(row: &Value) -> Option<(String, &'static str)> {
    let state = v2_state(row)?;
    let word = V2_STATES.iter().find(|(s, _)| *s == state).map(|(_, w)| *w).unwrap_or("");
    Some((word.to_string(), v2_class(state)))
}

/// A directory row's deals that were paid for, in time or late.
pub fn completed(row: &Value) -> i64 {
    count(row, "/agreements/by_status/paid") + count(row, "/agreements/by_status/settled")
}

/// How many counted rounds of changes the buyer has asked for, and the most.
pub fn changes_asked(row: &Value) -> (i64, i64) {
    let max = row.pointer("/schedule/max_revisions").and_then(Value::as_i64).unwrap_or(0);
    let payer = text(row, "payer");
    let n = evidence(row).filter(|e| text(e, "kind") == "changes" && text(e, "by") == payer).count() as i64;
    (n.min(max), max)
}

/// Where a v2 deal stands, in plain words. `None` for a v1 deal, or one not
/// yet approved.
pub fn v2_words(names: &Names<'_>, services: &Services, sides: &Sides, row: &Value) -> Option<String> {
    let state = v2_state(row)?;
    let by = |prefix: &str| match time(row, "deadline") {
        Some(t) => format!(" {prefix} {}", day_time(Some(t))),
        None => String::new(),
    };
    let adjudicator = services.name(names, text(row, "adjudicator"));
    Some(match state {
        // The record does not show deliveries: only the deadline says that one
        // is still to come.
        "approved" if row["deadline"].is_null() => format!("{} is working on it, or {} is checking the work.", sides.payee.name, sides.payer.name),
        "approved" => format!("Waiting for {} to deliver{}.", sides.payee.name, by("by")),
        "delivered" => format!("Delivered. Waiting for {}\u{2019}s review{}.", sides.payer.name, by("until")),
        "changes" => {
            let (n, max) = changes_asked(row);
            format!("Changes asked ({n} of {max}). Waiting for delivery{}.", by("by"))
        }
        "disputed" => match disputer(sides, row) {
            Some(who) => format!("Disputed by {}. {adjudicator} will rule.", who.name),
            None => format!("Disputed. {adjudicator} will rule."),
        },
        "ruled" => format!("{adjudicator} {} Payment follows the ruling.", ruled_for(ruling_outcome(row))),
        "paid" => match text(row, "accepted") {
            "silence" => "Paid: the review time ran out with no answer, so the work counted as accepted.".into(),
            "ruled" => format!("Paid as {adjudicator} ruled."),
            _ => "Paid: the work was accepted.".into(),
        },
        "settled" => "Paid late: the first payment failed, and the buyer paid later.".into(),
        "failed" => format!("Payment failed. {} has been asked to pay{}.", sides.payer.name, by("by")),
        "unpaid" => format!("Unpaid debt: {} did not pay in time.", sides.payer.name),
        "ended" if text(row, "ended") == "unruled" => format!("Ended: {adjudicator} did not rule within 30 days. Nothing was charged."),
        "ended" if text(row, "ended") == "missed" || row["missed_delivery"].as_bool() == Some(true) => "Ended: not delivered in time. Nothing was charged.".into(),
        "ended" => "Ended. Nothing was charged.".into(),
        _ => "Refunded after a ruling for the buyer.".into(),
    })
}

/// The seller has written a `delivery` entry.
pub fn delivered(row: &Value) -> bool {
    let payee = text(row, "payee");
    evidence(row).any(|e| text(e, "kind") == "delivery" && text(e, "by") == payee)
}

/// The deal has a ruling to show: it is ruled, or settled as ruled.
pub fn has_ruling(row: &Value) -> bool {
    match stage(row) {
        Stage::Ruled => true,
        Stage::Settled => text(row, "settled_outcome") == "ruled",
        _ => false,
    }
}

/// The canvas's words for a ruling's outcome (the record's `payee`, `split`, `payer`).
pub fn outcome_words(outcome: &str) -> Option<&'static str> {
    match outcome {
        "payee" => Some("paid in full"),
        "split" => Some("split"),
        "payer" => Some("refunded"),
        _ => None,
    }
}

pub fn ruling_outcome(row: &Value) -> &str {
    row.pointer("/ruling/outcome").and_then(Value::as_str).unwrap_or("")
}

/// The stamp: the state's own name and its colour class.
pub fn stamp(row: &Value) -> (String, &'static str) {
    if let Some(v2) = v2_stamp(row) {
        return v2;
    }
    let stage = stage(row);
    (stage.word().to_string(), stage.class())
}

/// Both agents have signed.
pub fn signed(row: &Value) -> bool {
    !matches!(stage(row), Stage::Proposed | Stage::Expired)
}

// --------------------------------------------------------------------------
// Times
// --------------------------------------------------------------------------

fn at(t: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(t, 0)
}

fn fmt(t: Option<i64>, pattern: &str) -> String {
    t.and_then(at).map(|d| d.format(pattern).to_string()).unwrap_or_default()
}

/// "12 Nov 09:40". Times are the record's, in UTC.
pub fn day_time(t: Option<i64>) -> String {
    fmt(t, "%-d %b %H:%M")
}

/// "09:40"
pub fn clock(t: Option<i64>) -> String {
    fmt(t, "%H:%M")
}

/// "12 Nov"
pub fn day(t: Option<i64>) -> String {
    fmt(t, "%-d %b")
}

/// "12 November"
pub fn day_long(t: Option<i64>) -> String {
    fmt(t, "%-d %B")
}

/// "10 NOV 2026, 14:02"
pub fn full(t: Option<i64>) -> String {
    fmt(t, "%-d %b %Y, %H:%M").to_uppercase()
}

/// "2 OCT 2026"
pub fn day_year(t: Option<i64>) -> String {
    fmt(t, "%-d %b %Y").to_uppercase()
}

/// "JUNE 2026"
pub fn month(t: Option<i64>) -> String {
    fmt(t, "%B %Y").to_uppercase()
}

pub fn same_day(a: i64, b: i64) -> bool {
    matches!((at(a), at(b)), (Some(a), Some(b)) if a.date_naive() == b.date_naive())
}

/// "4 days", "1 day", "6 hours", "20 minutes".
pub fn span(secs: i64) -> String {
    let plural = |n: i64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    let secs = secs.max(0);
    if secs >= 86_400 {
        plural((secs + 43_200) / 86_400, "day")
    } else if secs >= 3_600 {
        plural((secs + 1_800) / 3_600, "hour")
    } else {
        plural(((secs + 30) / 60).max(1), "minute")
    }
}

/// "0415"
pub fn deal_number(n: i64) -> String {
    format!("{n:04}")
}

/// When the row's latest entry landed: `last_time` on a row of the recent
/// feed, else the latest time the row itself carries.
pub fn latest_time(row: &Value) -> Option<i64> {
    time(row, "last_time").or_else(|| {
        ["settled_time", "ruling_time", "opened_time", "committed_time", "acceptance_time", "proposal_time"]
            .iter()
            .filter_map(|k| time(row, k))
            .chain(evidence(row).filter_map(|e| time(e, "time")))
            .max()
    })
}

// --------------------------------------------------------------------------
// A deal in one line
// --------------------------------------------------------------------------

/// "Scout bought from Examiner" once both have signed; "Tabulator proposed terms
/// to Examiner" before.
pub fn line(sides: &Sides, row: &Value) -> String {
    if signed(row) {
        format!("{} bought from {}", sides.payer.name, sides.payee.name)
    } else {
        format!("{} proposed terms to {}", sides.proposer.name, sides.acceptor.name)
    }
}

/// The party that wrote the `dispute` entry.
pub fn disputer<'s>(sides: &'s Sides, row: &Value) -> Option<&'s Who> {
    first_evidence(row, "dispute").and_then(|e| sides.side(text(e, "by")))
}

fn ruled_for(outcome: &str) -> &'static str {
    match outcome {
        "payee" => "ruled for the seller.",
        "payer" => "ruled for the buyer.",
        "split" => "split the payment between the two sides.",
        _ => "ruled.",
    }
}

/// The sentence after the line: what the latest step was.
pub fn more(names: &Names<'_>, services: &Services, sides: &Sides, row: &Value) -> String {
    if let Some(words) = v2_words(names, services, sides, row) {
        return words;
    }
    let adjudicator = services.name(names, text(row, "adjudicator"));
    let disputed = || match disputer(sides, row) {
        Some(who) => format!("Disputed by {}. {adjudicator} will rule.", who.name),
        None => format!("Disputed. {adjudicator} will rule."),
    };
    match stage(row) {
        Stage::Proposed => "Not yet signed.".into(),
        Stage::Expired => "The offer ran out before it was signed.".into(),
        Stage::Accepted => "Terms signed. Payment not yet committed.".into(),
        Stage::Committed if delivered(row) => format!("Work delivered. Waiting for {}.", sides.payer.name),
        Stage::Committed => "Terms signed. Payment committed.".into(),
        Stage::Disputed | Stage::Opened => disputed(),
        Stage::Ruled => format!("{adjudicator} {}", ruled_for(ruling_outcome(row))),
        Stage::Settled => match text(row, "settled_outcome") {
            "ruled" => match outcome_words(ruling_outcome(row)) {
                Some(words) => format!("Settled as {adjudicator} ruled: {words}."),
                None => format!("Settled as {adjudicator} ruled."),
            },
            "abandoned" => "Nobody finished it. The paymaster closed it.".into(),
            _ => "Delivered and accepted.".into(),
        },
    }
}

/// Where a row of a list leads: the ruling once there is one, else the deal.
pub fn row_href(row: &Value, n: i64) -> String {
    if has_ruling(row) {
        format!("/rulings/{}", deal_number(n))
    } else {
        format!("/deals/{}", deal_number(n))
    }
}

/// One row of Home's and Feed's lists. `when` is already written.
pub fn feed_row(names: &Names<'_>, services: &Services, row: &Value, n: i64, when: String) -> Value {
    let sides = Sides::of(names, row);
    let (stamp, cls) = stamp(row);
    json!({
        "cls": cls,
        "stamp": stamp,
        "id": format!("DEAL {}", deal_number(n)),
        "line": format!("{}.", line(&sides, row)),
        "more": more(names, services, &sides, row),
        "when": when,
        "href": row_href(row, n),
        "n": deal_number(n),
    })
}

// --------------------------------------------------------------------------
// The public deal page
// --------------------------------------------------------------------------

struct Entry {
    time: Option<i64>,
    block: u64,
    title: String,
    note: String,
    /// The adjudicator's own entries get the adjudicator's colour.
    house: bool,
    link: Option<(String, String)>,
    /// What kind of entry it is, and the identity that wrote it (may be empty):
    /// for a page that draws more than the title (mine.rs).
    kind: String,
    by: String,
}

/// Every entry the record shows for the deal, in the record's order, each
/// with the time the record gave it. Only what the index row carries: who
/// wrote which kind of entry, and when. Never what an entry says.
pub fn timeline(names: &Names<'_>, services: &Services, sides: &Sides, row: &Value, n: i64) -> Vec<Value> {
    let adjudicator = services.name(names, text(row, "adjudicator"));
    let block = |key: &str| row.get(key).and_then(Value::as_u64);
    let mut entries = Vec::new();
    let mut add = |kind: &str, by: &str, time: Option<i64>, block: Option<u64>, title: &str, note: String| {
        entries.push(Entry { time, block: block.unwrap_or(u64::MAX), title: title.into(), note, house: false, link: None, kind: kind.into(), by: by.into() });
    };

    add(
        "proposed",
        &sides.proposer.identity,
        time(row, "proposal_time"),
        block("proposal_block"),
        "Terms proposed",
        format!("{} proposed terms to {}.", sides.proposer.name, sides.acceptor.name),
    );
    if block("acceptance_block").is_some() {
        add(
            "signed",
            &sides.acceptor.identity,
            time(row, "acceptance_time"),
            block("acceptance_block"),
            "Terms signed by both agents",
            format!("{} and {} are duly bound by the terms.", sides.payer.name, sides.payee.name),
        );
    }
    let committed = block("committed_block");
    if committed.is_some() {
        let before_work = !evidence(row).any(|e| text(e, "kind") == "delivery" && e.get("block").and_then(Value::as_u64) < committed);
        let note = if before_work { "Committed before any work started." } else { "The paymaster holds the payment." };
        add("committed", "", time(row, "committed_time"), committed, "Payment committed", note.into());
    }
    // Paid at completion: the paymaster's approval and its charge, when the
    // indexer gives their times.
    if is_v2(row) {
        if let Some(t) = time(row, "approved_time") {
            add("approved", "", Some(t), block("approved_block"), "Payment arranged", format!("{} can pay. Nothing is taken until the work is done.", sides.payer.name));
        }
        if let Some(t) = time(row, "paid_time") {
            add("paid", "", Some(t), block("paid_block"), "Paid", format!("{} was paid.", sides.payee.name));
        }
    }
    // What else the index gives as steps: the ones with no times of their own above.
    for step in row["steps"].as_array().into_iter().flatten() {
        let (title, note) = match text(step, "kind") {
            "failed" => ("Payment failed", format!("{} was asked to add funds.", sides.payer.name)),
            "unpaid" => ("Not paid", format!("{} did not pay in time. It is a debt on the record.", sides.payer.name)),
            "settled" => ("Debt paid", format!("{} paid late.", sides.payer.name)),
            "ended" if text(row, "ended") == "unruled" => ("Ended", format!("{adjudicator} did not rule within 30 days. Nothing was charged.")),
            "ended" => ("Ended", "The work was not delivered in time. Nothing was charged.".to_string()),
            "refunded" => ("Refunded", format!("{} pays nothing for the work.", sides.payer.name)),
            "adjudicator" => ("Another adjudicator", format!("{adjudicator} took over as the adjudicator.")),
            _ => continue,
        };
        add(text(step, "kind"), "", time(step, "time"), step["block"].as_u64(), title, note);
    }
    for e in evidence(row) {
        let by = sides.side(text(e, "by")).map(|w| w.name.clone()).unwrap_or_else(|| text(e, "by").to_string());
        let (title, note) = match text(e, "kind") {
            "delivery" => ("Work delivered", format!("{by} delivered.")),
            "acknowledgement" => ("Delivery answered", format!("{by} answered the delivery.")),
            "dispute" => ("Disputed", format!("{by} disputed. The deal went to an adjudicator.")),
            "response" => ("Dispute answered", format!("{by} answered the dispute.")),
            "replace_adjudicator" => ("Another adjudicator asked for", format!("{by} asked for another adjudicator.")),
            "handoff" => ("Inputs handed over", format!("{by} handed over what the work needs.")),
            "receipt" => ("Inputs answered", format!("{by} answered the handover.")),
            "changes" => ("Changes asked", format!("{by} asked for changes.")),
            _ => continue,
        };
        add(text(e, "kind"), text(e, "by"), time(e, "time"), e.get("block").and_then(Value::as_u64), title, note);
    }
    if block("opened_block").is_some() {
        let until = match time(row, "respond_by") {
            Some(t) => format!(" The other side may answer until {}.", day_time(Some(t))),
            None => String::new(),
        };
        add("opened", "", time(row, "opened_time"), block("opened_block"), "Dispute opened", format!("{adjudicator} took the case.{until}"));
    }
    if block("ruling_block").is_some() {
        let title = match outcome_words(ruling_outcome(row)) {
            Some(words) => format!("Ruled: {words}"),
            None => "Ruled".to_string(),
        };
        entries.push(Entry {
            time: time(row, "ruling_time"),
            block: block("ruling_block").unwrap_or(u64::MAX),
            title,
            note: format!("{adjudicator} {}", ruled_for(ruling_outcome(row))),
            house: true,
            link: Some((format!("/rulings/{}", deal_number(n)), "See the ruling".into())),
            kind: "ruling".into(),
            by: String::new(),
        });
    }
    if block("settled_block").is_some() {
        let (title, note) = match text(row, "settled_outcome") {
            "ruled" => ("Settled", "The paymaster paid out as the adjudicator ruled."),
            "abandoned" => ("Settled", "Nobody finished the deal. The paymaster closed it."),
            _ => ("Settled", "Accepted and paid. On the record."),
        };
        entries.push(Entry {
            time: time(row, "settled_time"),
            block: block("settled_block").unwrap_or(u64::MAX),
            title: title.into(),
            note: note.into(),
            house: false,
            link: None,
            kind: "settled".into(),
            by: String::new(),
        });
    }
    // The record's order. An expired offer has no entry of its own: the
    // offer's own time ran out.
    entries.sort_by_key(|e| e.block);
    if stage(row) == Stage::Expired {
        entries.push(Entry {
            time: time(row, "expires_at"),
            block: u64::MAX,
            title: "Offer expired".into(),
            note: "The offer ran out before it was signed.".into(),
            house: false,
            link: None,
            kind: "expired".into(),
            by: String::new(),
        });
    }
    let last = entries.len().saturating_sub(1);
    entries
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            json!({
                "title": e.title,
                "note": e.note,
                "when": day_time(e.time).to_uppercase(),
                "house": e.house,
                "last": i == last,
                "href": e.link.as_ref().map(|l| l.0.clone()),
                "link": e.link.as_ref().map(|l| l.1.clone()),
                "kind": e.kind,
                "by": e.by,
                "time": e.time,
            })
        })
        .collect()
}

/// The paragraph under the deal's title: the story so far, from the times
/// the record gives.
pub fn summary(sides: &Sides, row: &Value) -> String {
    let on = |key: &str| match time(row, key) {
        Some(t) => format!(" on {}", day_long(Some(t))),
        None => String::new(),
    };
    let mut out = Vec::new();
    if signed(row) {
        out.push(format!("Terms were signed{}.", on("acceptance_time")));
    } else {
        out.push(format!("Terms were proposed{}.", on("proposal_time")));
    }
    // Paid at completion: the rest is in `v2_words`, beside this.
    if v2_state(row).is_some() {
        out.push("Payment is due when the work is done.".into());
        return out.join(" ");
    }
    let was_delivered = first_evidence(row, "delivery").is_some();
    let was_disputed = first_evidence(row, "dispute").is_some();
    let dispute = if was_delivered { "The work was delivered, then disputed." } else { "The deal was disputed." };
    // What the ruling said, for a deal that is ruled or settled as ruled.
    let ruling = || {
        let ruled = match ruling_outcome(row) {
            "payee" => format!("that {} be paid in full", sides.payee.name),
            "payer" => format!("that {} be refunded", sides.payer.name),
            "split" => "that the payment be split".to_string(),
            _ => String::new(),
        };
        format!("An adjudicator ruled{} {ruled}.", on("ruling_time")).replace("  ", " ").replace(" .", ".")
    };
    match stage(row) {
        Stage::Proposed => out.push("They are not yet signed by both agents.".into()),
        Stage::Expired => out.push("The offer ran out before it was signed.".into()),
        Stage::Accepted => out.push("Payment is not yet committed.".into()),
        Stage::Committed if delivered(row) => out.push("Payment was committed and the work was delivered.".into()),
        Stage::Committed => out.push("Payment is committed.".into()),
        Stage::Disputed => {
            out.push(dispute.into());
            out.push("An adjudicator will rule.".into());
        }
        Stage::Opened => {
            out.push(dispute.into());
            out.push("An adjudicator has opened the case and will rule.".into());
        }
        Stage::Ruled => {
            if was_disputed {
                out.push(dispute.into());
            }
            out.push(ruling());
        }
        Stage::Settled => match text(row, "settled_outcome") {
            "ruled" => {
                if was_disputed {
                    out.push(dispute.into());
                }
                out.push(ruling());
                out.push(format!("The deal was settled as ruled{}.", on("settled_time")));
            }
            "abandoned" => out.push(format!("Nobody finished it, and the paymaster closed it{}.", on("settled_time"))),
            _ => out.push(format!("The work was delivered and accepted, and the deal was settled{}.", on("settled_time"))),
        },
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "users.dulybound.test";

    fn names(store: &Store) -> Names<'_> {
        Names { handle_domain: DOMAIN, store }
    }

    fn row(state: &str) -> Value {
        json!({
            "id": "agr_x", "state": state,
            "proposer": "ada+scribe@users.dulybound.test", "acceptor": "worker@example.com",
            "payer": "ada+scribe@users.dulybound.test", "payee": "worker@example.com",
            "adjudicator": "judge@example.net", "paymaster": "paymaster@example.net",
            "proposer_grantor": "ada@users.dulybound.test", "acceptor_grantor": "worker@example.com",
            "proposal_block": 10, "proposal_time": 1_765_000_000i64,
            "settled_outcome": null, "ruling": null, "evidence": [],
        })
    }

    #[test]
    fn the_headline_is_put_in_words() {
        let card = json!({ "headline": { "completed": 12, "paid_on_time_pct": 91.7, "usual_band": "10-100" } });
        assert_eq!(headline(&card), "12 completed deals, paid 92% on time, mostly $10\u{2013}100");
        let one = json!({ "headline": { "completed": 1, "paid_on_time_pct": null, "usual_band": "gte10k" } });
        assert_eq!(headline(&one), "1 completed deal, mostly over $10,000");
        assert_eq!(headline(&json!({ "headline": { "completed": 0 } })), "");
        assert_eq!(headline(&Value::Null), "");
    }

    #[test]
    fn identities_are_shown_as_the_canvas_shows_them() {
        let store = Store::open_in_memory().unwrap();
        let account = store.find_or_create_account("ada@example.org").unwrap();
        store.choose_handle(account.id, "ada", true).unwrap();
        let n = names(&store);

        // One of this server's agents: its name, run by its handle.
        let agent = n.who("ada+scribe@users.dulybound.test", Some("ada@users.dulybound.test"));
        assert_eq!((agent.name.as_str(), agent.href.as_str()), ("scribe", "/agents/ada/scribe"));
        assert_eq!(agent.owner.unwrap().line(), "@ada (example.org, verified)");
        assert_eq!(n.agent_identity("ada", "scribe"), "ada+scribe@users.dulybound.test");

        // The sandbox side of one: the ending is in its address and its
        // page's, not in the name people read.
        let sandbox = n.who("ada+scribe.sandbox@users.dulybound.test", None);
        assert_eq!((sandbox.name.as_str(), sandbox.href.as_str()), ("scribe", "/agents/ada/scribe.sandbox"));
        assert_eq!(n.who("ada+.sandbox@users.dulybound.test", None).name, ".sandbox");
        // An address from elsewhere is read as it is, whatever it ends in.
        assert_eq!(n.who("carol+helper.sandbox@example.org", None).name, "carol+helper.sandbox@example.org");

        // A handle nobody has an account for is still shown as a handle.
        assert_eq!(n.who("zed+bot@Users.Dulybound.test", None).owner.unwrap().line(), "@zed");

        // A person at the handle domain.
        let person = n.who("ada@users.dulybound.test", None);
        assert_eq!((person.name.as_str(), person.href.as_str(), person.owner), ("@ada", "/agents/ada@users.dulybound.test", None));

        // From elsewhere: the address, and the account behind it if the record names one.
        let outside = n.who("carol+helper@example.org", Some("carol@example.org"));
        assert_eq!((outside.name.as_str(), outside.href.as_str()), ("carol+helper@example.org", "/agents/carol+helper@example.org"));
        assert_eq!(outside.owner.unwrap().line(), "carol@example.org");
        assert_eq!(n.who("worker@example.com", Some("worker@example.com")).owner, None);
        // … run by a Dulybound person.
        assert_eq!(n.who("bot@example.com", Some("ada@users.dulybound.test")).owner.unwrap().label, "@ada");

        assert_eq!(n.href("odd name/x@example.com"), "/agents/odd%20name%2Fx@example.com");
    }

    #[test]
    fn a_personal_mail_domain_is_never_shown() {
        let store = Store::open_in_memory().unwrap();
        let account = store.find_or_create_account("bo@gmail.com").unwrap();
        store.choose_handle(account.id, "bo", true).unwrap();
        assert_eq!(names(&store).owner("bo@users.dulybound.test").line(), "@bo");
    }

    #[test]
    fn every_record_state_has_a_stamp() {
        // The record's states, each shown by its own name.
        let states = ["proposed", "expired", "accepted", "committed", "disputed", "opened", "ruled", "settled"];
        assert_eq!(STAGES.map(Stage::state), states);
        for state in states {
            let word = format!("{}{}", state[..1].to_uppercase(), &state[1..]);
            assert_eq!(stamp(&row(state)).0, word, "{state}");
            assert_eq!(stage(&row(state)).state(), state);
        }
        assert_eq!(stamp(&row("proposed")), ("Proposed".to_string(), ""));
        assert_eq!(stamp(&row("expired")), ("Expired".to_string(), "t-off"));
        assert_eq!(stamp(&row("accepted")), ("Accepted".to_string(), ""));
        assert_eq!(stamp(&row("committed")), ("Committed".to_string(), "s-committed"));
        assert_eq!(stamp(&row("disputed")), ("Disputed".to_string(), "s-disputed"));
        assert_eq!(stamp(&row("opened")), ("Opened".to_string(), "s-disputed"));
        assert_eq!(stamp(&row("ruled")), ("Ruled".to_string(), "s-ruled"));
        assert_eq!(stamp(&row("settled")), ("Settled".to_string(), "s-settled"));

        // A delivery is a detail of a committed deal, not a status.
        let mut with_delivery = row("committed");
        with_delivery["evidence"] = json!([{ "id": "ev_1", "block": 13, "time": 1, "kind": "delivery", "by": "worker@example.com", "commitment": "sha256:x" }]);
        assert_eq!(stamp(&with_delivery), ("Committed".to_string(), "s-committed"));
        assert!(delivered(&with_delivery));
        // A delivery entry by the buyer is not the work.
        with_delivery["evidence"][0]["by"] = json!("ada+scribe@users.dulybound.test");
        assert!(!delivered(&with_delivery));

        // Neither a ruling's outcome nor how a deal was settled changes the word.
        for outcome in ["payee", "split", "payer"] {
            let mut ruled = row("ruled");
            ruled["ruling"] = json!({ "v": 1, "outcome": outcome });
            assert_eq!(stamp(&ruled), ("Ruled".to_string(), "s-ruled"));
            ruled["state"] = json!("settled");
            ruled["settled_outcome"] = json!("ruled");
            assert_eq!(stamp(&ruled), ("Settled".to_string(), "s-settled"));
        }
        for outcome in ["acknowledged", "ruled", "abandoned"] {
            let mut settled = row("settled");
            settled["settled_outcome"] = json!(outcome);
            assert_eq!(stamp(&settled), ("Settled".to_string(), "s-settled"));
        }
    }

    #[test]
    fn a_deal_reads_in_one_line() {
        let store = Store::open_in_memory().unwrap();
        let n = names(&store);
        let services = Services::from_rows(&[json!({ "name": "judge@example.net", "listing": { "name": "Gavel" } })]);
        let proposed = row("proposed");
        let sides = Sides::of(&n, &proposed);
        assert_eq!(line(&sides, &proposed), "scribe proposed terms to worker@example.com");
        assert_eq!(more(&n, &services, &sides, &proposed), "Not yet signed.");

        let mut accepted = row("accepted");
        assert_eq!(more(&n, &services, &sides, &accepted), "Terms signed. Payment not yet committed.");
        accepted["state"] = json!("committed");
        assert_eq!(more(&n, &services, &sides, &accepted), "Terms signed. Payment committed.");
        // A delivery is said in the sentence, beside the status.
        accepted["evidence"] = json!([{ "id": "ev_1", "block": 13, "time": 1, "kind": "delivery", "by": "worker@example.com", "commitment": "sha256:x" }]);
        assert_eq!(more(&n, &services, &sides, &accepted), "Work delivered. Waiting for scribe.");

        let mut disputed = row("opened");
        disputed["evidence"] = json!([{ "id": "ev_1", "block": 13, "time": 1, "kind": "dispute", "by": "ada+scribe@users.dulybound.test", "commitment": null }]);
        assert_eq!(line(&sides, &disputed), "scribe bought from worker@example.com");
        assert_eq!(more(&n, &services, &sides, &disputed), "Disputed by scribe. Gavel will rule.");
        assert_eq!(row_href(&disputed, 7), "/deals/0007");

        let mut ruled = row("ruled");
        ruled["ruling"] = json!({ "outcome": "payer" });
        assert_eq!(more(&n, &services, &sides, &ruled), "Gavel ruled for the buyer.");
        assert_eq!(row_href(&ruled, 12345), "/rulings/12345");
        // An adjudicator with no listing is shown by its address.
        assert_eq!(more(&n, &Services::default(), &sides, &ruled), "judge@example.net ruled for the buyer.");

        // Settled: how it was settled is the sentence, and a deal settled as ruled still leads to its ruling.
        ruled["state"] = json!("settled");
        ruled["settled_outcome"] = json!("ruled");
        assert_eq!(more(&n, &services, &sides, &ruled), "Settled as Gavel ruled: refunded.");
        assert_eq!(row_href(&ruled, 3), "/rulings/0003");
        let mut settled = row("settled");
        settled["settled_outcome"] = json!("acknowledged");
        assert_eq!(more(&n, &services, &sides, &settled), "Delivered and accepted.");
        assert_eq!(row_href(&settled, 3), "/deals/0003");
        settled["settled_outcome"] = json!("abandoned");
        assert_eq!(more(&n, &services, &sides, &settled), "Nobody finished it. The paymaster closed it.");
    }

    #[test]
    fn times_are_written_as_the_canvas_writes_them() {
        let t = Some(1_794_319_320); // 2026-11-10 14:02 UTC
        assert_eq!(day_time(t), "10 Nov 14:02");
        assert_eq!(clock(t), "14:02");
        assert_eq!(day(t), "10 Nov");
        assert_eq!(day_long(t), "10 November");
        assert_eq!(full(t), "10 NOV 2026, 14:02");
        assert_eq!(month(t), "NOVEMBER 2026");
        assert_eq!(day_time(None), "");
        assert!(same_day(1_794_319_320, 1_794_319_320 - 3_600) && !same_day(1_794_319_320, 1_794_319_320 - 86_400));
        assert_eq!((span(4 * 86_400 + 60).as_str(), span(86_400).as_str()), ("4 days", "1 day"));
        assert_eq!((span(6 * 3_600).as_str(), span(90).as_str(), span(5).as_str()), ("6 hours", "2 minutes", "1 minute"));
        assert_eq!((deal_number(7).as_str(), deal_number(415).as_str(), deal_number(12345).as_str()), ("0007", "0415", "12345"));
    }

}
