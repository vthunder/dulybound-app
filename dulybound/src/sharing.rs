//! What a person's agents share about their deals, so the person can read
//! them here: the terms, what was delivered, what each side said in a
//! dispute, and a sealed ruling's reasons.
//!
//! The record holds only hashes of these (agreement-v1, "Optional: showing
//! the person their deals"). An agent sends them, and only if its person
//! lets Dulybound see them: a setting on the account, on unless the person
//! turned it off (Dan, 2026-12-12). Dulybound believes nothing it is sent:
//! each part is shown only when it hashes to the record, and only to the
//! people behind the two parties (Dan: both sides of a dispute are shown to
//! both).
//!
//! For agents, JSON, the agent signed in as itself (`money::agent_call`):
//!
//!   * `POST /api/deals/sharing { presentation }` → `{ ok, share }`
//!   * `POST /api/deals/share { presentation, agreement, terms?,
//!     deliveries?: [{ evidence, content }], statements?: [{ evidence,
//!     plain }], ruling? }` → `{ ok }`; `403
//!     sharing_off` when the person turned it off.
//!
//! What is sent is kept as sent and checked when a page shows it, against
//! the agreement row the indexer serves: `terms` against the proposal's
//! `commitment` (agreement-v1, "Terms"), a delivery's content against its
//! evidence entry's `commitment`, a sealed note's plaintext against the
//! entry's `note_commitment`, a ruling against `ruling_commitment`.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::indexer::{IndexError, Record};
use crate::money::{agent_call, Refusal};
use crate::record::text;
use crate::routes::{check_csrf, person, redirect, Shared};
use crate::store::{NewShare, Share, AGENT_CONNECTED};

const SHARES_PER_MINUTE: u32 = 60;
/// The most one call may carry: terms, a delivery or a ruling, each.
pub const MAX_PART_BYTES: usize = 256 * 1024;
const MAX_DELIVERIES: usize = 20;

// --------------------------------------------------------------------------
// Hashes, as agreement-v1 makes them
// --------------------------------------------------------------------------

/// JCS for the JSON agents produce: sorted keys, no white space, integral
/// floats as integers. (browserid-pay `crates/chain/src/terms.rs`.)
pub fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", serde_json::to_string(k).unwrap(), canonical(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        other => serde_json::to_string(other).unwrap(),
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn hash(v: &Value) -> String {
    sha256(canonical(v).as_bytes())
}

/// The money part's members: escrow's (v1) deadline, and paid at
/// completion's (agreement-v2) payment and schedule. A deal carries one set.
const MONEY_KEYS: [&str; 6] = ["price", "fees", "contribution", "latest_deadline_at", "payment", "schedule"];

/// The proposal's commitment over flat terms: `H({ money: H(money), rest:
/// H(rest) })`, the money part carrying `v` and the terms' `money_salt`.
pub fn commitment(terms: &Value) -> String {
    let mut money = Map::new();
    if let Some(v) = terms.get("v") {
        money.insert("v".into(), v.clone());
    }
    if let Some(s) = terms.get("money_salt") {
        money.insert("salt".into(), s.clone());
    }
    let mut rest = terms.as_object().cloned().unwrap_or_default();
    rest.remove("money_salt");
    for k in MONEY_KEYS {
        if let Some(v) = terms.get(k) {
            money.insert(k.into(), v.clone());
        }
        rest.remove(k);
    }
    hash(&json!({ "money": hash(&Value::Object(money)), "rest": hash(&Value::Object(rest)) }))
}

/// A delivery's commitment: over the content's bytes when it is a string,
/// over its canonical JSON otherwise (the SDK's `deliver`).
pub fn content_hash(content: &Value) -> String {
    match content {
        Value::String(s) => sha256(s.as_bytes()),
        other => hash(other),
    }
}

/// A sealed ruling's commitment, and a sealed note's: over the plaintext's
/// canonical JSON, the bytes that were sealed.
pub fn ruling_hash(plain: &Value) -> String {
    hash(plain)
}

// --------------------------------------------------------------------------
// What a page may show
// --------------------------------------------------------------------------

