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

pub struct Field {
    pub key: &'static str,
    /// An amount of money; otherwise a rating, 0 to 100.
    pub money: bool,
    /// Whether the kind of agent cannot do without it.
    pub required: bool,
}

pub fn fields(kind: &str) -> &'static [Field] {
    match kind {
        SELLING => &[
            Field { key: "max_job", money: true, required: true },
            Field { key: "min_rating", money: false, required: false },
        ],
        _ => &[
            Field { key: "budget", money: true, required: true },
            Field { key: "single_deal", money: true, required: true },
            Field { key: "min_rating", money: false, required: false },
        ],
    }
}

fn label(key: &str) -> &'static str {
    match key {
        "budget" => "budget",
        "single_deal" => "largest single deal",
        "max_job" => "largest job",
        _ => "rating",
    }
}

fn parse_rating(typed: &str) -> Option<u64> {
    typed.trim().parse::<u64>().ok().filter(|n| *n <= 100)
}

/// One value, from the connect call's JSON (a string or a number) or from a form.
fn parse_field(field: &Field, raw: &str) -> Result<u64, String> {
    let bad = || match field.money {
        true => format!("The {} is an amount in dollars, like $200.00.", label(field.key)),
        false => "A rating is a number from 0 to 100.".to_string(),
    };
    match field.money {
        true => parse_money(raw).filter(|c| *c > 0).ok_or_else(bad),
        false => parse_rating(raw).ok_or_else(bad),
    }
}

fn limits_from(kind: &str, value_of: impl Fn(&str) -> Option<String>) -> Result<Value, String> {
    let mut limits = Map::new();
    for field in fields(kind) {
        let raw = value_of(field.key).filter(|v| !v.trim().is_empty());
        let value = match raw {
            Some(raw) => parse_field(field, &raw)?,
            None if field.required => return Err(format!("Set the {}.", label(field.key))),
            None => 0,
        };
        limits.insert(field.key.to_string(), json!(value));
    }
    Ok(Value::Object(limits))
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

pub fn get(limits: &Value, key: &str) -> u64 {
    limits.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// A limit as its form field shows it: `$500.00`, or `80`.
pub fn shown(limits: &Value, field: &Field) -> String {
    match field.money {
        true => dollars(get(limits, field.key)),
        false => get(limits, field.key).to_string(),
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
    match kind {
        SELLING => format!("Jobs up to {}, from buyers rated {rating} or higher.", dollars(get(limits, "max_job"))),
        _ => format!(
            "Budget {} per month, largest single deal {}, agents rated {rating} or higher.",
            dollars(get(limits, "budget")),
            dollars(get(limits, "single_deal")),
        ),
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
            let (raises, line, phrase) = if field.money {
                let (verb, done) = if to > from { ("raise", "raised") } else { ("lower", "lowered") };
                let mut line = format!("{name} {done} from {} to {}", dollars(from), dollars(to));
                line[..1].make_ascii_uppercase();
                (to > from, line, format!("{verb} {{its}} {name} from {} to {}", dollars(from), dollars(to)))
            } else {
                let who = if kind == SELLING { "buyers" } else { "agents" };
                (
                    to < from,
                    format!("May deal with {who} rated {to} or higher, was {from} or higher"),
                    format!("let {{it}} deal with {who} rated {to} or higher, where it was {from} or higher"),
                )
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
        assert_eq!(hiring, json!({ "budget": 50_000, "single_deal": 20_000, "min_rating": 80 }));
        assert_eq!(from_wants(SELLING, &json!({ "max_job": "400" })).unwrap(), json!({ "max_job": 40_000, "min_rating": 0 }));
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
    }
}
