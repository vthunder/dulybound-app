//! Money as people type it, and an agent's limits.
//!
//! Limits are Dulybound's own account state (managed-agents design, "Who
//! enforces limits"): they are kept in `agents.limits`, as JSON with amounts
//! in cents, enforced by Dulybound when an agent asks to commit (stage 4),
//! and never written to the record, a grant or an agent record.
//!
//! | kind | key | on the canvas |
//! |---|---|---|
//! | hiring | `budget` | Budget, per month |
//! | hiring | `single_deal` | Largest single deal |
//! | hiring | `min_rating` | May deal with agents rated N or higher |
//! | selling | `max_job` | May accept jobs up to |
//! | selling | `min_rating` | From buyers rated N or higher |
//! | selling | `refuse_open_debt` | No buyers with an unpaid debt (1, the default, or 0) |
//! | both | `held` | Default payment: 0 at completion, 1 a card hold |
//! | both | `deliver_hours`, `review_hours` | Default time to deliver, and to review each delivery |
//! | both | `max_revisions` | Default rounds of changes the buyer may ask for |
//!
//! The last four are not limits: they are the terms the agent proposes by
//! default (agreement-v2 `payment` and `schedule`), returned by `check`.
//! Missing (an agent connected before they existed) means the default.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

pub const HIRING: &str = "hiring";
pub const SELLING: &str = "selling";

/// The most a limit or a ceiling may be: a guard against a slip of the hand.
const MAX_CENTS: u64 = 100_000_000_00;

pub fn kind_ok(kind: &str) -> bool {
    kind == HIRING || kind == SELLING
}

/// An amount as typed (`$1,000.00`, `1000`, `500.5`) in cents. At most two
/// decimal places; nothing negative.
pub fn parse_money(typed: &str) -> Option<u64> {
    let t: String = typed.trim().trim_start_matches('$').chars().filter(|c| *c != ',' && !c.is_whitespace()).collect();
    let cents = browserid_core::device::parse_money_minor(&t)?;
    (cents <= MAX_CENTS).then_some(cents)
}

/// `$1,000.00`
pub fn dollars(cents: u64) -> String {
    let whole = (cents / 100).to_string();
    let mut grouped = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("${grouped}.{:02}", cents % 100)
}

/// `1000.00`: the amount as a grant's `cap` carries it.
pub fn decimal(cents: u64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// What a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Cents.
    Money,
    /// 0 to 100.
    Rating,
    /// Whole hours, 1 to 720.
    Hours,
    /// Rounds of changes, 0 to 10.
    Count,
    /// 0 or 1.
    Flag,
}

#[derive(Clone, Copy)]
pub struct Field {
    pub key: &'static str,
    pub unit: Unit,
    /// Whether the kind of agent cannot do without it.
    pub required: bool,
    /// The value when it is not given.
    pub default: u64,
}

impl Field {
    pub fn money(&self) -> bool {
        self.unit == Unit::Money
    }
}

/// Defaults for the deal terms an agent proposes (agreement-v2): 6 hours
/// to deliver, 6 to review, 2 rounds of changes when paid at completion, 1
/// on a card hold (a hold runs out; fewer rounds keep the deal inside it).
pub const DELIVER_HOURS: u64 = 6;
pub const REVIEW_HOURS: u64 = 6;
pub const REVISIONS_ON_COMPLETION: u64 = 2;
pub const REVISIONS_HELD: u64 = 1;
const MAX_HOURS: u64 = 720;
const MAX_REVISIONS: u64 = 10;

const TERMS: [Field; 4] = [
    Field { key: "held", unit: Unit::Flag, required: false, default: 0 },
    Field { key: "deliver_hours", unit: Unit::Hours, required: false, default: DELIVER_HOURS },
    Field { key: "review_hours", unit: Unit::Hours, required: false, default: REVIEW_HOURS },
    Field { key: "max_revisions", unit: Unit::Count, required: false, default: REVISIONS_ON_COMPLETION },
];