/// What the person's agents shared about one deal, as far as it matches the
/// record.
#[derive(Debug, Default)]
pub struct Opened {
    /// The terms, when they hash to the proposal's commitment.
    pub terms: Option<Value>,
    /// Evidence id → content, for the deliveries that hash to their entry.
    pub deliveries: HashMap<String, Value>,
    /// Evidence id → the note, for sealed notes whose plaintext hashes to
    /// their entry.
    pub statements: HashMap<String, String>,
    /// A sealed ruling's plaintext, when it hashes to the record's.
    pub ruling: Option<Value>,
    /// Something was sent that does not match the record (and is not shown).
    pub mismatch: bool,
    /// Something was sent that the record does not show yet.
    pub waiting: bool,
}

impl Opened {
    pub fn any(&self) -> bool {
        self.terms.is_some() || !self.deliveries.is_empty() || !self.statements.is_empty() || self.ruling.is_some()
    }
}

/// Check what was shared against the agreement row. Only shares from an
/// agent that is a party to it count.
pub fn open(row: &Value, parties: &[&str], agent_identity: impl Fn(i64) -> Option<String>, shares: &[Share]) -> Opened {
    let mut opened = Opened::default();
    let committed = row.get("commitment").and_then(Value::as_str);
    let evidence: HashMap<&str, &str> = crate::record::evidence(row)
        .filter_map(|e| Some((text(e, "id"), e.get("commitment").and_then(Value::as_str)?)))
        .collect();
    let noted: HashMap<&str, &str> = crate::record::evidence(row)
        .filter_map(|e| Some((text(e, "id"), e.get("note_commitment").and_then(Value::as_str)?)))
        .collect();
    let ruled = row.get("ruling_commitment").and_then(Value::as_str);
    for share in shares {
        match agent_identity(share.agent_id) {
            Some(identity) if parties.iter().any(|p| p.eq_ignore_ascii_case(&identity)) => {}
            _ => continue,
        }
        if let Some(terms) = &share.terms {
            match committed {
                Some(c) if commitment(terms) == c => opened.terms = Some(terms.clone()),
                Some(_) => opened.mismatch = true,
                None => opened.waiting = true,
            }
        }
        for (evidence_id, content) in share.deliveries.as_object().into_iter().flatten() {
            match evidence.get(evidence_id.as_str()) {
                Some(c) if content_hash(content) == *c => {
                    opened.deliveries.insert(evidence_id.clone(), content.clone());
                }
                Some(_) => opened.mismatch = true,
                None => opened.waiting = true,
            }
        }
        for (evidence_id, plain) in share.statements.as_object().into_iter().flatten() {
            match (noted.get(evidence_id.as_str()), plain.get("note").and_then(Value::as_str)) {
                (Some(c), Some(note)) if ruling_hash(plain) == *c => {
                    opened.statements.insert(evidence_id.clone(), note.to_string());
                }
                (Some(_), _) => opened.mismatch = true,
                (None, _) => opened.waiting = true,
            }
        }
        if let Some(plain) = &share.ruling {
            match ruled {
                Some(c) if ruling_hash(plain) == c => opened.ruling = Some(plain.clone()),
                Some(_) => opened.mismatch = true,
                None => opened.waiting = true,
            }
        }
    }
    opened
}

// --------------------------------------------------------------------------
// The agent's API
// --------------------------------------------------------------------------

fn no(status: StatusCode, reason: &'static str, fix: &'static str, detail: impl Into<String>) -> Response {
    Refusal::new(status, reason, fix, detail).response()
}

pub async fn api_sharing(State(st): State<Shared>, body: String) -> Response {
    match agent_call(&st, &body).await {
        Ok((agent, account, _)) => Json(json!({ "ok": true, "share": account.share_deals && agent.state == AGENT_CONNECTED })).into_response(),
        Err(refused) => refused,
    }
}

fn too_big(v: &Value) -> bool {
    v.to_string().len() > MAX_PART_BYTES
}

