//! The paymaster, as Dulybound calls it (browserid-pay `docs/specs/agreement-v2.md`,
//! "Paymaster routes"; agreement.v2: deals are paid at completion).
//!
//! The paymaster holds a person's money and charges it when a deal's work is
//! accepted. Dulybound is the manager: it presents the person's grant
//! (`pay:charge` with the ceiling as its cap, `pay:read`, and `pay:fund` on
//! a paymaster that offers test credit) as itself, and asks for:
//!
//!   * `POST /api/accounts/status { presentation }` → the balance, what needs
//!     the person, and the cap's use;
//!   * `POST /api/approve { presentation, agreement, terms: { money, rest_hash } }`
//!     → the paymaster's yes to a deal before work starts (it may place a
//!     card hold), or a refusal with a code;
//!   * `POST /api/accounts/fund { presentation, amount }` → test credit added.
//!
//! [`Paymaster`] is the client as a trait, so tests boot the router with an
//! in-process fake. [`HttpPaymaster`] is the real one. [`Money`] is the money
//! part of a deal's terms, in cents, with its `payment` and `schedule`.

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
#[derive(Debug, Clone, Default)]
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
    /// How long a card hold lasts, when it offers holds (`holds.secs`).
    pub hold_secs: Option<i64>,
    /// `test_credit`, when the listing says. The v3 listing has no such
    /// member yet, so absent is read as "may offer it" and `pay:fund` is
    /// asked for; only an explicit `false` leaves it out.
    pub test_credit: Option<bool>,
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

    /// Whether to ask the person for `pay:fund` (adding test credit).
    pub fn may_fund(&self) -> bool {
        self.test_credit != Some(false)
    }

    /// Read a listing document. `None` when it lacks its identity or origin.
    pub fn from_document(doc: &Value) -> Option<Self> {
        Some(Self {
            identity: doc["identity"].as_str()?.to_string(),
            origin: doc["origin"].as_str()?.trim_end_matches('/').to_string(),
            listed_name: doc["name"].as_str().map(str::to_string),
            fee: doc["fee"]["amount"].as_str().and_then(parse_money_minor),
            currencies: doc["currencies"].as_array().map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
            hold_secs: doc["holds"]["secs"].as_i64().filter(|s| *s > 0),
            test_credit: doc["test_credit"].as_bool(),
        })
    }
}

/// The cap's use as the paymaster reports it, from the grant presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ceiling {
    /// Cents.
    pub amount: u64,
    pub currency: String,
    pub window: Option<String>,
    /// Promised and paid in the current window, in cents.
    pub used: u64,
    /// When the next window starts. `None` when not known.
    pub resets_at: Option<i64>,
}

impl Ceiling {
    pub fn left(&self) -> u64 {
        self.amount.saturating_sub(self.used)
    }
}

/// One thing that needs the person, as the paymaster words it. `detail` is
/// the paymaster's own text: shown escaped, never as markup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// `add_funds`, `debt` or `verify`.
    pub kind: String,
    pub detail: String,
    /// Cents.
    pub amount: Option<u64>,
    pub agreement: Option<String>,
    pub deadline: Option<i64>,
}

/// `POST /api/accounts/status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStatus {
    /// Cents; `None` when the paymaster does not show it.
    pub balance: Option<u64>,
    pub currency: String,
    pub can_pay: bool,
    pub needs: Vec<Need>,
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
        let needs = v["needs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| {
                Some(Need {
                    kind: n["kind"].as_str()?.to_string(),
                    detail: n["detail"].as_str().unwrap_or_default().chars().take(500).collect(),
                    amount: n["amount"].as_str().and_then(parse_money_minor),
                    agreement: n["agreement"].as_str().map(str::to_string),
                    deadline: n["deadline"].as_i64(),
                })
            })
            .collect();
        Some(Self {
            balance: v["balance"].as_str().and_then(parse_money_minor),
            currency: v["currency"].as_str().unwrap_or("USD").to_string(),
            can_pay: v["can_pay"].as_bool()?,
            needs,
            ceiling,
        })
    }

    /// The person has a debt the paymaster has written down.
    pub fn in_debt(&self) -> bool {
        self.needs.iter().any(|n| n.kind == "debt")
    }
}

/// How long an approve may take at the paymaster.
const APPROVE_TIMEOUT: StdDuration = StdDuration::from_secs(60);

