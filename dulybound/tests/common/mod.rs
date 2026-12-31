//! Shared by the integration tests: the real router booted in-process (no
//! listener, no network), with presentation verification stubbed and the
//! indexer replaced by an in-process fake (`record`).
#![allow(dead_code)]

pub mod record;
pub mod world;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use browserid_core::keys::KeyPair;
use dulybound::config::{Config, ManagerKeys};
use dulybound::error::AppError;
use dulybound::mail::{Mail, MailFuture, Mailer};
use dulybound::store::Store;
use dulybound::verify::{PresentationVerifier, Verified, VerifyFuture};
use dulybound::{build_router, AppState, Shared};
use serde_json::{json, Value};
use tower::ServiceExt;

pub const ORIGIN: &str = "https://dulybound.test";
pub const HANDLE_DOMAIN: &str = "users.dulybound.test";
pub const COOKIE: &str = "__Host-dulybound_session";
/// The connect link every test app starts with (`screens.rs` names it).
pub const SAMPLE_CODE: &str = "7Q4-M2K";
pub const MANAGER: &str = "manager@dulybound.test";
pub const RECORD_AUDIENCE: &str = "https://record.test";
pub const RELAY_AUDIENCE: &str = "https://relay.test";
/// The paymaster this server is configured with, its pages and its name: all
/// the app knows of it is the card it lists on the record.
pub const PAYMASTER_IDENTITY: &str = "paymaster@pay.test";
pub const PAYMASTER_PAGES: &str = "https://pay.test";
/// What the tests' dulybound-mcp presents on the internal call.
pub const MCP_SECRET: &str = "test-mcp-secret-0123456789abcdef0123";
pub const MCP_SECRET_OLD: &str = "the-one-before-it-0123456789abcdef";
pub const TEST_HOOKS_SECRET: &str = "test-hooks-secret-0123456789abcdef0123";
pub const MCP_ORIGIN: &str = "https://mcp.dulybound.test";
pub const PAYMASTER_NAME: &str = "Paymaster";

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
    /// What was revoked at the identity provider: the sign-ins of these
    /// addresses (a stub presentation is revocable at [`sign_in_ref`]).
    pub revoked: Arc<Mutex<Vec<browserid_core::StatusRef>>>,
}

/// Where a stub sign-in of `address` may be revoked.
pub fn sign_in_ref(address: &str) -> browserid_core::StatusRef {
    browserid_core::StatusRef { uri: format!("https://broker.example/{address}"), idx: 1 }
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
                    holder: "br000000.stub".to_string(),
                    status_refs: vec![sign_in_ref(address)],
                }),
                (Some("unavailable"), ..) => Err(AppError::Unavailable("Try again in a moment.".into())),
                (Some("stub"), ..) => Err(AppError::InvalidPresentation("stub: not a presentation for this audience".into())),
                _ => {
                    let mut verifier = browserid_rp::Verifier::new(audience).without_status_checks();
                    for (domain, key) in self.keys.lock().unwrap().iter() {
                        verifier = match domain.contains(':') || domain.parse::<std::net::IpAddr>().is_ok() {
                            // A registry, named by its host.
                            true => verifier.trust_issuer(domain.clone(), key.clone()),
                            false => verifier.trust_primary(domain.clone(), key.clone()),
                        };
                    }
                    verifier.verify(presentation).map(Into::into).map_err(|e| AppError::InvalidPresentation(e.to_string()))
                }
            }
        })
    }

    fn revoked<'a>(&'a self, refs: &'a [browserid_core::StatusRef]) -> dulybound::verify::RevokedFuture<'a> {
        Box::pin(async move { refs.iter().filter(|r| self.revoked.lock().unwrap().contains(r)).cloned().collect() })
    }
}