pub fn fields(kind: &str) -> &'static [Field] {
    const SELLING_FIELDS: [Field; 7] = [
        Field { key: "max_job", unit: Unit::Money, required: true, default: 0 },
        Field { key: "min_rating", unit: Unit::Rating, required: false, default: 0 },
        Field { key: "refuse_open_debt", unit: Unit::Flag, required: false, default: 1 },
        TERMS[0], TERMS[1], TERMS[2], TERMS[3],
    ];
    const HIRING_FIELDS: [Field; 7] = [
        Field { key: "budget", unit: Unit::Money, required: true, default: 0 },
        Field { key: "single_deal", unit: Unit::Money, required: true, default: 0 },
        Field { key: "min_rating", unit: Unit::Rating, required: false, default: 0 },
        TERMS[0], TERMS[1], TERMS[2], TERMS[3],
    ];
    match kind {
        SELLING => &SELLING_FIELDS,
        HIRING => &HIRING_FIELDS,
        _ => &AGENT_FIELDS,
    }
}

/// An agent's own limits: any agent may buy and sell, so it has both sets.
/// None is required. No budget or largest single deal means it asks its
/// person before every deal it pays for; no largest job means any job.
pub const AGENT: &str = "agent";
const AGENT_FIELDS: [Field; 9] = [
    Field { key: "budget", unit: Unit::Money, required: false, default: 0 },
    Field { key: "single_deal", unit: Unit::Money, required: false, default: 0 },
    Field { key: "max_job", unit: Unit::Money, required: false, default: 0 },
    Field { key: "min_rating", unit: Unit::Rating, required: false, default: 0 },
    Field { key: "refuse_open_debt", unit: Unit::Flag, required: false, default: 1 },
    TERMS[0], TERMS[1], TERMS[2], TERMS[3],
];

fn label(key: &str) -> &'static str {
    match key {
        "budget" => "budget",
        "single_deal" => "largest single deal",
        "max_job" => "largest job",
        "deliver_hours" => "time to deliver",
        "review_hours" => "time to review",
        "max_revisions" => "rounds of changes",
        "held" => "way of paying",
        "refuse_open_debt" => "rule on buyers with an unpaid debt",
        _ => "rating",
    }
}

fn parse_rating(typed: &str) -> Option<u64> {
    typed.trim().parse::<u64>().ok().filter(|n| *n <= 100)
}

fn parse_flag(typed: &str) -> Option<u64> {
    match typed.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "held" => Some(1),
        "0" | "false" | "no" | "off" | "on_completion" => Some(0),
        _ => None,
    }
}

/// One value, from the connect call's JSON (a string or a number) or from a form.
fn parse_field(field: &Field, raw: &str) -> Result<u64, String> {
    let whole = |max: u64, min: u64| raw.trim().parse::<u64>().ok().filter(|n| (min..=max).contains(n));
    let (value, bad) = match field.unit {
        Unit::Money => (parse_money(raw).filter(|c| *c > 0 || !field.required), format!("The {} is an amount in dollars, like $200.00.", label(field.key))),
        Unit::Rating => (parse_rating(raw), "A rating is a number from 0 to 100.".to_string()),
        Unit::Hours => (whole(MAX_HOURS, 1), format!("The {} is a number of hours, from 1 to {MAX_HOURS}.", label(field.key))),
        Unit::Count => (whole(MAX_REVISIONS, 0), format!("The rounds of changes are a number from 0 to {MAX_REVISIONS}.")),
        Unit::Flag => (parse_flag(raw), format!("The {} is yes or no.", label(field.key))),
    };
    value.ok_or(bad)
}

fn limits_from(kind: &str, value_of: impl Fn(&str) -> Option<String>) -> Result<Value, String> {
    let mut limits = Map::new();
    for field in fields(kind) {
        let raw = value_of(field.key).filter(|v| !v.trim().is_empty());
        let value = match raw {
            Some(raw) => parse_field(field, &raw)?,
            None if field.required => return Err(format!("Set the {}.", label(field.key))),
            // The rounds of changes follow the way of paying.
            None if field.key == "max_revisions" => revisions_default(limits.get("held").and_then(Value::as_u64) == Some(1)),
            None => field.default,
        };
        limits.insert(field.key.to_string(), json!(value));
    }
    Ok(Value::Object(limits))
}

