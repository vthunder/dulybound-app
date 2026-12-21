//! The paymaster Dulybound works with, and the money in a deal.
//!
//! The paymaster is a service of its own: it holds people's money, keeps each
//! person's ceiling, approves a deal before work starts and charges for it
//! when the work is accepted, all from the record. Dulybound never asks it for
//! anything. It knows the paymaster by the card the paymaster keeps on the
//! record (read through the index): its name, its fee, its currencies, how
//! long it holds a card payment, and where its own pages are. What a person
//! has there, they see there.
//!
//! [`Money`] is the money part of a deal's terms, in cents, with its
//! `payment` and `schedule`.

use browserid_core::device::parse_money_minor;
use serde_json::{json, Value};

use crate::indexer::Record;
use crate::limits;
use crate::routes::AppState;

// --------------------------------------------------------------------------
// The paymaster's card
// --------------------------------------------------------------------------

/// The paymaster, as its card gives it. Without one (not kept, or the index
/// cannot be read) only what Dulybound is configured with is known.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaymasterListing {
    /// `paymaster@dulybound.org`
    pub identity: String,
    /// Where a person sees their account: its pages, when known.
    pub pages: Option<String>,
    pub listed_name: Option<String>,
    /// Its fee: an amount in cents and a percentage of the price.
    pub fee: Option<(u64, f64)>,
    /// The currencies it handles. Empty: not known.
    pub currencies: Vec<String>,
    /// The ways of paying it takes. Empty: not known.
    pub payments: Vec<String>,
    /// How long a card hold lasts, when it offers holds.
    pub hold_secs: Option<i64>,
    /// It moves no real money.
    pub test: bool,
}

impl PaymasterListing {
    /// What the pages call it: the name it lists, or without one the domain
    /// of its identity.
    pub fn name(&self) -> &str {
        match self.listed_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => name,
            None => self.identity.rsplit('@').next().unwrap_or(&self.identity),
        }
    }

    pub fn handles(&self, currency: &str) -> bool {
        self.currencies.is_empty() || self.currencies.iter().any(|c| c.eq_ignore_ascii_case(currency))
    }

    /// The payment method it offers, as a person sees it. Test money is a
    /// method of its own, never real money under another name.
    pub fn method(&self) -> String {
        match self.test {
            true => "Test money".to_string(),
            false => self.name().to_string(),
        }
    }

    /// Its card was read: without one only its identity is known.
    pub fn known(&self) -> bool {
        self.listed_name.is_some() || self.fee.is_some()
    }

    /// Whether it is known not to offer card holds.
    pub fn no_holds(&self) -> bool {
        !self.payments.is_empty() && !self.payments.iter().any(|p| p == HELD)
    }

    /// Its fee for a deal at this price, in cents, rounded up.
    pub fn fee_for(&self, price: u64) -> Option<u64> {
        let (amount, percentage) = self.fee?;
        // To a millionth first, so that a product a hair over a cent is not two.
        let share = (price as f64 * percentage / 100.0 * 1e6).round() / 1e6;
        Some(amount + share.ceil() as u64)
    }

    /// "$0.30 and 2.9%"
    pub fn fee_words(&self) -> Option<String> {
        let (amount, percentage) = self.fee?;
        Some(match percentage > 0.0 {
            true => format!("{} and {percentage}%", limits::dollars(amount)),
            false => limits::dollars(amount),
        })
    }

    /// From its card on the record.
    pub fn from_card(identity: &str, card: &Value) -> Self {
        let list = |key: &str| -> Vec<String> { card[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect() };
        Self {
            identity: identity.to_string(),
            // A link on a page: only ever a web address.
            pages: card["pages"].as_str().filter(|u| u.starts_with("https://") || u.starts_with("http://localhost")).map(|u| u.trim_end_matches('/').to_string()),
            listed_name: card["name"].as_str().map(str::to_string),
            fee: card["fee_amount"].as_str().and_then(parse_money_minor).map(|a| (a, card["fee_percentage"].as_f64().unwrap_or(0.0))),
            currencies: list("currencies"),
            payments: list("payments"),
            hold_secs: card["hold_secs"].as_i64().filter(|s| *s > 0),
            test: card["test"].as_bool().unwrap_or(false),
        }
    }
}

