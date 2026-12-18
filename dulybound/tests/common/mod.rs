//! Shared by the integration tests: the real router booted in-process (no
//! listener, no network), with presentation verification stubbed and the
//! indexer replaced by an in-process fake (`record`).
#![allow(dead_code)]

pub mod record;
pub mod world;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use browserid_core::device::AccessPresentation;
use browserid_core::keys::KeyPair;
use dulybound::config::{Config, ManagerKeys};
use dulybound::mail::{Mail, MailFuture, Mailer};
use dulybound::paymaster::{AccountStatus, Approved, ListingFuture, Money, PayError, PayFuture, Paymaster, PaymasterListing};
use dulybound::store::Store;
use dulybound::verify::{PresentationVerifier, Verified, VerifyFuture};
use dulybound::{build_router, AppState, Shared};
use serde_json::{json, Value};
use tower::ServiceExt;

pub const ORIGIN: &str = "https://dulybound.test";
pub const HANDLE_DOMAIN: &str = "users.dulybound.test";
pub const COOKIE: &str = "dulybound_session";
/// The connect link every test app starts with (`screens.rs` names it).
pub const SAMPLE_CODE: &str = "7Q4-M2K";
pub const MANAGER: &str = "manager@dulybound.test";
pub const RECORD_AUDIENCE: &str = "sbo+raw://record.test/";
pub const RELAY_AUDIENCE: &str = "https://relay.test";
pub const PAYMASTER: &str = "https://pay.test";
pub const PAYMASTER_IDENTITY: &str = "paymaster@pay.test";
/// The name the fake paymaster lists itself under.
/// What the tests' dulybound-mcp presents on the internal call.
pub const MCP_SECRET: &str = "test-mcp-secret-0123456789abcdef0123";
pub const TEST_HOOKS_SECRET: &str = "test-hooks-secret-0123456789abcdef0123";
pub const MCP_ORIGIN: &str = "https://mcp.dulybound.test";
pub const PAYMASTER_NAME: &str = "Paymaster";

/// One person's account at the fake paymaster.
#[derive(Clone, Default)]
pub struct PayAccountState {
    /// What its approvals count against the cap (the backstop).
    pub used: u64,
    /// When the first approval of the window was made.
    pub first_at: Option<i64>,
    /// Approved agreements and what each may cost.
    pub committed: HashMap<String, u64>,
    /// Test credit, in cents.
    pub balance: u64,
}

#[derive(Default)]
pub struct PaymasterState {
    /// The identity provider's key: presentations are verified with it.
    pub idp_key: Option<browserid_core::PublicKey>,
    pub accounts: HashMap<String, PayAccountState>,
    /// People who cannot pay (everyone else can).
    pub cannot_pay: HashSet<String>,
    /// People with an open debt.
    pub in_debt: HashSet<String>,
    /// What needs each person: `{ kind, detail, amount?, agreement?, deadline? }`.
    pub needs: HashMap<String, Vec<Value>>,
    /// The refusal the next approvals get, whatever they ask: `(status, error)`.
    pub refuse: Option<(u16, String)>,
    /// (grantor, agreement, terms) of every approval asked for with a good presentation.
    pub commits_asked: Vec<(String, String, Value)>,
    /// (grantor, amount) of every test credit added.
    pub funds: Vec<(String, u64)>,
    /// The refusal the next fund calls get.
    pub refuse_fund: Option<(u16, String)>,
    pub status_calls: usize,
    /// The listing's hold, in seconds (`None`: no holds offered).
    pub hold_secs: Option<i64>,
    /// The listing says it gives test credit (`None`: it does not say).
    pub test_credit: Option<bool>,
    /// What `GET /api/agreements/<id>` says of an agreement, when a test
    /// sets it. Otherwise one it approved is `approved`, and any other is 404.
    pub views: HashMap<String, Value>,
}

/// Stands in for the paymaster: `/.well-known/paymaster` and the manager
/// calls of agreement-v2, in its shapes. It verifies the four-object
/// presentation for its own origin, reads the ceiling from the `pay:charge`
/// grant presented (refusing the retired `pay:commit` with `no_grant`),
/// counts what is approved against it, and approves an agreement once. It
/// can be taken down.
#[derive(Clone, Default)]
pub struct FakePaymaster {
    pub down: Arc<AtomicBool>,
    pub state: Arc<Mutex<PaymasterState>>,
}