/// One bit of a list, by its published token: is it set?
pub async fn listed(app: &App, status: &browserid_core::StatusRef) -> bool {
    assert_eq!(status.uri, format!("https://{HANDLE_DOMAIN}/.well-known/browserid-status"));
    let reply = get(app, "/.well-known/browserid-status", None).await;
    assert_eq!(reply.status, StatusCode::OK);
    let token = browserid_core::StatusListToken::parse(reply.body.trim()).unwrap();
    token.verify(&app.state.keypair.public_key(), &status.uri).unwrap();
    assert!(token.claims().iss == HANDLE_DOMAIN && token.is_fresh(0));
    token.is_revoked(status.idx)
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
        service_brokers: Vec::new(),
        idp_key_file: PathBuf::from("/nonexistent"),
        idp_contact: Some("hostmaster@example.org".into()),
        db_path: PathBuf::from("/nonexistent"),
        indexer: "http://indexer.invalid".into(),
        manager_identity: MANAGER.into(),
        manager_provider: None,
        manager_key_file: PathBuf::from("/nonexistent"),
        record_url: "http://127.0.0.1:9".into(),
        record_audience: RECORD_AUDIENCE.into(),
        relay_audience: RELAY_AUDIENCE.into(),
        paymaster: PAYMASTER_IDENTITY.into(),
        adjudicator: record::JUDGE.into(),
        paymaster_pages: None,
        resend_key: None,
        mail_from: "Dulybound <requests@dulybound.test>".into(),
        dev,
        agent_keys_key: Some([7u8; 32]),
        mcp_secret: Some(MCP_SECRET.into()),
        mcp_secret_old: Some(MCP_SECRET_OLD.into()),
        mcp_origin: MCP_ORIGIN.into(),
        test_hooks_secret: Some(TEST_HOOKS_SECRET.into()),
        caps: Default::default(),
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
    let mailer = CapturingMailer::default();
    // One key issues for the handle domain and for the site's (the manager's).
    let site_domain = config.origin.split("://").last().unwrap_or_default().to_string();
    let verifier = StubVerifier {
        keys: Arc::new(Mutex::new(vec![(config.handle_domain.clone(), keypair.public_key()), (site_domain, keypair.public_key())])),
        revoked: Arc::default(),
    };
    let clock_offset = Arc::new(AtomicI64::new(0));
    indexer.read_on(clock_offset.clone());
    let offset = clock_offset.clone();
    let state: Shared = Arc::new(
        AppState::with_parts(
            store,
            config,
            keypair,
            ManagerKeys::generate(),
            Box::new(verifier.clone()),
            Box::new(indexer.clone()),
        )
        .unwrap()
        .with_mailer(Box::new(mailer.clone()))
        .with_clock(Arc::new(move || chrono::Utc::now().timestamp() + offset.load(Ordering::SeqCst))),
    );
    App { router: build_router(state.clone()), state, indexer, mailer, verifier, clock_offset }
}

/// My agents, and after it the page of every agent it lists: all a person
/// can see of their agents, for a test that looks for one thing among it.
pub async fn agents_pages(app: &App, browser: &Browser) -> Reply {
    let mut list = get(app, "/my/agents", Some(browser)).await;
    let ids: Vec<String> = list
        .body
        .split("<a class=\"li row\" href=\"/my/agents/")
        .skip(1)
        .filter_map(|r| r.split('"').next())
        .map(str::to_string)
        .collect();
    for id in ids {
        list.body.push_str(&get(app, &format!("/my/agents/{id}"), Some(browser)).await.body);
    }
    list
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
    let asked = format!("{} {}", request.method(), request.uri());
    let res = app.router.clone().oneshot(request).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let reply = Reply { status, headers, body: String::from_utf8(body.to_vec()).unwrap() };
    keep_page(&asked, &reply);
    reply
}

/// With `DULYBOUND_KEEP_PAGES=<folder>`, every page a test is shown is also
/// written there, named after the test and the request: the app's pages in
/// every state the tests reach, for bringing the design canvas up to date
/// (`scripts/canvas-from-pages.py`).
fn keep_page(asked: &str, reply: &Reply) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let Ok(folder) = std::env::var("DULYBOUND_KEEP_PAGES") else { return };
    if !reply.header(header::CONTENT_TYPE).starts_with("text/html") {
        return;
    }
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect::<String>();
    let test = std::thread::current().name().map(clean).unwrap_or_default();
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let exe = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| clean(&s.to_string_lossy()))).unwrap_or_default();
    let name = format!("{}__{test}__{n:04}__{}__{}.html", exe.split('-').next().unwrap_or_default(), reply.status.as_u16(), clean(&asked.chars().take(80).collect::<String>()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(std::path::Path::new(&folder).join(name), &reply.body).unwrap();
}

/// A signed-in browser: its cookie header and its session's CSRF value.
#[derive(Clone)]
pub struct Browser {
    pub cookie: String,
    pub csrf: String,
}

pub fn with_cookie(mut builder: axum::http::request::Builder, browser: Option<&Browser>) -> axum::http::request::Builder {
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
        // (In dev mode it goes without the prefix.)
        .find(|v| v.starts_with(&format!("{COOKIE}=")) || v.starts_with("dulybound_session="))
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

/// PKCE's S256 of `verifier`.
pub fn challenge(verifier: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
}

/// The identity provider's page finds out who is signed in, as its script
/// does: a trip to the site, and the code it comes back with traded.
pub async fn ticket(app: &App, browser: Option<&Browser>) -> Reply {
    let back = get(app, &format!("/device-authorize/from-app?challenge={}", challenge("kept in the page")), browser).await;
    assert_eq!(back.status, StatusCode::SEE_OTHER, "{}", back.body);
    let code = back.location().strip_prefix(&format!("https://{HANDLE_DOMAIN}/device-authorize#")).expect("back to the page").trim_start_matches("code=").to_string();
    post_json(app, "/device-authorize/ticket", None, None, json!({ "code": code, "verifier": "kept in the page" })).await
}

/// Ask for certs with a ticket.
pub async fn device_cert(app: &App, ticket: &str, body: Value) -> Reply {
    let req = Request::post("/device_cert").header(header::CONTENT_TYPE, "application/json").header("x-dulybound-ticket", ticket);
    send(app, req.body(Body::from(body.to_string())).unwrap()).await
}

/// The session id inside a browser's cookie.
pub fn session_id(browser: &Browser) -> &str {
    browser.cookie.split_once('=').unwrap().1
}