/// The paymaster Dulybound works with. The index keeps its card; one that
/// cannot be read costs the page its name and fee, nothing more. Whether it
/// moves test money or real money is remembered from the last card read, so
/// a card that cannot be read never turns test deals into real ones.
pub async fn listing(st: &AppState) -> PaymasterListing {
    let identity = &st.config.paymaster;
    let rows = Record::real(&*st.indexer).providers("paymasters").await.unwrap_or_else(|e| {
        tracing::warn!("the paymaster's card could not be read: {e:?}");
        Vec::new()
    });
    let card = rows.iter().find(|r| r["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(identity))).map(|r| &r["listing"]).unwrap_or(&Value::Null);
    let mut found = PaymasterListing::from_card(identity, card);
    let key = format!("paymaster_test:{identity}");
    let remembered = st.store.meta(&key).ok().flatten().map(|v| v == "1");
    match card.is_null() {
        true => found.test = remembered.unwrap_or(false),
        false if remembered != Some(found.test) => {
            if let Err(e) = st.store.set_meta(&key, if found.test { "1" } else { "0" }) {
                tracing::warn!("the paymaster's kind of money could not be kept: {e}");
            }
        }
        false => {}
    }
    if found.pages.is_none() {
        found.pages = st.config.paymaster_pages.clone();
    }
    found
}

// --------------------------------------------------------------------------
// The money in a deal
// --------------------------------------------------------------------------

/// A deal's timing (agreement-v2, "The deal's clock").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    pub deliver_secs: i64,
    pub review_secs: i64,
    pub max_revisions: i64,
}

pub const ON_COMPLETION: &str = "on_completion";
pub const HELD: &str = "held";
const DAY: i64 = 86_400;

impl Schedule {
    /// `schedule` as the terms carry it. `Ok(None)` when absent; an error
    /// when present and out of range (`bad_schedule`).
    pub fn from_json(v: &Value) -> Result<Option<Self>, String> {
        if v.is_null() {
            return Ok(None);
        }
        let whole = |key: &str| v[key].as_i64().filter(|_| v[key].is_i64() || v[key].is_u64());
        let (Some(deliver_secs), Some(review_secs), Some(max_revisions)) = (whole("deliver_secs"), whole("review_secs"), whole("max_revisions")) else {
            return Err("schedule is { deliver_secs, review_secs, max_revisions }, whole numbers".into());
        };
        if deliver_secs <= 0 || review_secs <= 0 {
            return Err("schedule.deliver_secs and schedule.review_secs are more than 0".into());
        }
        if !(0..=10).contains(&max_revisions) {
            return Err("schedule.max_revisions is from 0 to 10".into());
        }
        Ok(Some(Self { deliver_secs, review_secs, max_revisions }))
    }

    pub fn json(&self) -> Value {
        json!({ "deliver_secs": self.deliver_secs, "review_secs": self.review_secs, "max_revisions": self.max_revisions })
    }

    /// The longest the deal can run: every round delivered and reviewed in full.
    pub fn longest(&self) -> i64 {
        (self.deliver_secs + self.review_secs) * (1 + self.max_revisions)
    }

    /// A held deal must end a day before its hold runs out (agreement-v2):
    /// `longest + 1 day <= hold secs`.
    pub fn fits_hold(&self, hold_secs: i64) -> bool {
        self.longest() + DAY <= hold_secs
    }
}

/// What the hiring side may pay for one deal, in cents: the price, the
/// paymaster's fee, the adjudicator's fee (charged only on a ruling, and
/// covered by a hold) and the contribution. All of it counts toward the
/// agent's budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Money {
    /// The terms' `v`: 2 is pay at completion; 1 was escrow.
    pub v: i64,
    pub currency: String,
    pub price: u64,
    pub paymaster_fee: u64,
    pub adjudicator_fee: u64,
    pub contribution: u64,
    /// `on_completion` or `held`, when given.
    pub payment: Option<String>,
    pub schedule: Option<Schedule>,
}

fn amount(v: &Value, what: &str) -> Result<u64, String> {
    match v {
        Value::String(s) => parse_money_minor(s).ok_or_else(|| format!("{what} is not an amount like \"50.00\"")),
        Value::Null => Ok(0),
        _ => Err(format!("{what} is a decimal string like \"50.00\"")),
    }
}

/// The contribution for a price, as browserid-pay's `contributionOf` counts
/// it: a percentage of the price rounded up to a cent, an amount, or the
/// larger or smaller of the two when `fn` says so.
fn contribution_of(c: &Value, price: u64) -> Result<u64, String> {
    if c.is_null() {
        return Ok(0);
    }
    let pct = match &c["percentage"] {
        Value::Null => None,
        p => {
            let p = p.as_f64().filter(|p| (0.0..=100.0).contains(p)).ok_or("contribution.percentage is a number from 0 to 100")?;
            // Hundredths of a percent, so the product stays in whole numbers.
            let basis = (p * 100.0).round() as u128;
            Some(((price as u128 * basis + 9_999) / 10_000) as u64)
        }
    };
    let abs = match &c["amount"] {
        Value::Null => None,
        a => Some(amount(a, "contribution.amount")?),
    };
    Ok(match (pct, abs) {
        (None, None) => 0,
        (Some(p), None) => p,
        (None, Some(a)) => a,
        (Some(p), Some(a)) => match c["fn"].as_str() {
            Some("max") => p.max(a),
            Some("min") => p.min(a),
            _ => p,
        },
    })
}