fn refused<T>(status: u16, error: &str) -> Result<T, PayError> {
    Err(PayError::Refused { status, error: error.to_string(), detail: format!("the fake paymaster: {error}") })
}

/// The cap of the `pay:charge` scope inside a grant, in cents, and whether
/// the grant carries `scope` as a plain entry.
fn cap_of(warrant_jws: &str) -> Option<u64> {
    let claims = claims_of(warrant_jws)?;
    fn find(v: &Value) -> Option<u64> {
        match v {
            Value::Object(o) if o.get("scope").and_then(Value::as_str) == Some("pay:charge") => {
                dulybound::limits::parse_money(o.get("cap")?.get("amount")?.as_str()?)
            }
            Value::Object(o) => o.values().find_map(find),
            Value::Array(l) => l.iter().find_map(find),
            _ => None,
        }
    }
    find(&claims)
}

fn claims_of(warrant_jws: &str) -> Option<Value> {
    let payload = warrant_jws.split('.').nth(1)?;
    serde_json::from_slice(&B64.decode(payload).ok()?).ok()
}

fn carries(warrant_jws: &str, scope: &str) -> bool {
    fn find(v: &Value, scope: &str) -> bool {
        match v {
            Value::String(s) => s == scope,
            Value::Object(o) => o.get("scope").and_then(Value::as_str) == Some(scope) || o.values().any(|x| find(x, scope)),
            Value::Array(l) => l.iter().any(|x| find(x, scope)),
            _ => false,
        }
    }
    claims_of(warrant_jws).is_some_and(|c| find(&c, scope))
}

impl FakePaymaster {
    /// Who presents, the ceiling their grant carries, and the grant.
    fn caller(&self, presentation: &str) -> Result<(String, u64, String), PayError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(PayError::Unreachable("the fake paymaster is down".into()));
        }
        let key = self.state.lock().unwrap().idp_key.clone().expect("the fake paymaster knows the identity provider's key");
        let parsed = match AccessPresentation::parse(presentation) {
            Ok(p) => p,
            Err(_) => return refused(401, "verification_failed"),
        };
        let verified = match parsed.verify(PAYMASTER, |_iss| Ok(key.clone())) {
            Ok(v) => v,
            Err(_) => return refused(401, "verification_failed"),
        };
        if verified.grantee != MANAGER {
            return refused(401, "verification_failed");
        }
        let warrant = parsed.warrant.encoded();
        match cap_of(warrant) {
            Some(cap) => Ok((verified.email, cap, warrant.to_string())),
            None => refused(403, "no_grant"),
        }
    }

    pub fn set(&self, grantor: &str, can_pay: bool, _can_be_paid: bool) {
        let mut st = self.state.lock().unwrap();
        match can_pay {
            true => st.cannot_pay.remove(grantor),
            false => st.cannot_pay.insert(grantor.to_string()),
        };
    }

    /// Refuse every approval with this code (`None`: as it normally would).
    pub fn refuse(&self, refusal: Option<(u16, &str)>) {
        self.state.lock().unwrap().refuse = refusal.map(|(s, e)| (s, e.to_string()));
    }

    pub fn used(&self, grantor: &str) -> u64 {
        self.state.lock().unwrap().accounts.get(grantor).map(|a| a.used).unwrap_or(0)
    }

    pub fn commits_asked(&self) -> usize {
        self.state.lock().unwrap().commits_asked.len()
    }

    /// Say this of the agreement from now on: `{ id, state, outcome, refused? }`.
    pub fn view(&self, agreement: &str, state: &str, outcome: Option<&str>) {
        let view = json!({ "id": agreement, "state": state, "outcome": outcome });
        self.state.lock().unwrap().views.insert(agreement.to_string(), view);
    }

    /// The deal ended with nothing charged: it no longer counts against the
    /// backstop (agreement-v2, check 9).
    pub fn ended(&self, agreement: &str) {
        let mut st = self.state.lock().unwrap();
        for account in st.accounts.values_mut() {
            if let Some(total) = account.committed.get(agreement).copied() {
                account.used = account.used.saturating_sub(total);
                account.committed.insert(agreement.to_string(), 0);
            }
        }
    }

    /// Give this person an open debt, or clear it.
    pub fn debt(&self, grantor: &str, open: bool) {
        let mut st = self.state.lock().unwrap();
        match open {
            true => st.in_debt.insert(grantor.to_string()),
            false => st.in_debt.remove(grantor),
        };
    }

    /// What needs this person from now on.
    pub fn needs(&self, grantor: &str, needs: Value) {
        let list = needs.as_array().cloned().unwrap_or_default();
        self.state.lock().unwrap().needs.insert(grantor.to_string(), list);
    }

    pub fn balance(&self, grantor: &str) -> u64 {
        self.state.lock().unwrap().accounts.get(grantor).map(|a| a.balance).unwrap_or(0)
    }

    /// Offer card holds of this length (`None`: none).
    pub fn holds(&self, secs: Option<i64>) {
        self.state.lock().unwrap().hold_secs = secs;
    }
}

