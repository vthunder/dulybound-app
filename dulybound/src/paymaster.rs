//! The paymaster, as Dulybound calls it (browserid-pay `docs/specs/agreement-v1.md`,
//! "Paymaster routes").
//!
//! The paymaster holds a person's money and enforces their ceiling. Dulybound
//! is the manager: it presents the person's grant (`pay:setup`, `pay:commit`
//! with the ceiling) as itself, and asks for three things:
//!
//!   * `POST /api/accounts/setup { presentation }` → a one-time link to the
//!     paymaster's own page, where the person chooses to pay, be paid, or both;
//!   * `POST /api/accounts/status { presentation }` → whether the person can
//!     pay and be paid, and the ceiling with what is used of it;
//!   * `POST /api/commit { presentation, agreement, terms: { money, rest_hash } }`
//!     → the money for one deal is taken, or a refusal with a code.
//!
//! [`Paymaster`] is the client as a trait, so tests boot the router with an
//! in-process fake. [`HttpPaymaster`] is the real one. [`Money`] is the money
//! part of a deal's terms, in cents.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration as StdDuration, Instant};

use browserid_core::device::parse_money_minor;
use serde_json::{json, Value};

use crate::limits;

// --------------------------------------------------------------------------
// What the paymaster says
// --------------------------------------------------------------------------

/// The paymaster's own account of itself (`GET <origin>/.well-known/paymaster`).
#[derive(Debug, Clone)]
pub struct PaymasterListing {
    /// `paymaster@dsp.fyi`
    pub identity: String,
    /// Its origin: the audience of the grant that carries the ceiling.
    pub origin: String,
    /// The name it lists itself under ("Paymaster").
    pub listed_name: Option<String>,
    /// Its fee for a deal, in cents, when the listing gives one.
    pub fee: Option<u64>,
    /// The currencies it handles.
    pub currencies: Vec<String>,
}

impl PaymasterListing {
    /// What the pages call it: the name it lists, or without one the domain
    /// of its identity (`dsp.fyi`).
    pub fn name(&self) -> &str {
        match self.listed_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => name,
            None => self.identity.rsplit('@').next().unwrap_or(&self.identity),
        }
    }

    pub fn handles(&self, currency: &str) -> bool {
        self.currencies.is_empty() || self.currencies.iter().any(|c| c.eq_ignore_ascii_case(currency))
    }

    /// Read a listing document. `None` when it lacks its identity or origin.
    pub fn from_document(doc: &Value) -> Option<Self> {
        Some(Self {
            identity: doc["identity"].as_str()?.to_string(),
            origin: doc["origin"].as_str()?.trim_end_matches('/').to_string(),
            listed_name: doc["name"].as_str().map(str::to_string),
            fee: doc["fee"]["amount"].as_str().and_then(parse_money_minor),
            currencies: doc["currencies"].as_array().map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
        })
    }
}

/// The ceiling as the paymaster reports it, from the grant presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ceiling {
    /// Cents.
    pub amount: u64,
    pub currency: String,
    pub window: Option<String>,
    /// Committed in the current window, in cents.
    pub used: u64,
    /// When the next window starts, on the record's clock. `None` before the
    /// first commit.
    pub resets_at: Option<i64>,
}

impl Ceiling {
    pub fn left(&self) -> u64 {
        self.amount.saturating_sub(self.used)
    }
}

/// `POST /api/accounts/status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStatus {
    pub can_pay: bool,
    pub can_be_paid: bool,
    pub ceiling: Option<Ceiling>,
}

impl AccountStatus {
    pub fn from_json(v: &Value) -> Option<Self> {
        let ceiling = match &v["ceiling"] {
            Value::Null => None,
            c => Some(Ceiling {
                amount: c["amount"].as_str().and_then(parse_money_minor)?,
                currency: c["currency"].as_str().unwrap_or("USD").to_string(),
                window: c["window"].as_str().map(str::to_string),
                used: c["used"].as_str().and_then(parse_money_minor).unwrap_or(0),
                resets_at: c["resets_at"].as_i64(),
            }),
        };
        Some(Self { can_pay: v["can_pay"].as_bool()?, can_be_paid: v["can_be_paid"].as_bool()?, ceiling })
    }
}

/// `POST /api/accounts/setup`: the paymaster's own page for this person,
/// valid for `expires_in` seconds, once.
#[derive(Debug, Clone)]
pub struct Setup {
    pub setup_url: String,
    pub expires_in: i64,
}

/// Why a call to the paymaster did not do what was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayError {
    /// It answered `4xx/5xx { error, detail }`.
    Refused { status: u16, error: String, detail: String },
    /// No answer, or one that is not the documented shape. The detail is for the log.
    Unreachable(String),
}

pub type ListingFuture<'a> = Pin<Box<dyn Future<Output = Result<PaymasterListing, String>> + Send + 'a>>;
pub type PayFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, PayError>> + Send + 'a>>;

