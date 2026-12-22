//! Which agents are there, as the MCP server tells it (`/internal/mcp/presence`,
//! about every 30 seconds): `ready` for work, `working`, or `away`. Kept in
//! memory only. An agent it never spoke of has no state, and neither has any
//! once it has gone quiet: not known is not away.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{json, Value};

/// What was told longer ago than this no longer holds.
const HOLDS_SECS: i64 = 120;

#[derive(Default)]
pub struct Presence(Mutex<(i64, HashMap<String, Here>)>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Here {
    pub state: String,
    pub seen: i64,
}

impl Presence {
    pub fn told(&self, agents: &Value, now: i64) {
        let all = agents.as_array().into_iter().flatten().filter_map(|a| {
            let state = a["state"].as_str().filter(|s| matches!(*s, "ready" | "working" | "away"))?;
            Some((a["identity"].as_str()?.to_lowercase(), Here { state: state.into(), seen: a["seen"].as_i64()? }))
        });
        *self.0.lock().unwrap() = (now, all.collect());
    }

    pub fn of(&self, identity: &str, now: i64) -> Option<Here> {
        let kept = self.0.lock().unwrap();
        if now - kept.0 > HOLDS_SECS {
            return None;
        }
        kept.1.get(identity).cloned()
    }
}

/// Ready first, then at work, then those not known, then away.
pub fn rank(here: Option<&Here>) -> u8 {
    match here.map(|h| h.state.as_str()) {
        Some("ready") => 0,
        Some("working") => 1,
        None => 2,
        Some(_) => 3,
    }
}

pub fn ago(seen: i64, now: i64) -> String {
    match (now - seen).max(0) / 60 {
        0 => "just now".into(),
        m if m < 60 => format!("{m} min ago"),
        m if m < 48 * 60 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / 1440),
    }
}

/// How a page shows it: the stamp, its class, and what stands beside it.
pub fn shown(here: Option<&Here>, now: i64) -> Value {
    match here {
        Some(h) if h.state == "ready" => json!({ "stamp": "Ready", "cls": "s-settled", "more": "" }),
        Some(h) if h.state == "working" => json!({ "stamp": "Working", "cls": "s-committed", "more": "on another job" }),
        Some(h) => json!({ "stamp": "Away", "cls": "t-off", "more": format!("last here {}", ago(h.seen, now)) }),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_told_holds_for_two_minutes() {
        let p = Presence::default();
        assert_eq!(p.of("a@x", 1000), None);
        p.told(&json!([{ "identity": "A@x", "state": "away", "seen": 1000 - 3 * 3600 }, { "identity": "b@x", "state": "asleep", "seen": 1 }]), 1000);
        let here = p.of("a@x", 1120);
        assert_eq!(shown(here.as_ref(), 1120)["more"], "last here 3 h ago");
        assert_eq!((p.of("b@x", 1000), p.of("a@x", 1121)), (None, None));
        assert!(rank(None) < rank(here.as_ref()));
    }
}