impl Paymaster for FakePaymaster {
    fn listing(&self) -> ListingFuture<'_> {
        Box::pin(async move {
            match self.down.load(Ordering::SeqCst) {
                true => Err("the fake paymaster is down".to_string()),
                false => {
                    let st = self.state.lock().unwrap();
                    Ok(PaymasterListing {
                        identity: PAYMASTER_IDENTITY.into(),
                        origin: PAYMASTER.into(),
                        listed_name: Some(PAYMASTER_NAME.into()),
                        fee: Some(100),
                        currencies: vec!["USD".into()],
                        hold_secs: st.hold_secs,
                        test_credit: st.test_credit,
                    })
                }
            }
        })
    }

    fn status<'a>(&'a self, presentation: &'a str) -> PayFuture<'a, AccountStatus> {
        Box::pin(async move {
            let (grantor, cap, warrant) = self.caller(presentation)?;
            let mut st = self.state.lock().unwrap();
            st.status_calls += 1;
            let account = st.accounts.get(&grantor).cloned().unwrap_or_default();
            let mut needs: Vec<Value> = st.needs.get(&grantor).cloned().unwrap_or_default();
            if st.in_debt.contains(&grantor) && !needs.iter().any(|n| n["kind"] == "debt") {
                needs.push(json!({ "kind": "debt", "detail": "An unpaid charge." }));
            }
            let doc = json!({
                "balance": carries(&warrant, "pay:read").then(|| dulybound::limits::decimal(account.balance)),
                "currency": "USD",
                "can_pay": !st.cannot_pay.contains(&grantor),
                "needs": needs,
                "ceiling": { "amount": dulybound::limits::decimal(cap), "currency": "USD", "window": "P1M", "used": dulybound::limits::decimal(account.used), "resets_at": account.first_at.map(|t| t + 30 * 24 * 60 * 60) },
            });
            AccountStatus::from_json(&doc).ok_or_else(|| PayError::Refused { status: 502, error: "bad_answer".into(), detail: "the fake status".into() })
        })
    }

    fn approve<'a>(&'a self, presentation: &'a str, agreement: &'a str, terms: &'a Value) -> PayFuture<'a, Approved> {
        Box::pin(async move {
            let (grantor, cap, _) = self.caller(presentation)?;
            let mut st = self.state.lock().unwrap();
            st.commits_asked.push((grantor.clone(), agreement.to_string(), terms.clone()));
            if let Some((status, error)) = st.refuse.clone() {
                return refused(status, &error);
            }
            let Ok(money) = Money::from_terms(&terms["money"]) else {
                return refused(400, "bad_request");
            };
            if !terms["rest_hash"].is_string() {
                return refused(400, "bad_request");
            }
            if money.v != 2 {
                return refused(410, "escrow_retired");
            }
            let held = money.held();
            if held && st.hold_secs.is_none() {
                return refused(400, "holds_not_offered");
            }
            let hold_secs = st.hold_secs;
            // Approved already: the same answer, and no second hold.
            if st.accounts.get(&grantor).is_some_and(|a| a.committed.contains_key(agreement)) {
                return Ok(Approved { held, hold_expires_at: held.then(|| NOW_FOR_HOLDS + hold_secs.unwrap_or(0)) });
            }
            if st.in_debt.contains(&grantor) {
                return refused(403, "open_debt");
            }
            if st.cannot_pay.contains(&grantor) {
                return refused(402, "payment_failed");
            }
            let account = st.accounts.entry(grantor).or_default();
            if account.used + money.total() > cap {
                return refused(403, "over_ceiling");
            }
            account.used += money.total();
            account.first_at.get_or_insert(chrono::Utc::now().timestamp());
            account.committed.insert(agreement.to_string(), money.total());
            Ok(Approved { held, hold_expires_at: held.then(|| NOW_FOR_HOLDS + hold_secs.unwrap_or(0)) })
        })
    }

    fn fund<'a>(&'a self, presentation: &'a str, amount: u64) -> PayFuture<'a, u64> {
        Box::pin(async move {
            let (grantor, _, warrant) = self.caller(presentation)?;
            if !carries(&warrant, "pay:fund") {
                return refused(403, "no_grant");
            }
            let mut st = self.state.lock().unwrap();
            if let Some((status, error)) = st.refuse_fund.clone() {
                return refused(status, &error);
            }
            st.funds.push((grantor.clone(), amount));
            let account = st.accounts.entry(grantor).or_default();
            account.balance += amount;
            Ok(account.balance)
        })
    }

    /// Public, as agreement-v1 has it: `{ id, state, outcome, refused? }`, no amounts.
    fn agreement<'a>(&'a self, id: &'a str) -> PayFuture<'a, Value> {
        Box::pin(async move {
            if self.down.load(Ordering::SeqCst) {
                return Err(PayError::Unreachable("the fake paymaster is down".into()));
            }
            let st = self.state.lock().unwrap();
            if let Some(view) = st.views.get(id) {
                return Ok(view.clone());
            }
            match st.accounts.values().any(|a| a.committed.contains_key(id)) {
                true => Ok(json!({ "id": id, "state": "approved", "outcome": null })),
                false => refused(404, "not_found"),
            }
        })
    }
}