fn revisions_default(held: bool) -> u64 {
    if held {
        REVISIONS_HELD
    } else {
        REVISIONS_ON_COMPLETION
    }
}

/// The limits an agent asks for in `POST /api/connect`: amounts as decimal
/// strings (`"500.00"`), a rating as a number. Unknown keys are refused, so
/// an agent learns at once that a limit it asked for does not exist.
pub fn from_wants(kind: &str, wants: &Value) -> Result<Value, String> {
    let empty = Map::new();
    let object = match wants {
        Value::Null => &empty,
        Value::Object(o) => o,
        _ => return Err("wants must be an object".into()),
    };
    if let Some(unknown) = object.keys().find(|k| !fields(kind).iter().any(|f| f.key == k.as_str())) {
        let known: Vec<&str> = fields(kind).iter().map(|f| f.key).collect();
        return Err(format!("a {kind} agent cannot ask for '{unknown}' (it can ask for: {})", known.join(", ")));
    }
    limits_from(kind, |key| match object.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

/// The limits a person typed on the request screen or in "Change limits".
pub fn from_form(kind: &str, form: &HashMap<String, String>) -> Result<Value, String> {
    limits_from(kind, |key| form.get(key).cloned())
}

/// A limit, or its default when the agent's limits do not name it.
pub fn get(limits: &Value, key: &str) -> u64 {
    if let Some(v) = limits.get(key).and_then(Value::as_u64) {
        return v;
    }
    match key {
        "max_revisions" => revisions_default(get(limits, "held") == 1),
        _ => [HIRING, SELLING].iter().flat_map(|k| fields(k)).find(|f| f.key == key).map(|f| f.default).unwrap_or(0),
    }
}

/// The terms an agent proposes by default, as agreement-v2 writes them:
/// `{ payment, schedule: { deliver_secs, review_secs, max_revisions } }`.
pub fn default_terms(limits: &Value) -> Value {
    json!({
        "payment": if get(limits, "held") == 1 { "held" } else { "on_completion" },
        "schedule": {
            "deliver_secs": get(limits, "deliver_hours") * 3600,
            "review_secs": get(limits, "review_hours") * 3600,
            "max_revisions": get(limits, "max_revisions"),
        },
    })
}

/// A limit as its form field shows it: `$500.00`, or `80`.
pub fn shown(limits: &Value, field: &Field) -> String {
    match field.unit {
        Unit::Money => dollars(get(limits, field.key)),
        _ => get(limits, field.key).to_string(),
    }
}

/// The template's values for one set of limits: each key as shown.
pub fn shown_all(kind: &str, limits: &Value) -> Value {
    Value::Object(fields(kind).iter().map(|f| (f.key.to_string(), json!(shown(limits, f)))).collect())
}

/// "Budget $500.00 per month, largest single deal $200.00, agents rated 80
/// or higher." (the history's line for a connection).
pub fn describe(kind: &str, limits: &Value) -> String {
    let rating = get(limits, "min_rating");
    let buying = if get(limits, "single_deal") == 0 {
        "Asks you before every deal.".to_string()
    } else {
        format!(
            "Budget {} per month, largest single deal {}, agents rated {rating} or higher.",
            dollars(get(limits, "budget")),
            dollars(get(limits, "single_deal")),
        )
    };
    match (kind, get(limits, "max_job")) {
        (SELLING, job) => format!("Jobs up to {}, from buyers rated {rating} or higher.", dollars(job)),
        (AGENT, job) if job > 0 => format!("{buying} Sells jobs up to {}.", dollars(job)),
        _ => buying,
    }
}

/// One limit changing.
pub struct Change {
    pub key: &'static str,
    pub from: u64,
    pub to: u64,
    /// The change lets the agent do more: a larger amount, or a lower rating
    /// asked of the other side. Such a change is confirmed before it applies.
    pub raises: bool,
    /// The history's line: "Budget raised from $500.00 to $750.00".
    pub line: String,
    /// For the confirmation: "raise {its} budget from $500.00 to $750.00".
    pub phrase: String,
}

/// What differs between two sets of limits, in the order of the fields.
pub fn changes(kind: &str, old: &Value, new: &Value) -> Vec<Change> {
    fields(kind)
        .iter()
        .filter_map(|field| {
            let (from, to) = (get(old, field.key), get(new, field.key));
            if from == to {
                return None;
            }
            let name = label(field.key);
            let hours = |n: u64| if n == 1 { "1 hour".to_string() } else { format!("{n} hours") };
            let (raises, line, phrase) = match field.unit {
                // No largest job means any job.
                Unit::Money if field.key == "max_job" && to == 0 => (true, format!("Largest job: no limit, was {}", dollars(from)), "let {it} take jobs of any size".to_string()),
                Unit::Money if field.key == "max_job" && from == 0 => (false, format!("Largest job set to {}", dollars(to)), format!("set {{its}} largest job to {}", dollars(to))),
                Unit::Money => {
                    let (verb, done) = if to > from { ("raise", "raised") } else { ("lower", "lowered") };
                    let mut line = format!("{name} {done} from {} to {}", dollars(from), dollars(to));
                    line[..1].make_ascii_uppercase();
                    (to > from, line, format!("{verb} {{its}} {name} from {} to {}", dollars(from), dollars(to)))
                }
                Unit::Rating => {
                    let who = if kind == SELLING { "buyers" } else { "agents" };
                    (
                        to < from,
                        format!("May deal with {who} rated {to} or higher, was {from} or higher"),
                        format!("let {{it}} deal with {who} rated {to} or higher, where it was {from} or higher"),
                    )
                }
                // Letting the agent work for buyers with a debt lets it do more.
                Unit::Flag if field.key == "refuse_open_debt" => match to {
                    0 => (true, "Works for buyers with an unpaid debt".into(), "let {it} work for buyers with an unpaid debt".into()),
                    _ => (false, "Refuses buyers with an unpaid debt".into(), "make {it} refuse buyers with an unpaid debt".into()),
                },
                // The rest are only the terms it proposes by default.
                Unit::Flag => {
                    let way = if to == 1 { "a card hold" } else { "paying when the work is done" };
                    (false, format!("Proposes {way} by default"), format!("make {{it}} propose {way} by default"))
                }
                Unit::Hours => {
                    let line = format!("Default {name} changed from {} to {}", hours(from), hours(to));
                    (false, line.clone(), line.to_lowercase())
                }
                Unit::Count => {
                    let line = format!("Default rounds of changes changed from {from} to {to}");
                    (false, line.clone(), line.to_lowercase())
                }
            };
            Some(Change { key: field.key, from, to, raises, line, phrase })
        })
        .collect()
}

/// "Raise Scout's budget from $500.00 to $750.00, and raise its largest
/// single deal from $200.00 to $400.00."
pub fn sentence(display: &str, changes: &[&Change]) -> String {
    let mut out = String::new();
    for (i, change) in changes.iter().enumerate() {
        let (its, it) = if i == 0 { (format!("{display}\u{2019}s"), display.to_string()) } else { ("its".into(), "it".into()) };
        let phrase = change.phrase.replace("{its}", &its).replace("{it}", &it);
        out.push_str(match i {
            0 => "",
            _ if i + 1 == changes.len() => ", and ",
            _ => ", ",
        });
        out.push_str(&phrase);
    }
    out[..1].make_ascii_uppercase();
    out.push('.');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_as_typed() {
        assert_eq!(parse_money("$1,000.00"), Some(100_000));
        assert_eq!(parse_money(" 500 "), Some(50_000));
        assert_eq!(parse_money("500.5"), Some(50_050));
        assert_eq!(parse_money("$0.07"), Some(7));
        for bad in ["", "$", "-5", "1.234", "ten", "1e3", "$1,000,000,000,000"] {
            assert_eq!(parse_money(bad), None, "{bad:?}");
        }
        assert_eq!(dollars(100_000), "$1,000.00");
        assert_eq!(dollars(7), "$0.07");
        assert_eq!(dollars(123_456_789), "$1,234,567.89");
        assert_eq!(decimal(100_000), "1000.00");
    }

    #[test]
    fn what_an_agent_may_ask_for() {
        let hiring = from_wants(HIRING, &json!({ "budget": "500.00", "single_deal": 200, "min_rating": 80 })).unwrap();
        let terms = json!({ "held": 0, "deliver_hours": 6, "review_hours": 6, "max_revisions": 2 });
        let with_terms = |mut v: Value| {
            v.as_object_mut().unwrap().extend(terms.as_object().unwrap().clone());
            v
        };
        assert_eq!(hiring, with_terms(json!({ "budget": 50_000, "single_deal": 20_000, "min_rating": 80 })));
        assert_eq!(from_wants(SELLING, &json!({ "max_job": "400" })).unwrap(), with_terms(json!({ "max_job": 40_000, "min_rating": 0, "refuse_open_debt": 1 })));
        // A card hold has one round of changes by default.
        let held = from_wants(SELLING, &json!({ "max_job": "400", "held": "1", "refuse_open_debt": "0" })).unwrap();
        assert_eq!((held["max_revisions"].as_u64(), held["refuse_open_debt"].as_u64()), (Some(1), Some(0)));
        assert_eq!(default_terms(&held), json!({ "payment": "held", "schedule": { "deliver_secs": 21_600, "review_secs": 21_600, "max_revisions": 1 } }));
        // An agent connected before the terms existed gets the defaults.
        assert_eq!(default_terms(&json!({ "budget": 1 }))["schedule"]["max_revisions"], 2);
        assert_eq!(get(&json!({ "max_job": 1 }), "refuse_open_debt"), 1);
        assert!(from_wants(HIRING, &json!({ "budget": "5", "single_deal": "1", "deliver_hours": 0 })).is_err());
        assert!(from_wants(HIRING, &json!({ "budget": "5", "single_deal": "1", "max_revisions": 11 })).is_err());
        assert!(from_wants(HIRING, &json!({ "budget": "500.00" })).unwrap_err().contains("largest single deal"));
        assert!(from_wants(HIRING, &json!({ "budget": "0", "single_deal": "1" })).is_err());
        assert!(from_wants(HIRING, &json!({ "budget": "5", "single_deal": "1", "min_rating": 101 })).is_err());
        assert!(from_wants(SELLING, &json!({ "max_job": "5", "budget": "1" })).unwrap_err().contains("cannot ask for 'budget'"));
        assert!(from_wants(HIRING, &json!("everything")).is_err());
        assert_eq!(describe(HIRING, &hiring), "Budget $500.00 per month, largest single deal $200.00, agents rated 80 or higher.");
    }

    #[test]
    fn raising_and_lowering() {
        let old = json!({ "budget": 50_000, "single_deal": 40_000, "min_rating": 80 });
        let new = json!({ "budget": 75_000, "single_deal": 30_000, "min_rating": 70 });
        let all = changes(HIRING, &old, &new);
        let got: Vec<_> = all.iter().map(|c| (c.key, c.raises, c.line.as_str())).collect();
        assert_eq!(
            got,
            [
                ("budget", true, "Budget raised from $500.00 to $750.00"),
                ("single_deal", false, "Largest single deal lowered from $400.00 to $300.00"),
                ("min_rating", true, "May deal with agents rated 70 or higher, was 80 or higher"),
            ]
        );
        let raises: Vec<&Change> = all.iter().filter(|c| c.raises).collect();
        assert_eq!(
            sentence("Scout", &raises),
            "Raise Scout\u{2019}s budget from $500.00 to $750.00, and let it deal with agents rated 70 or higher, where it was 80 or higher."
        );
        assert!(changes(HIRING, &old, &old).is_empty());
        // Letting a selling agent work for buyers with a debt is a raise.
        let seller = json!({ "max_job": 100, "min_rating": 0 });
        let lets = changes(SELLING, &seller, &json!({ "max_job": 100, "min_rating": 0, "refuse_open_debt": 0, "deliver_hours": 12 }));
        let got: Vec<_> = lets.iter().map(|c| (c.key, c.raises, c.line.as_str())).collect();
        assert_eq!(got, [("refuse_open_debt", true, "Works for buyers with an unpaid debt"), ("deliver_hours", false, "Default time to deliver changed from 6 hours to 12 hours")]);
    }
}