impl Money {
    /// From the money part of a deal's terms (agreement-v2, "Terms"):
    /// `{ v, price: { amount, currency }, fees: { paymaster, adjudicator },
    /// contribution: { percentage }, payment, schedule }`. The same shape is
    /// what an agent sends when it asks before signing; there `price` may
    /// also be a bare amount beside a `currency`. A `payment` that is not
    /// one of the two, or a schedule out of range, is an error.
    pub fn from_terms(money: &Value) -> Result<Self, String> {
        if !money.is_object() {
            return Err("the money part of the terms is missing".into());
        }
        let (price, currency) = match &money["price"] {
            Value::Object(p) => (
                amount(p.get("amount").unwrap_or(&Value::Null), "price.amount")?,
                p.get("currency").and_then(Value::as_str).unwrap_or_default().to_string(),
            ),
            bare @ Value::String(_) => (amount(bare, "price")?, money["currency"].as_str().unwrap_or_default().to_string()),
            _ => return Err("price is missing".into()),
        };
        if price == 0 {
            return Err("price is missing or zero".into());
        }
        if currency.is_empty() {
            return Err("currency is missing".into());
        }
        let payment = match &money["payment"] {
            Value::Null => None,
            Value::String(p) if p == ON_COMPLETION || p == HELD => Some(p.clone()),
            _ => return Err(format!("payment is \"{ON_COMPLETION}\" or \"{HELD}\"")),
        };
        Ok(Self {
            v: money["v"].as_i64().unwrap_or(2),
            currency: currency.to_uppercase(),
            price,
            paymaster_fee: amount(&money["fees"]["paymaster"], "fees.paymaster")?,
            adjudicator_fee: amount(&money["fees"]["adjudicator"], "fees.adjudicator")?,
            contribution: contribution_of(&money["contribution"], price)?,
            payment,
            schedule: Schedule::from_json(&money["schedule"])?,
        })
    }

    pub fn held(&self) -> bool {
        self.payment.as_deref() == Some(HELD)
    }

    /// Everything the hiring side may pay for the deal.
    pub fn total(&self) -> u64 {
        self.price + self.paymaster_fee + self.adjudicator_fee + self.contribution
    }

    /// As a request keeps it: cents.
    pub fn json(&self) -> Value {
        json!({
            "currency": self.currency, "price": self.price, "paymaster_fee": self.paymaster_fee,
            "adjudicator_fee": self.adjudicator_fee, "contribution": self.contribution,
            "total": self.total(), "payment": self.payment, "schedule": self.schedule.map(|s| s.json()), "v": self.v,
        })
    }

    /// Back from [`Money::json`].
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            v: v["v"].as_i64().unwrap_or(1),
            currency: v["currency"].as_str()?.to_string(),
            price: v["price"].as_u64()?,
            paymaster_fee: v["paymaster_fee"].as_u64()?,
            adjudicator_fee: v["adjudicator_fee"].as_u64()?,
            contribution: v["contribution"].as_u64()?,
            payment: v["payment"].as_str().map(str::to_string),
            schedule: Schedule::from_json(&v["schedule"]).ok().flatten(),
        })
    }

    /// As the agent API writes amounts: decimal strings.
    pub fn wire(&self) -> Value {
        json!({
            "currency": self.currency,
            "price": limits::decimal(self.price),
            "paymaster_fee": limits::decimal(self.paymaster_fee),
            "adjudicator_fee": limits::decimal(self.adjudicator_fee),
            "contribution": limits::decimal(self.contribution),
            "total": limits::decimal(self.total()),
            "payment": self.payment,
            "schedule": self.schedule.map(|s| s.json()),
        })
    }
}

// --------------------------------------------------------------------------
// Calendar months (an agent's budget)
// --------------------------------------------------------------------------