/// The time a fake hold starts from (the record's test clock).
pub const NOW_FOR_HOLDS: i64 = 1_796_904_000;

/// Keeps what it is asked to send. It can be made to fail.
#[derive(Clone, Default)]
pub struct CapturingMailer {
    pub sent: Arc<Mutex<Vec<Mail>>>,
    pub failing: Arc<AtomicBool>,
    pub tries: Arc<std::sync::atomic::AtomicUsize>,
}

impl Mailer for CapturingMailer {
    fn send<'a>(&'a self, mail: &'a Mail) -> MailFuture<'a> {
        Box::pin(async move {
            self.tries.fetch_add(1, Ordering::SeqCst);
            if self.failing.load(Ordering::SeqCst) {
                return Err("the capturing mailer was told to fail".to_string());
            }
            self.sent.lock().unwrap().push(mail.clone());
            Ok(())
        })
    }
}

/// Stands in for DNSSEC verification. A presentation made by
/// [`presentation`] verifies when it was made for the audience the server
/// expects; the issuer is the address's domain. Any other presentation is
/// verified for real (`browserid_rp::Verifier`, its pinned-key path) under the
/// keys DNSSEC would give: the identity provider's for the handle domain and
/// the site domain, and each registry the test trusts ([`App::trust`]).
#[derive(Clone)]
pub struct StubVerifier {
    pub keys: Arc<Mutex<Vec<(String, browserid_core::PublicKey)>>>,
}