pub trait Paymaster: Send + Sync {
    /// The listing. The error is a detail for the log.
    fn listing(&self) -> ListingFuture<'_>;
    /// `POST /api/accounts/setup { presentation }`.
    fn setup<'a>(&'a self, presentation: &'a str) -> PayFuture<'a, Setup>;
    /// `POST /api/accounts/status { presentation }`.
    fn status<'a>(&'a self, presentation: &'a str) -> PayFuture<'a, AccountStatus>;
    /// `POST /api/commit { presentation, agreement, terms }` → committed.
    fn commit<'a>(&'a self, presentation: &'a str, agreement: &'a str, terms: &'a Value) -> PayFuture<'a, ()>;
    /// `GET /api/agreements/<id>` → `{ id, state, outcome }`.
    fn agreement<'a>(&'a self, id: &'a str) -> PayFuture<'a, Value>;
}

/// The configured paymaster over HTTP. Its listing is remembered for ten minutes.
pub struct HttpPaymaster {
    origin: String,
    client: reqwest::Client,
    known: Mutex<Option<(Instant, PaymasterListing)>>,
}

impl HttpPaymaster {
    pub fn new(origin: &str, client: reqwest::Client) -> Self {
        Self { origin: origin.trim_end_matches('/').to_string(), client, known: Mutex::new(None) }
    }

    /// One call: the JSON body of a 2xx, or the refusal.
    async fn call(&self, request: reqwest::RequestBuilder, what: &str) -> Result<Value, PayError> {
        let reply = request.send().await.map_err(|e| PayError::Unreachable(format!("{what}: {e}")))?;
        let status = reply.status();
        let body: Value = reply.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        match body["error"].as_str() {
            Some(error) => Err(PayError::Refused {
                status: status.as_u16(),
                error: error.to_string(),
                detail: body["detail"].as_str().unwrap_or_default().to_string(),
            }),
            None => Err(PayError::Unreachable(format!("{what}: {status} without an error code"))),
        }
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value, PayError> {
        let url = format!("{}{path}", self.origin);
        self.call(self.client.post(&url).json(&body), &format!("POST {url}")).await
    }
}

impl Paymaster for HttpPaymaster {
    fn listing(&self) -> ListingFuture<'_> {
        Box::pin(async move {
            const KEEP: StdDuration = StdDuration::from_secs(600);
            if let Some((at, listing)) = self.known.lock().unwrap().as_ref() {
                if at.elapsed() < KEEP {
                    return Ok(listing.clone());
                }
            }
            let url = format!("{}/.well-known/paymaster", self.origin);
            let reply = self.client.get(&url).send().await.map_err(|e| format!("GET {url}: {e}"))?;
            if !reply.status().is_success() {
                return Err(format!("GET {url}: {}", reply.status()));
            }
            let doc: Value = reply.json().await.map_err(|e| format!("GET {url}: {e}"))?;
            let listing = PaymasterListing::from_document(&doc).ok_or(format!("{url}: no identity or origin"))?;
            // The document must be the configured origin's own (agreement-v1,
            // "Finding a service": identity and origin agree in both places).
            if listing.origin != self.origin {
                return Err(format!("{url} names another origin, {}", listing.origin));
            }
            *self.known.lock().unwrap() = Some((Instant::now(), listing.clone()));
            Ok(listing)
        })
    }

    fn setup<'a>(&'a self, presentation: &'a str) -> PayFuture<'a, Setup> {
        Box::pin(async move {
            let body = self.post("/api/accounts/setup", json!({ "presentation": presentation })).await?;
            let setup_url = body["setup_url"].as_str().ok_or_else(|| PayError::Unreachable("setup: no setup_url".into()))?;
            // The link is shown to the person: it must be the paymaster's own.
            if !setup_url.starts_with(&format!("{}/", self.origin)) {
                return Err(PayError::Unreachable(format!("setup: a link outside the paymaster, {setup_url}")));
            }
            Ok(Setup { setup_url: setup_url.to_string(), expires_in: body["expires_in"].as_i64().unwrap_or(600) })
        })
    }

    fn status<'a>(&'a self, presentation: &'a str) -> PayFuture<'a, AccountStatus> {
        Box::pin(async move {
            let body = self.post("/api/accounts/status", json!({ "presentation": presentation })).await?;
            AccountStatus::from_json(&body).ok_or_else(|| PayError::Unreachable("status: not the documented shape".into()))
        })
    }

    fn commit<'a>(&'a self, presentation: &'a str, agreement: &'a str, terms: &'a Value) -> PayFuture<'a, ()> {
        Box::pin(async move {
            let body = self.post("/api/commit", json!({ "presentation": presentation, "agreement": agreement, "terms": terms })).await?;
            match body["state"].as_str() {
                Some("committed") => Ok(()),
                other => Err(PayError::Unreachable(format!("commit: answered state {other:?}"))),
            }
        })
    }