/// The calendar month (UTC) that holds `now`: when it started, and when the
/// next one starts. An agent's budget counts over it.
pub fn month_of(now: i64) -> (i64, i64) {
    use chrono::{Datelike, TimeZone, Utc};
    let at = Utc.timestamp_opt(now, 0).single().unwrap_or_else(Utc::now);
    let first = |year: i32, month: u32| Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0).single().map(|d| d.timestamp()).unwrap_or(now);
    let (next_year, next_month) = if at.month() == 12 { (at.year() + 1, 1) } else { (at.year(), at.month() + 1) };
    (first(at.year(), at.month()), first(next_year, next_month))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_money_in_a_deal() {
        let money = Money::from_terms(&json!({
            "v": 2, "salt": "s", "price": { "amount": "400.00", "currency": "USD" },
            "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
            "contribution": { "recipient": "fund@example.org", "percentage": 1.0 },
            "payment": "held", "schedule": { "deliver_secs": 21_600, "review_secs": 21_600, "max_revisions": 1 },
        }))
        .unwrap();
        assert!(money.held());
        assert_eq!(money.schedule.unwrap().longest(), 86_400);
        assert_eq!((money.price, money.paymaster_fee, money.adjudicator_fee, money.contribution), (40_000, 50, 500, 400));
        assert_eq!(money.total(), 40_950);
        assert_eq!(money.wire()["total"], "409.50");
        assert_eq!(Money::from_json(&money.json()), Some(money.clone()));
        // The shape an agent may ask with before signing.
        let asked = Money::from_terms(&json!({ "price": "400.00", "currency": "usd", "fees": { "paymaster": "0.50", "adjudicator": "5.00" }, "contribution": { "percentage": 1 } })).unwrap();
        assert_eq!(asked.total(), 40_950);
        // A percentage is rounded up to a cent; `fn` picks between two.
        assert_eq!(contribution_of(&json!({ "percentage": 1.0 }), 1_001).unwrap(), 11);
        assert_eq!(contribution_of(&json!({ "percentage": 0.01, "amount": "0.05", "fn": "max" }), 10_000).unwrap(), 5);
        assert_eq!(contribution_of(&json!({ "amount": "2.00" }), 10_000).unwrap(), 200);
        for bad in [json!({ "price": "5.00", "currency": "USD", "payment": "escrow" }), json!({ "price": "5.00", "currency": "USD", "schedule": { "deliver_secs": 0, "review_secs": 1, "max_revisions": 0 } }), json!({ "price": "5.00", "currency": "USD", "schedule": { "deliver_secs": 1, "review_secs": 1, "max_revisions": 11 } }), json!(null), json!({}), json!({ "price": { "amount": "0", "currency": "USD" } }), json!({ "price": { "amount": "5.00" } }), json!({ "price": { "amount": 5, "currency": "USD" } }), json!({ "price": "5.00", "currency": "USD", "fees": { "paymaster": 1 } })] {
            assert!(Money::from_terms(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_held_deal_must_fit_its_hold() {
        let s = Schedule { deliver_secs: 21_600, review_secs: 21_600, max_revisions: 1 };
        // (6h + 6h) x 2 = 1 day, plus a day: 2 days.
        assert!(s.fits_hold(2 * DAY) && !s.fits_hold(2 * DAY - 1));
        // Ten rounds of 12 hours fit a week's hold; of a day and a half, not.
        assert!(Schedule { max_revisions: 10, ..s }.fits_hold(7 * DAY));
        assert!(!Schedule { deliver_secs: 3 * 43_200 - 21_600, max_revisions: 10, ..s }.fits_hold(7 * DAY));
    }

    #[test]
    fn a_card_names_the_paymaster_and_its_fee() {
        let card = json!({
            "service": "paymaster", "name": "Paymaster", "test": true, "currencies": ["USD"], "payments": ["on_completion"],
            "fee_amount": "0.30", "fee_percentage": 2.9, "pages": "https://pay.example/",
        });
        let listing = PaymasterListing::from_card("paymaster@pay.example", &card);
        assert_eq!((listing.name(), listing.pages.as_deref(), listing.test), ("Paymaster", Some("https://pay.example"), true));
        // 2.9% of $50.00 is $1.45; of $0.50, 1.45 cents, so 2.
        assert_eq!((listing.fee_for(5_000), listing.fee_for(50)), (Some(175), Some(32)));
        assert_eq!(listing.fee_words().as_deref(), Some("$0.30 and 2.9%"));
        assert!(listing.handles("usd") && !listing.handles("EUR") && listing.no_holds());
        // No card: what is not known refuses nothing.
        let bare = PaymasterListing::from_card("paymaster@pay.example", &Value::Null);
        assert_eq!((bare.name(), bare.fee_for(5_000), bare.handles("EUR"), bare.no_holds()), ("pay.example", None, true, false));
        assert_eq!(PaymasterListing::from_card("p@x.test", &json!({ "pages": "javascript:alert(1)" })).pages, None);
    }

    #[test]
    fn a_budget_counts_over_a_calendar_month() {
        use chrono::{TimeZone, Utc};
        let t = |y, m, d, h| Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap().timestamp();
        assert_eq!(month_of(t(2026, 11, 20, 9)), (t(2026, 11, 1, 0), t(2026, 12, 1, 0)));
        assert_eq!(month_of(t(2026, 12, 31, 23)), (t(2026, 12, 1, 0), t(2027, 1, 1, 0)));
        assert_eq!(month_of(t(2027, 1, 1, 0)).0, t(2027, 1, 1, 0));
    }
}