impl PresentationVerifier for StubVerifier {
    fn verify<'a>(&'a self, presentation: &'a str, audience: &'a str) -> VerifyFuture<'a> {
        Box::pin(async move {
            let mut parts = presentation.split('|');
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some("stub"), Some(address), Some(made_for), None) if made_for == audience => Ok(Verified {
                    address: address.to_string(),
                    issuer: address.rsplit('@').next().unwrap_or("").to_lowercase(),
                    grantee: address.to_string(),
                    // What a browser's sign-in presents: the person's own
                    // grant, scoped to `login` (an unscoped stub hid that
                    // Dulybound refused every real sign-in).
                    scopes: vec!["login".to_string()],
                    manager: None,
                }),
                (Some("stub"), ..) => Err("stub: not a presentation for this audience".to_string()),
                _ => {
                    let mut verifier = browserid_rp::Verifier::new(audience).without_status_checks();
                    for (domain, key) in self.keys.lock().unwrap().iter() {
                        verifier = match domain.contains(':') || domain.parse::<std::net::IpAddr>().is_ok() {
                            // A registry, named by its host.
                            true => verifier.trust_issuer(domain.clone(), key.clone()),
                            false => verifier.trust_primary(domain.clone(), key.clone()),
                        };
                    }
                    verifier.verify(presentation).map(Into::into).map_err(|e| format!("presentation invalid: {e:?}"))
                }
            }
        })
    }
}

/// A presentation the stub accepts for `address`, addressed to `audience`.
pub fn presentation(address: &str, audience: &str) -> String {
    format!("stub|{address}|{audience}")
}

pub struct App {
    pub router: Router,
    pub state: Shared,
    /// The record the app reads: a test may change it, or take it down.
    pub indexer: record::FakeIndexer,
    pub paymaster: FakePaymaster,
    pub mailer: CapturingMailer,
    pub verifier: StubVerifier,
    /// Seconds added to the real time on the app's clock.
    pub clock_offset: Arc<AtomicI64>,
}

impl App {
    /// Move the app's clock on by `secs`.
    pub fn advance(&self, secs: i64) {
        self.clock_offset.fetch_add(secs, Ordering::SeqCst);
    }

    /// Trust `key` as the registry at `host`, as DNSSEC would.
    pub fn trust(&self, host: &str, key: browserid_core::PublicKey) {
        self.verifier.keys.lock().unwrap().push((host.to_string(), key));
    }

    /// Set the app's clock to `at` (seconds).
    pub fn set_time(&self, at: i64) {
        self.clock_offset.store(at - chrono::Utc::now().timestamp(), Ordering::SeqCst);
    }
}

pub fn config(dev: bool) -> Config {
    Config {
        bind: String::new(),
        origin: ORIGIN.into(),
        handle_domain: HANDLE_DOMAIN.into(),
        broker_domain: "broker.example".into(),
        idp_key_file: PathBuf::from("/nonexistent"),
        idp_contact: Some("hostmaster@example.org".into()),
        db_path: PathBuf::from("/nonexistent"),
        cookie_parent: None,
        cookie_name: COOKIE.into(),
        indexer: "http://indexer.invalid".into(),
        daemon: "http://daemon.invalid".into(),
        manager_identity: MANAGER.into(),
        manager_key_file: PathBuf::from("/nonexistent"),
        record_audience: RECORD_AUDIENCE.into(),
        relay_audience: RELAY_AUDIENCE.into(),
        paymaster: PAYMASTER.into(),
        resend_key: None,
        mail_from: "Dulybound <requests@dulybound.test>".into(),
        dev,
        agent_keys_key: Some([7u8; 32]),
        mcp_secret: Some(MCP_SECRET.into()),
        mcp_origin: MCP_ORIGIN.into(),
        test_hooks_secret: Some(TEST_HOOKS_SECRET.into()),
    }
}

/// An app over the tests' record (`record::Canned::tests_record`).
pub fn app(dev: bool) -> App {
    app_with(dev, Store::open_in_memory().unwrap(), record::Canned::tests_record())
}

/// An app over the given database and record.
pub fn app_with(dev: bool, store: Store, canned: record::Canned) -> App {
    app_with_config(config(dev), store, canned)
}