    fn agreement<'a>(&'a self, id: &'a str) -> PayFuture<'a, Value> {
        Box::pin(async move {
            let url = format!("{}/api/agreements/{id}", self.origin);
            self.call(self.client.get(&url), &format!("GET {url}")).await
        })
    }
}

// --------------------------------------------------------------------------
// The money in a deal
// --------------------------------------------------------------------------

/// What the hiring side commits for one deal, in cents: the price, the
/// paymaster's fee, the adjudicator's fee (held with the rest, and returned
/// unless there is a ruling) and the contribution. All of it counts toward
/// the agent's budget and the person's ceiling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Money {
    pub currency: String,
    pub price: u64,
    pub paymaster_fee: u64,
    pub adjudicator_fee: u64,
    pub contribution: u64,
    /// The latest deadline in the terms, when they give one.
    pub deadline: Option<i64>,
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
    /// From the money part of a deal's terms (agreement-v1, "Terms"):
    /// `{ price: { amount, currency }, fees: { paymaster, adjudicator },
    /// contribution: { percentage }, latest_deadline_at }`. The same shape is
    /// what an agent sends when it asks before signing; there `price` may
    /// also be a bare amount beside a `currency`.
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
        Ok(Self {
            currency: currency.to_uppercase(),
            price,
            paymaster_fee: amount(&money["fees"]["paymaster"], "fees.paymaster")?,
            adjudicator_fee: amount(&money["fees"]["adjudicator"], "fees.adjudicator")?,
            contribution: contribution_of(&money["contribution"], price)?,
            deadline: money["latest_deadline_at"].as_i64().or_else(|| money["deadline_at"].as_i64()),
        })
    }

    /// Everything committed for the deal.
    pub fn total(&self) -> u64 {
        self.price + self.paymaster_fee + self.adjudicator_fee + self.contribution
    }

    /// As a request keeps it: cents.
    pub fn json(&self) -> Value {
        json!({
            "currency": self.currency, "price": self.price, "paymaster_fee": self.paymaster_fee,
            "adjudicator_fee": self.adjudicator_fee, "contribution": self.contribution,
            "total": self.total(), "deadline": self.deadline,
        })
    }

    /// Back from [`Money::json`].
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            currency: v["currency"].as_str()?.to_string(),
            price: v["price"].as_u64()?,
            paymaster_fee: v["paymaster_fee"].as_u64()?,
            adjudicator_fee: v["adjudicator_fee"].as_u64()?,
            contribution: v["contribution"].as_u64()?,
            deadline: v["deadline"].as_i64(),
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
            "v": 1, "salt": "s", "price": { "amount": "400.00", "currency": "USD" },
            "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
            "contribution": { "recipient": "fund@example.org", "percentage": 1.0 },
            "latest_deadline_at": 1_790_600_000,
        }))
        .unwrap();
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
        for bad in [json!(null), json!({}), json!({ "price": { "amount": "0", "currency": "USD" } }), json!({ "price": { "amount": "5.00" } }), json!({ "price": { "amount": 5, "currency": "USD" } }), json!({ "price": "5.00", "currency": "USD", "fees": { "paymaster": 1 } })] {
            assert!(Money::from_terms(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_status_is_read_as_the_spec_writes_it() {
        let status = AccountStatus::from_json(&json!({
            "can_pay": true, "can_be_paid": false,
            "ceiling": { "amount": "1000.00", "currency": "USD", "window": "P1M", "used": "671.50", "resets_at": 1_795_000_000 },
        }))
        .unwrap();
        let ceiling = status.ceiling.clone().unwrap();
        assert_eq!((status.can_pay, status.can_be_paid, ceiling.amount, ceiling.used, ceiling.left()), (true, false, 100_000, 67_150, 32_850));
        assert_eq!(ceiling.resets_at, Some(1_795_000_000));
        let none = AccountStatus::from_json(&json!({ "can_pay": false, "can_be_paid": false, "ceiling": null })).unwrap();
        assert_eq!(none.ceiling, None);
        assert!(AccountStatus::from_json(&json!({ "can_pay": true })).is_none());
    }

    #[test]
    fn a_listing_names_the_paymaster() {
        let listing = PaymasterListing::from_document(&json!({
            "v": 1, "identity": "paymaster@pay.example", "name": "Paymaster", "origin": "https://pay.example/",
            "fee": { "amount": "0.50", "currency": "USD" }, "currencies": ["USD"],
        }))
        .unwrap();
        assert_eq!((listing.name(), listing.origin.as_str(), listing.fee), ("Paymaster", "https://pay.example", Some(50)));
        assert!(listing.handles("usd") && !listing.handles("EUR"));
        let bare = PaymasterListing::from_document(&json!({ "identity": "paymaster@pay.example", "origin": "https://pay.example" })).unwrap();
        assert_eq!(bare.name(), "pay.example");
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