pub async fn api_share(State(st): State<Shared>, body: String) -> Response {
    let (agent, account, req) = match agent_call(&st, &body).await {
        Ok(called) => called,
        Err(refused) => return refused,
    };
    if agent.state != AGENT_CONNECTED {
        return no(StatusCode::FORBIDDEN, "not_connected", "nobody", "This agent is no longer connected here.");
    }
    if !account.share_deals {
        return no(StatusCode::FORBIDDEN, "sharing_off", "owner", "The owner does not let Dulybound see their deals. Send nothing.");
    }
    if !st.allow_api_call(&format!("share:{}", agent.id), SHARES_PER_MINUTE) {
        return no(StatusCode::TOO_MANY_REQUESTS, "slow_down", "later", "Too many calls. Wait a minute.");
    }
    let agreement = text(&req, "agreement");
    if !crate::money::is_agreement_id(agreement) {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "agreement is an agreement id (agr_…).");
    }
    let terms = req.get("terms").filter(|t| !t.is_null());
    if terms.is_some_and(|t| !t.is_object()) {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "terms is the full terms object.");
    }
    let ruling = req.get("ruling").filter(|r| !r.is_null());
    if ruling.is_some_and(|r| !r.is_object()) {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "ruling is the sealed ruling's plaintext, an object.");
    }
    let mut deliveries = Vec::new();
    for d in req.get("deliveries").and_then(Value::as_array).into_iter().flatten() {
        let evidence = text(d, "evidence");
        let content = d.get("content").filter(|c| !c.is_null());
        match content {
            Some(content) if evidence.starts_with("ev_") && evidence.len() <= 64 => deliveries.push((evidence.to_string(), content.clone())),
            _ => return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "each delivery is { evidence: \"ev_…\", content }."),
        }
    }
    let mut statements = Vec::new();
    for d in req.get("statements").and_then(Value::as_array).into_iter().flatten() {
        let evidence = text(d, "evidence");
        match d.get("plain").filter(|p| p.get("note").is_some_and(Value::is_string)) {
            Some(plain) if evidence.starts_with("ev_") && evidence.len() <= 64 => statements.push((evidence.to_string(), plain.clone())),
            _ => return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "each statement is { evidence: \"ev_…\", plain: { note, salt } }."),
        }
    }
    if deliveries.len() > MAX_DELIVERIES || statements.len() > MAX_DELIVERIES {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", format!("At most {MAX_DELIVERIES} deliveries and {MAX_DELIVERIES} statements a call."));
    }
    if terms.is_some_and(too_big) || ruling.is_some_and(too_big) || deliveries.iter().chain(&statements).any(|(_, c)| too_big(c)) {
        return no(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "agent", format!("Each part is at most {} KiB.", MAX_PART_BYTES / 1024));
    }
    if terms.is_none() && ruling.is_none() && deliveries.is_empty() && statements.is_empty() {
        return no(StatusCode::BAD_REQUEST, "bad_request", "agent", "Nothing to share: send terms, deliveries, statements or ruling.");
    }
    // A party only. If the record does not show the agreement yet, it is kept
    // and checked when it is shown.
    match Record(st.indexer.as_ref()).agreement(agreement).await {
        Ok(row) => {
            let parties = [text(&row, "proposer"), text(&row, "acceptor")];
            if !parties.iter().any(|p| p.eq_ignore_ascii_case(&agent.identity)) {
                return no(StatusCode::FORBIDDEN, "not_a_party", "agent", "This agent is not a party to that agreement.");
            }
        }
        Err(IndexError::NotFound | IndexError::Rejected | IndexError::Unavailable(_)) => {}
    }
    let share = NewShare { agent_id: agent.id, account_id: account.id, agreement_id: agreement, terms, deliveries: &deliveries, statements: &statements, ruling, now: st.now() };
    match st.store.add_share(&share) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /settings/sharing   (form: csrf, share)
// --------------------------------------------------------------------------
pub async fn save_setting(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, "/settings") {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    match st.store.set_share_deals(session.account.id, form.contains_key("share")) {
        Ok(()) => redirect("/settings"),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pinned against browserid-pay (`crates/chain/src/terms.rs` and the JS
    /// SDK assert the same value for the same terms).
    #[test]
    fn the_commitment_matches_the_record() {
        let terms = json!({ "v": 1, "salt": "r", "money_salt": "m", "title": "ten summaries",
            "obligations": [{ "by": "b@y", "what": "deliver", "deadline_at": 9 }],
            "price": { "amount": "50.00", "currency": "USD" },
            "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
            "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.5 },
            "latest_deadline_at": 9, "evidence": "ten files" });
        assert_eq!(commitment(&terms), "sha256:c90be32819b44614aac34c9df141bb8c68dbc1fbaf38225de01f570c64aa96a3");
    }

    #[test]
    fn a_delivery_hashes_as_the_sdk_hashes_it() {
        // sha256("ten summaries")
        assert_eq!(content_hash(&json!("ten summaries")), sha256(b"ten summaries"));
        assert_eq!(content_hash(&json!({ "b": 1, "a": [1.0, "x"] })), sha256(br#"{"a":[1,"x"],"b":1}"#));
    }
}