/// An app with the given configuration (the managed-agents tests point its
/// broker at a loopback fake).
pub fn app_with_config(config: Config, store: Store, canned: record::Canned) -> App {
    let indexer = record::FakeIndexer::new(canned);
    let paymaster = FakePaymaster::default();
    // The link the screen table's example path names: open, from a hiring agent.
    store
        .create_connect_link(
            SAMPLE_CODE,
            "Claude Code on a test machine",
            "Scout",
            "hiring",
            &json!({ "budget": 50_000, "single_deal": 40_000, "min_rating": 80 }),
            &KeyPair::generate().public_key().to_string(),
            900,
        )
        .unwrap();
    let keypair = KeyPair::generate();
    paymaster.state.lock().unwrap().idp_key = Some(keypair.public_key());
    let mailer = CapturingMailer::default();
    // One key issues for the handle domain and for the site's (the manager's).
    let site_domain = config.origin.split("://").last().unwrap_or_default().to_string();
    let verifier = StubVerifier {
        keys: Arc::new(Mutex::new(vec![(config.handle_domain.clone(), keypair.public_key()), (site_domain, keypair.public_key())])),
    };
    let clock_offset = Arc::new(AtomicI64::new(0));
    let offset = clock_offset.clone();
    let state: Shared = Arc::new(
        AppState::with_parts(
            store,
            config,
            keypair,
            ManagerKeys::generate(),
            Box::new(verifier.clone()),
            Box::new(indexer.clone()),
            Box::new(paymaster.clone()),
        )
        .unwrap()
        .with_mailer(Box::new(mailer.clone()))
        .with_clock(Arc::new(move || chrono::Utc::now().timestamp() + offset.load(Ordering::SeqCst))),
    );
    App { router: build_router(state.clone()), state, indexer, paymaster, mailer, verifier, clock_offset }
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Reply {
    pub fn header(&self, name: header::HeaderName) -> &str {
        self.headers.get(name).map(|v| v.to_str().unwrap()).unwrap_or("")
    }
    pub fn location(&self) -> &str {
        self.header(header::LOCATION)
    }
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
}

pub async fn send(app: &App, request: Request<Body>) -> Reply {
    let res = app.router.clone().oneshot(request).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    Reply { status, headers, body: String::from_utf8(body.to_vec()).unwrap() }
}

/// A signed-in browser: its cookie header and its session's CSRF value.
#[derive(Clone)]
pub struct Browser {
    pub cookie: String,
    pub csrf: String,
}

fn with_cookie(mut builder: axum::http::request::Builder, browser: Option<&Browser>) -> axum::http::request::Builder {
    if let Some(b) = browser {
        builder = builder.header(header::COOKIE, &b.cookie);
    }
    builder
}

pub async fn get(app: &App, path: &str, browser: Option<&Browser>) -> Reply {
    send(app, with_cookie(Request::get(path), browser).body(Body::empty()).unwrap()).await
}

/// POST a form. The body is sent as given: the test decides whether it carries `csrf`.
pub async fn post_form(app: &App, path: &str, browser: Option<&Browser>, body: &str) -> Reply {
    let req = with_cookie(Request::post(path), browser)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(app, req).await
}

/// POST JSON, with `csrf` (when given) in the CSRF header.
pub async fn post_json(app: &App, path: &str, browser: Option<&Browser>, csrf: Option<&str>, body: Value) -> Reply {
    let mut builder = with_cookie(Request::post(path), browser).header(header::CONTENT_TYPE, "application/json");
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    send(app, builder.body(Body::from(body.to_string())).unwrap()).await
}

/// The `name=value` of the session cookie a reply set.
pub fn session_cookie(reply: &Reply) -> Option<String> {
    reply
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|v| v.starts_with(&format!("{COOKIE}=")))
        .map(|v| v.split(';').next().unwrap().to_string())
}

/// Sign in through the real route, with a presentation the stub accepts.
pub async fn sign_in(app: &App, address: &str) -> Browser {
    let reply = post_json(
        app,
        "/session/from-presentation",
        None,
        None,
        json!({ "presentation": presentation(address, ORIGIN) }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    Browser {
        cookie: session_cookie(&reply).expect("a session cookie"),
        csrf: reply.json()["csrf"].as_str().unwrap().to_string(),
    }
}

/// Sign in and choose a handle, both through the real routes.
pub async fn sign_in_with_handle(app: &App, address: &str, handle: &str) -> Browser {
    let browser = sign_in(app, address).await;
    let reply = post_form(
        app,
        "/welcome/handle",
        Some(&browser),
        &format!("csrf={}&handle={handle}&show_domain=1", browser.csrf),
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    browser
}

/// The session id inside a browser's cookie.
pub fn session_id(browser: &Browser) -> &str {
    browser.cookie.split_once('=').unwrap().1
}