/// `POST /api/approve`: the paymaster's yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    /// A card hold was placed.
    pub held: bool,
    /// When it runs out, on the record's clock.
    pub hold_expires_at: Option<i64>,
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
    /// `POST /api/accounts/status { presentation }`.
    fn status<'a>(&'a self, presentation: &'a str) -> PayFuture<'a, AccountStatus>;
    /// `POST /api/approve { presentation, agreement, terms }`.
    fn approve<'a>(&'a self, presentation: &'a str, agreement: &'a str, terms: &'a Value) -> PayFuture<'a, Approved>;
    /// `POST /api/accounts/fund { presentation, amount }` → the balance, in cents.
    fn fund<'a>(&'a self, presentation: &'a str, amount: u64) -> PayFuture<'a, u64>;
    /// `GET /api/agreements/<id>` → `{ id, state, … }`.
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

    fn status<'a>(&'a self, presentation: &'a str) -> PayFuture<'a, AccountStatus> {
        Box::pin(async move {
            let body = self.post("/api/accounts/status", json!({ "presentation": presentation })).await?;
            AccountStatus::from_json(&body).ok_or_else(|| PayError::Unreachable("status: not the documented shape".into()))
        })
    }

    fn approve<'a>(&'a self, presentation: &'a str, agreement: &'a str, terms: &'a Value) -> PayFuture<'a, Approved> {
        Box::pin(async move {
            // The paymaster reads the deal from the record before it answers,
            // and that read can be slow: e2e run 3 gave up at the client's 15 s
            // three times while the paymaster went on and approved. Approving
            // twice is safe (the first answer stands); giving up early only
            // sends the agent away to wait and ask again.
            let url = format!("{}/api/approve", self.origin);
            let ask = self.client.post(&url).timeout(APPROVE_TIMEOUT).json(&json!({ "presentation": presentation, "agreement": agreement, "terms": terms }));
            let body = self.call(ask, &format!("POST {url}")).await?;
            match body["state"].as_str() {
                Some("approved") => Ok(Approved { held: body["held"].as_bool().unwrap_or(false), hold_expires_at: body["hold_expires_at"].as_i64() }),
                other => Err(PayError::Unreachable(format!("approve: answered state {other:?}"))),
            }
        })
    }

    fn fund<'a>(&'a self, presentation: &'a str, amount: u64) -> PayFuture<'a, u64> {
        Box::pin(async move {
            let body = self.post("/api/accounts/fund", json!({ "presentation": presentation, "amount": limits::decimal(amount) })).await?;
            body["balance"].as_str().and_then(parse_money_minor).ok_or_else(|| PayError::Unreachable("fund: no balance".into()))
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
/// agent's budget and the person's ceiling.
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
// Calendar months (an agent's budget, the person's ceiling)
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
    fn a_status_is_read_as_the_spec_writes_it() {
        let status = AccountStatus::from_json(&json!({
            "balance": "12.50", "currency": "USD", "can_pay": true,
            "needs": [{ "kind": "debt", "detail": "<b>Pay</b> deal 4", "amount": "5.50", "agreement": "agr_x", "deadline": 1_795_000_000 }, { "nokind": 1 }],
            "ceiling": { "amount": "1000.00", "currency": "USD", "window": "P1M", "used": "671.50", "resets_at": 1_795_000_000 },
        }))
        .unwrap();
        let ceiling = status.ceiling.clone().unwrap();
        assert_eq!((status.can_pay, status.balance, ceiling.amount, ceiling.used, ceiling.left()), (true, Some(1_250), 100_000, 67_150, 32_850));
        assert_eq!(status.needs.len(), 1);
        assert_eq!((status.needs[0].amount, status.needs[0].detail.as_str()), (Some(550), "<b>Pay</b> deal 4"));
        assert!(status.in_debt());
        let none = AccountStatus::from_json(&json!({ "balance": null, "can_pay": false, "needs": [], "ceiling": null })).unwrap();
        assert_eq!((none.ceiling, none.balance), (None, None));
        assert!(AccountStatus::from_json(&json!({ "balance": "1.00" })).is_none());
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
    fn a_listing_names_the_paymaster() {
        let listing = PaymasterListing::from_document(&json!({
            "v": 1, "identity": "paymaster@pay.example", "name": "Paymaster", "origin": "https://pay.example/",
            "fee": { "amount": "0.50", "currency": "USD" }, "currencies": ["USD"], "holds": { "secs": 604_800 },
        }))
        .unwrap();
        assert_eq!((listing.name(), listing.origin.as_str(), listing.fee, listing.hold_secs), ("Paymaster", "https://pay.example", Some(50), Some(604_800)));
        assert!(listing.may_fund());
        assert!(listing.handles("usd") && !listing.handles("EUR"));
        let bare = PaymasterListing::from_document(&json!({ "identity": "paymaster@pay.example", "origin": "https://pay.example", "test_credit": false })).unwrap();
        assert_eq!((bare.name(), bare.hold_secs, bare.may_fund()), ("pay.example", None, false));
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
