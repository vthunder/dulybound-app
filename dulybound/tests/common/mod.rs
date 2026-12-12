//! Shared by the integration tests: the real router booted in-process (no
//! listener, no network), with presentation verification stubbed and the
//! indexer replaced by an in-process fake (`record`).
#![allow(dead_code)]

pub mod record;

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use browserid_core::keys::KeyPair;
use dulybound::config::{Config, ManagerKeys};
use dulybound::manager::{ListingFuture, Paymaster, PaymasterListing};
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

/// Stands in for the paymaster's `/.well-known/paymaster`. It can be taken down.
#[derive(Clone, Default)]
pub struct FakePaymaster {
    pub down: Arc<std::sync::atomic::AtomicBool>,
}

impl Paymaster for FakePaymaster {
    fn listing(&self) -> ListingFuture<'_> {
        Box::pin(async move {
            match self.down.load(std::sync::atomic::Ordering::SeqCst) {
                true => Err("the fake paymaster is down".to_string()),
                false => Ok(PaymasterListing { identity: PAYMASTER_IDENTITY.into(), origin: PAYMASTER.into() }),
            }
        })
    }
}

/// Stands in for DNSSEC verification. A presentation made by
/// [`presentation`] verifies when it was made for the audience the server
/// expects; anything else is refused. The issuer is the address's domain.
pub struct StubVerifier;

impl PresentationVerifier for StubVerifier {
    fn verify<'a>(&'a self, presentation: &'a str, audience: &'a str) -> VerifyFuture<'a> {
        Box::pin(async move {
            let mut parts = presentation.split('|');
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some("stub"), Some(address), Some(made_for), None) if made_for == audience => Ok(Verified {
                    address: address.to_string(),
                    issuer: address.rsplit('@').next().unwrap_or("").to_lowercase(),
                }),
                _ => Err("stub: not a presentation for this audience".to_string()),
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
        indexer: "http://indexer.invalid".into(),
        manager_identity: MANAGER.into(),
        manager_key_file: PathBuf::from("/nonexistent"),
        record_audience: RECORD_AUDIENCE.into(),
        relay_audience: RELAY_AUDIENCE.into(),
        paymaster: PAYMASTER.into(),
        dev,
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
    let state: Shared = Arc::new(
        AppState::with_parts(
            store,
            config,
            KeyPair::generate(),
            ManagerKeys::generate(),
            Box::new(StubVerifier),
            Box::new(indexer.clone()),
            Box::new(paymaster.clone()),
        )
        .unwrap(),
    );
    App { router: build_router(state.clone()), state, indexer, paymaster }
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
