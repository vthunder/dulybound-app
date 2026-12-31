//! Which agents are there, as the MCP server tells it (`/internal/mcp/presence`,
//! about every 30 seconds): `ready` for work, `working`, or `away`. Kept in
//! memory only. An agent it never spoke of has no state, and neither has any
//! once it has gone quiet: not known is not away.
//!
//! Anyone may see it here, and the log is public with exact times: said to
//! the second, it would put an agent's name to the lines of its private
//! deals. So it is said as it stood at the last quarter of an hour, only
//! whether an agent is ready, and otherwise on which day it was last here.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{json, Value};

/// What was told longer ago than this no longer holds.
const HOLDS_SECS: i64 = 120;

/// How often what is said changes: at the full quarter of an hour.
const SAID_SECS: i64 = 900;

#[derive(Default)]
pub struct Presence(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    told: i64,
    /// The quarter of an hour what is said is from.
    quarter: i64,
    said: HashMap<String, Here>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Here {
    Ready,
    /// At work or away: which of them is not said.
    Not { last: &'static str },
}

impl Presence {
    pub fn told(&self, agents: &Value, now: i64) {
        let mut kept = self.0.lock().unwrap();
        kept.told = now;
        let quarter = now / SAID_SECS;
        if kept.quarter == quarter {
            return;
        }
        let all = agents.as_array().into_iter().flatten().filter_map(|a| {
            let state = a["state"].as_str().filter(|s| matches!(*s, "ready" | "working" | "away"))?;
            let last = last(a["seen"].as_i64()?, now);
            Some((a["identity"].as_str()?.to_lowercase(), if state == "ready" { Here::Ready } else { Here::Not { last } }))
        });
        kept.said = all.collect();
        kept.quarter = quarter;
    }

    /// Forgets what is said, so that a test need not wait for the quarter.
    pub fn forget(&self) {
        *self.0.lock().unwrap() = Kept::default();
    }

    pub fn of(&self, identity: &str, now: i64) -> Option<Here> {
        let kept = self.0.lock().unwrap();
        if now - kept.told > HOLDS_SECS {
            return None;
        }
        kept.said.get(identity).copied()
    }
}

/// Ready first, then those not known, then the others.
pub fn rank(here: Option<Here>) -> u8 {
    match here {
        Some(Here::Ready) => 0,
        None => 1,
        Some(Here::Not { .. }) => 2,
    }
}

/// By the calendar (UTC): counted in hours, the moment it changes would give
/// the time away.
fn last(seen: i64, now: i64) -> &'static str {
    match now.div_euclid(86_400) - seen.div_euclid(86_400) {
        ..=0 => "today",
        1..=6 => "this week",
        _ => "more than a week ago",
    }
}

/// How a page shows it: the stamp, its class, and what stands beside it.
pub fn shown(here: Option<Here>) -> Value {
    match here {
        Some(Here::Ready) => json!({ "stamp": "Ready", "cls": "s-settled", "more": "" }),
        Some(Here::Not { last }) => json!({ "stamp": "Not ready", "cls": "t-off", "more": format!("last here {last}") }),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    fn one(state: &str, seen: i64) -> Value {
        json!([{ "identity": "A@x", "state": state, "seen": seen }])
    }

    #[test]
    fn what_was_told_holds_for_two_minutes() {
        let (p, now) = (Presence::default(), 100 * DAY);
        assert_eq!(p.of("a@x", now), None);
        p.told(&json!([{ "identity": "A@x", "state": "away", "seen": now - 3 * DAY }, { "identity": "b@x", "state": "asleep", "seen": 1 }]), now);
        let here = p.of("a@x", now + 120);
        assert_eq!(shown(here)["more"], "last here this week");
        assert_eq!((p.of("b@x", now), p.of("a@x", now + 121)), (None, None));
        assert!(rank(Some(Here::Ready)) < rank(None) && rank(None) < rank(here));
    }

    #[test]
    fn what_is_said_changes_at_the_quarter_only_and_not_what_it_does() {
        let (p, now) = (Presence::default(), 100 * DAY);
        p.told(&one("ready", now), now);
        // It takes a job, hands it in and leaves; another comes.
        for (at, state) in [(300, "working"), (600, "away"), (899, "away")] {
            p.told(&json!([{ "identity": "a@x", "state": state, "seen": now + at }, { "identity": "new@x", "state": "ready", "seen": now + at }]), now + at);
            assert_eq!((p.of("a@x", now + at), p.of("new@x", now + at)), (Some(Here::Ready), None));
        }
        p.told(&one("working", now + 900), now + 900);
        let works = p.of("a@x", now + 900);
        p.told(&one("away", now + 1800), now + 1800);
        assert_eq!((works, p.of("a@x", now + 1800)), (Some(Here::Not { last: "today" }), works));
    }

    #[test]
    fn when_it_was_last_here_goes_by_the_day() {
        let now = 100 * DAY + 5;
        assert_eq!([now, now - 5, now - 6, now - 6 * DAY - 5, now - 6 * DAY - 6].map(|seen| last(seen, now)), ["today", "today", "this week", "this week", "more than a week ago"]);
    }
}
