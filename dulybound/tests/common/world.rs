//! The world the agent and money tests run in: the app, and on a loopback
//! port, in the shapes the real ones have, the broker's provision endpoints
//! (with the test standing in for the person's wallet) and the registry's
//! manager lane. Moved here from `tests/agents.rs` so `tests/money.rs` can
//! take the same trip to the wallet.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use browserid_agent::manager::request_proof;
use browserid_agent::{DeviceAgent, DeviceCredential};
use browserid_core::chain::{object_hash, AgentRegistration, ChainPresentation, MANAGE_AGENTS};
use browserid_core::device::{Binding, DeviceCert, HolderMatcher, Warrant};
use browserid_core::{KeyPair, Purpose, ScopeEntry, StatusRef};
use dulybound::manager::MANAGER_HOLDER;
use dulybound::store::Store;
use serde_json::{json, Value};

use super::*;

// --------------------------------------------------------------------------
// The fake broker and registry
// --------------------------------------------------------------------------

pub enum Answer {
    Pending,
    Denied,
    Completed(Vec<Value>),
    Delivered,
}

pub struct Fake {
    /// `127.0.0.1:<port>`
    pub domain: String,
    pub base: String,
    pub registry: KeyPair,
    pub status_uri: String,
    /// Provision requests by code: the body filed, and the person's answer.
    pub requests: Mutex<Vec<(String, Value, Answer)>>,
    /// Registrations by `grantor|manager|agent`.
    pub registrations: Mutex<HashMap<String, String>>,
    /// Agents cut off at the registry.
    pub retired: Mutex<HashSet<String>>,
    /// The person withdrew the manager grant at the registry.
    pub grant_withdrawn: AtomicBool,
    /// The registry answers 503 to everything.
    pub registry_down: AtomicBool,
    /// It takes no agent it has not registered before.
    pub registry_full: AtomicBool,
    /// The bits set on its list: what each retired registration carried.
    pub bits: Mutex<HashSet<u64>>,
    /// Milliseconds `register` takes before it acts, and `retire` after.
    pub slow_register: std::sync::atomic::AtomicU64,
    pub slow_retire: std::sync::atomic::AtomicU64,
    /// Something in front of it answers 404 to everything.
    pub proxy_404: AtomicBool,
    /// The deals the record says are gone; it stands on this port too.
    pub gone: Mutex<HashSet<String>>,
    /// (path, body) of every registry call that passed the lane checks.
    pub calls: Mutex<Vec<(String, Value)>>,
}

pub async fn provision_request(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    // The broker's own checks on a request for a grantee that holds its certs.
    let mut fields: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["grantee", "grantee_holder", "grantor", "grants", "label", "message", "provisioning_pubkey"]);
    browserid_core::PublicKey::parse(body["provisioning_pubkey"].as_str().unwrap()).unwrap();
    let grants = body["grants"].as_array().unwrap();
    assert!((1..=10).contains(&grants.len()));
    for grant in grants {
        let scopes: Vec<ScopeEntry> = serde_json::from_value(grant["scopes"].clone()).unwrap();
        assert!((1..=32).contains(&scopes.len()));
    }
    let mut requests = f.requests.lock().unwrap();
    let code = format!("code-{}", requests.len() + 1);
    requests.push((code.clone(), body, Answer::Pending));
    (
        StatusCode::OK,
        Json(json!({
            "code": code,
            "verification_uri_complete": format!("{}/agent-provision?code={code}", f.base),
            "user_code": "WXYZ-1234",
            "expires_in": 900,
            "interval": 5,
        })),
    )
}

pub async fn provision_poll(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let mut requests = f.requests.lock().unwrap();
    let Some(entry) = requests.iter_mut().find(|r| r.0 == body["code"]) else {
        return (StatusCode::GONE, Json(json!({ "status": "expired" })));
    };
    match std::mem::replace(&mut entry.2, Answer::Delivered) {
        Answer::Pending => {
            entry.2 = Answer::Pending;
            (StatusCode::OK, Json(json!({ "status": "pending" })))
        }
        Answer::Denied => (StatusCode::OK, Json(json!({ "status": "denied" }))),
        // Delivered once.
        Answer::Completed(grants) => (StatusCode::OK, Json(json!({ "status": "completed", "grants": grants }))),
        Answer::Delivered => (StatusCode::GONE, Json(json!({ "status": "expired" }))),
    }
}

/// The manager's lane, as registry-api-v1 §5.7 states it: no session, the
/// auth cert in the body, a `Proof` header by that cert's key over the exact
/// body bytes, for this endpoint.
pub fn check_lane(f: &Fake, headers: &HeaderMap, path: &str, body: &str) -> (Value, DeviceCert) {
    let v: Value = serde_json::from_str(body).unwrap();
    let cert = DeviceCert::parse(v["device_cert"].as_str().unwrap()).unwrap();
    assert_eq!(cert.purpose(), Purpose::Authentication, "the body carries the AUTH cert");
    assert!(headers.get("authorization").is_none(), "no session on the manager's lane");
    let proof = headers.get("proof").expect("Proof header").to_str().unwrap();
    let parts: Vec<&str> = proof.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&B64.decode(parts[0]).unwrap()).unwrap();
    let claims: Value = serde_json::from_slice(&B64.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(header["typ"], "browserid-registry-proof-v1");
    assert_eq!(header["alg"], cert.public_key().algorithm().jws_alg());
    assert_eq!(header["kid"], cert.public_key().kid(), "kid names the auth cert's key");
    cert.public_key()
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &B64.decode(parts[2]).unwrap())
        .expect("the proof is signed by the auth cert's key");
    assert_eq!(claims["htm"], "POST");
    assert_eq!(claims["htu"], format!("{}{path}", f.base));
    assert_eq!(claims["bh"].as_str().unwrap(), object_hash(body).trim_start_matches("sha256:"), "bh binds the body");
    assert!((claims["iat"].as_i64().unwrap() - chrono::Utc::now().timestamp()).abs() <= 300);
    assert!(!claims["jti"].as_str().unwrap().is_empty());
    // The manager is the one this server says it is, on its one holder.
    assert!(cert.authorizes_identity(MANAGER));
    assert_eq!(cert.holder().as_str(), MANAGER_HOLDER);
    assert_eq!(cert.iss(), "dulybound.test");
    f.calls.lock().unwrap().push((path.to_string(), v.clone()));
    (v, cert)
}

pub fn refusal(status: StatusCode, error: &str, reason: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": error, "reason": reason, "error_description": "refused by the fake registry" })))
}

pub async fn registry_register(State(f): State<Arc<Fake>>, headers: HeaderMap, body: String) -> (StatusCode, Json<Value>) {
    if f.registry_down.load(Ordering::SeqCst) {
        return refusal(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "down");
    }
    let (v, cert) = check_lane(&f, &headers, "/api/v1/agents/register", &body);
    tokio::time::sleep(std::time::Duration::from_millis(f.slow_register.load(Ordering::SeqCst))).await;
    let mut fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    let renew = v["renew"].as_bool() == Some(true);
    assert!(fields == ["agent", "device_cert", "warrant"] || renew && fields == ["agent", "device_cert", "renew", "warrant"], "{fields:?}");
    let grant = Warrant::parse(v["warrant"].as_str().unwrap()).unwrap();
    let g = grant.claims();
    assert!(cert.authorizes_identity(&g.grantee), "the cert names the grant's grantee");
    assert!(g.scopes.iter().any(|s| s.scope() == MANAGE_AGENTS), "the grant may be passed on");
    if f.grant_withdrawn.load(Ordering::SeqCst) {
        return refusal(StatusCode::UNPROCESSABLE_ENTITY, "invalid_warrant", "grant_not_live");
    }
    let agent = v["agent"].as_str().unwrap();
    let key = format!("{}|{}|{agent}", g.grantor, g.grantee);
    // As the registry does: one that was cut off or retired is registered
    // again, on a new bit, only when that is asked for.
    if f.retired.lock().unwrap().contains(&key) {
        if !renew {
            return refusal(StatusCode::CONFLICT, "conflict", "agent_revoked");
        }
        f.retired.lock().unwrap().remove(&key);
        f.registrations.lock().unwrap().remove(&key);
    }
    let mut regs = f.registrations.lock().unwrap();
    if f.registry_full.load(Ordering::SeqCst) && !regs.contains_key(&key) {
        let said = json!({ "error": "forbidden", "reason": "registration_refused", "error_description": "at most 256 agents are registered under one manager" });
        return (StatusCode::FORBIDDEN, Json(said));
    }
    let next = 77 + (regs.len() + f.bits.lock().unwrap().len()) as u64;
    let registration = regs
        .entry(key)
        .or_insert_with(|| {
            AgentRegistration::create(
                "127.0.0.1",
                &g.grantor,
                &g.grantee,
                agent,
                StatusRef { uri: f.status_uri.clone(), idx: next },
                &f.registry,
            )
            .unwrap()
            .encoded()
            .to_string()
        })
        .clone();
    (StatusCode::OK, Json(json!({ "registration": registration })))
}

pub async fn registry_retire(State(f): State<Arc<Fake>>, headers: HeaderMap, body: String) -> Response {
    if f.registry_down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if f.proxy_404.load(Ordering::SeqCst) {
        return (StatusCode::NOT_FOUND, "<h1>Not found</h1>").into_response();
    }
    let (v, cert) = check_lane(&f, &headers, "/api/v1/agents/retire", &body);
    let mut fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["agent", "device_cert", "grantor", "manager"]);
    assert!(cert.authorizes_identity(v["manager"].as_str().unwrap()));
    let key = format!("{}|{}|{}", v["grantor"].as_str().unwrap(), v["manager"].as_str().unwrap(), v["agent"].as_str().unwrap());
    // As the registry does: a registration it never made is not found.
    if !f.registrations.lock().unwrap().contains_key(&key) {
        return refusal(StatusCode::NOT_FOUND, "not_found", "no such registration").into_response();
    }
    f.revoke(&key);
    tokio::time::sleep(std::time::Duration::from_millis(f.slow_retire.load(Ordering::SeqCst))).await;
    StatusCode::NO_CONTENT.into_response()
}

impl Fake {
    /// Set the bit of the registration held under `key`: what a retire does,
    /// and the owner's cut-off on their account page.
    pub fn revoke(&self, key: &str) {
        if let Some(jws) = self.registrations.lock().unwrap().get(key) {
            self.bits.lock().unwrap().insert(AgentRegistration::parse(jws).unwrap().claims().status.idx);
        }
        self.retired.lock().unwrap().insert(key.to_string());
    }

    /// Whether a verifier takes this registration as live.
    pub fn live(&self, registration: &str) -> bool {
        !self.bits.lock().unwrap().contains(&AgentRegistration::parse(registration).unwrap().claims().status.idx)
    }
}

async fn record_gone(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> Json<Value> {
    let gone = f.gone.lock().unwrap();
    let asked: Vec<&str> = body["deals"].as_array().unwrap().iter().map(|d| d.as_str().unwrap()).collect();
    assert!(asked.len() <= 200);
    // It may say more than it was asked.
    Json(json!({ "gone": gone.iter().collect::<Vec<_>>(), "time_ms": 0 }))
}

pub async fn start_fake() -> Arc<Fake> {
    // The registry stands on this machine, and is asked as a public one is.
    browserid_verifier::testing::reach_local_hosts();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let domain = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let base = format!("http://{domain}");
    let fake = Arc::new(Fake {
        status_uri: format!("{base}/.well-known/browserid-status"),
        domain,
        base,
        registry: KeyPair::generate(),
        requests: Mutex::new(Vec::new()),
        registrations: Mutex::new(HashMap::new()),
        retired: Mutex::new(HashSet::new()),
        grant_withdrawn: AtomicBool::new(false),
        registry_down: AtomicBool::new(false),
        registry_full: AtomicBool::new(false),
        bits: Mutex::default(),
        slow_register: Default::default(),
        slow_retire: Default::default(),
        proxy_404: AtomicBool::new(false),
        gone: Mutex::default(),
        calls: Mutex::new(Vec::new()),
    });
    let router = Router::new()
        .route("/agent-provision/request", post(provision_request))
        .route("/agent-provision/poll", post(provision_poll))
        .route("/api/v1/agents/register", post(registry_register))
        .route("/api/v1/agents/retire", post(registry_retire))
        .route("/v1/gone", post(record_gone))
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    fake
}

// --------------------------------------------------------------------------
// The world: the app, the fake, and the app on a loopback port for the SDK
// --------------------------------------------------------------------------

pub struct World {
    pub app: App,
    pub fake: Arc<Fake>,
    /// The app itself, served: where the agent SDK mints its access certs.
    pub served: String,
}

impl World {
    /// What the background task does as soon as an agent is stopped.
    pub async fn retire(&self) {
        dulybound::manager::retire_due(&self.app.state).await;
    }
}

pub async fn world() -> World {
    world_with(|_| {}).await
}

/// With these caps changed.
pub async fn world_with(change: impl FnOnce(&mut dulybound::config::Caps)) -> World {
    let fake = start_fake().await;
    let mut config = config(false);
    change(&mut config.caps);
    config.broker_domain = fake.domain.clone();
    config.record_url = fake.base.clone();
    let app = app_with_config(config, Store::open_in_memory().unwrap(), record::Canned::tests_record());
    // The registry signs registrations under its host name.
    app.trust("127.0.0.1", fake.registry.public_key());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let served = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let router = app.router.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    World { app, fake, served }
}

/// The person's wallet: a config key, and the config cert this identity
/// provider issued for it.
pub struct Wallet {
    pub config: KeyPair,
    pub config_cert: String,
    pub next_idx: Mutex<u64>,
}

pub async fn wallet(app: &App, browser: &Browser) -> Wallet {
    let (device, config) = (KeyPair::generate(), KeyPair::generate());
    let body = json!({
        "device_pubkey": device.public_key().to_typed(),
        "config_pubkey": config.public_key().to_typed(),
        // The wallet is the broker's window: the only place the certs go.
        "return_origin": app.state.config.broker_origin(),
    });
    let ticket = ticket(app, Some(browser)).await.json()["ticket"].as_str().expect("a ticket").to_string();
    let reply = device_cert(app, &ticket, body).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    Wallet { config, config_cert: reply.json()["config_cert"].as_str().unwrap().to_string(), next_idx: Mutex::new(1) }
}

impl Wallet {
    /// Sign every grant of the request filed under `code`, as the broker's
    /// page does when the person allows it: all of them, or none.
    pub fn allow(&self, fake: &Fake, code: &str) {
        self.allow_at(fake, code, &fake.status_uri);
    }

    /// The same, signed as the broker's page signed until 2026-12-14: in the
    /// retired `browserid-warrant-v1` format, holder at the top level.
    pub fn allow_v1(&self, fake: &Fake, code: &str) {
        self.sign_all(fake, code, &fake.status_uri, true);
    }

    /// The same, with the grants living at the registry `status_uri` names.
    pub fn allow_at(&self, fake: &Fake, code: &str, status_uri: &str) {
        self.sign_all(fake, code, status_uri, false);
    }

    /// One `warrant~config_cert` in the retired v1 format.
    pub fn v1_pair(&self, grantor: &str, grantee: &str, holder: &str, audience: &str, scopes: Vec<String>) -> String {
        let warrant = Warrant::create(
            grantor,
            grantee,
            HolderMatcher::new(holder).unwrap(),
            audience,
            scopes,
            chrono::Duration::days(90),
            &self.config,
            Some(StatusRef { uri: "https://registry.example/status/1".into(), idx: 1 }),
        )
        .unwrap();
        format!("{}~{}", warrant.encoded(), self.config_cert)
    }

    /// One `warrant~config_cert` in the current format, with these scopes.
    pub fn pair(&self, fake: &Fake, grantor: &str, audience: &str, scopes: Value) -> String {
        let mut idx = self.next_idx.lock().unwrap();
        *idx += 1;
        let warrant = Warrant::create_v2(
            grantor,
            crate::common::MANAGER,
            Binding::Holder { matcher: HolderMatcher::new("svc.dulybound-manager").unwrap() },
            audience,
            serde_json::from_value(scopes).unwrap(),
            chrono::Duration::days(90),
            &self.config,
            StatusRef { uri: fake.status_uri.clone(), idx: *idx },
        )
        .unwrap();
        format!("{}~{}", warrant.encoded(), self.config_cert)
    }

    fn sign_all(&self, fake: &Fake, code: &str, status_uri: &str, v1: bool) {
        let mut requests = fake.requests.lock().unwrap();
        let entry = requests.iter_mut().find(|r| r.0 == code).expect("a filed request");
        let body = &entry.1;
        let grants = body["grants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|grant| {
                let mut idx = self.next_idx.lock().unwrap();
                *idx += 1;
                if v1 {
                    let scopes: Vec<String> = grant["scopes"].as_array().unwrap().iter()
                        .map(|s| s.as_str().map(str::to_string).unwrap_or_else(|| s["scope"].as_str().unwrap().to_string()))
                        .collect();
                    let pair = self.v1_pair(body["grantor"].as_str().unwrap(), body["grantee"].as_str().unwrap(), body["grantee_holder"].as_str().unwrap(), grant["audience"].as_str().unwrap(), scopes);
                    return json!({ "audience": grant["audience"], "warrant": pair });
                }
                let warrant = Warrant::create_v2(
                    body["grantor"].as_str().unwrap(),
                    body["grantee"].as_str().unwrap(),
                    Binding::Holder { matcher: HolderMatcher::new(body["grantee_holder"].as_str().unwrap()).unwrap() },
                    grant["audience"].as_str().unwrap(),
                    serde_json::from_value(grant["scopes"].clone()).unwrap(),
                    chrono::Duration::days(90),
                    &self.config,
                    StatusRef { uri: status_uri.to_string(), idx: *idx },
                )
                .unwrap();
                json!({ "audience": grant["audience"], "warrant": format!("{}~{}", warrant.encoded(), self.config_cert) })
            })
            .collect();
        entry.2 = Answer::Completed(grants);
    }

    pub fn decline(&self, fake: &Fake, code: &str) {
        let mut requests = fake.requests.lock().unwrap();
        requests.iter_mut().find(|r| r.0 == code).unwrap().2 = Answer::Denied;
    }
}

/// The trip to the wallet, whole: the page asks, the person allows, the page
/// learns of it. Returns the code of the request filed.
pub async fn allow_dulybound(w: &World, browser: &Browser, wallet: &Wallet) -> String {
    let filed = post_json(&w.app, "/api/grants/request", Some(browser), Some(&browser.csrf), json!({})).await;
    assert_eq!(filed.status, StatusCode::OK, "{}", filed.body);
    let code = filed.json()["code"].as_str().unwrap().to_string();
    wallet.allow(&w.fake, &code);
    let polled = post_json(&w.app, "/api/grants/poll", Some(browser), Some(&browser.csrf), json!({})).await;
    assert_eq!(polled.json()["status"], "allowed", "{}", polled.body);
    code
}

/// A person with a handle who has allowed Dulybound.
pub async fn person(w: &World, address: &str, handle: &str) -> (Browser, Wallet) {
    let browser = sign_in_with_handle(&w.app, address, handle).await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(w, &browser, &wallet).await;
    (browser, wallet)
}

// --------------------------------------------------------------------------
// The agent
// --------------------------------------------------------------------------

pub struct TestAgent {
    pub key: KeyPair,
    pub code: String,
    /// The link's path on this site.
    pub link: String,
}

pub fn hiring_wants() -> Value {
    json!({ "budget": "500.00", "single_deal": "200.00", "min_rating": 80 })
}

pub async fn api(app: &App, path: &str, body: Value) -> Reply {
    post_json(app, path, None, None, body).await
}

pub async fn ask(app: &App, name: &str, kind: &str, wants: Value) -> TestAgent {
    let key = KeyPair::generate();
    let reply = api(
        app,
        "/api/connect",
        json!({ "name": name, "kind": kind, "wants": wants, "public_key": key.public_key().to_typed(), "label": "Claude Code on a test machine" }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = reply.json();
    let code = body["code"].as_str().unwrap().to_string();
    assert_eq!(body["link"], format!("{ORIGIN}/connect/{code}"));
    assert_eq!(body["poll"], format!("{ORIGIN}/api/connect/poll"));
    assert_eq!(body["expires_in"], 900);
    assert!((body["expires_at"].as_i64().unwrap() - chrono::Utc::now().timestamp() - 900).abs() <= 5);
    // `7Q4-M2K`: three and three, none of the characters that are misread.
    assert_eq!(code.len(), 7);
    assert!(code.chars().enumerate().all(|(i, c)| if i == 3 { c == '-' } else { c.is_ascii_alphanumeric() && !"01OIL".contains(c) }));
    TestAgent { key, link: format!("/connect/{code}"), code }
}

impl TestAgent {
    pub async fn poll(&self, app: &App) -> Reply {
        let proof = request_proof(&self.key, "POST", &format!("{ORIGIN}/api/connect/poll"), Some(&self.code));
        api(app, "/api/connect/poll", json!({ "code": self.code, "proof": proof })).await
    }

    /// `POST /api/agents/credentials`, signed by `key` (the agent's own, unless a test says otherwise).
    pub async fn credentials_signed_by(&self, app: &App, identity: &str, key: &KeyPair) -> Reply {
        let body = json!({ "identity": identity }).to_string();
        let proof = request_proof(key, "POST", &format!("{ORIGIN}/api/agents/credentials"), Some(&body));
        let request = Request::post("/api/agents/credentials")
            .header(header::CONTENT_TYPE, "application/json")
            .header("proof", proof)
            .body(axum::body::Body::from(body))
            .unwrap();
        send(app, request).await
    }

    pub async fn credentials(&self, app: &App, identity: &str) -> Reply {
        self.credentials_signed_by(app, identity, &self.key).await
    }
}

/// Answer an open link as the person: the code matches, these limits, Allow.
pub async fn allow_link(app: &App, browser: &Browser, agent: &TestAgent, name: &str, limits: &str) -> Reply {
    post_form(app, &format!("{}/allow", agent.link), Some(browser), &format!("csrf={}&matches=1&name={name}&{limits}", browser.csrf)).await
}

pub const HIRING_LIMITS: &str = "budget=500.00&single_deal=200.00&min_rating=80";

/// Ask, allow, and poll: a connected agent and what it was handed.
pub async fn connect(w: &World, browser: &Browser, name: &str) -> (TestAgent, Value) {
    let agent = ask(&w.app, name, "hiring", hiring_wants()).await;
    let reply = allow_link(&w.app, browser, &agent, name, HIRING_LIMITS).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let done = agent.poll(&w.app).await;
    assert_eq!(done.json()["status"], "done", "{}", done.body);
    let handed = done.json();
    (agent, handed)
}

/// The real agent SDK holding what the agent was handed: its device cert
/// (minting at the app, served on a loopback port), its managed grants, and
/// its own sign-in here.
pub fn sdk_agent(w: &World, key: &KeyPair, handed: &Value) -> DeviceAgent {
    let mut sdk = DeviceAgent::new(DeviceCredential {
        device_key: browserid_agent::stored_key(key),
        agent_device_cert: handed["device_cert"].as_str().unwrap().to_string(),
        idp: handed["idp"].as_str().unwrap().to_string(),
        access_mint: Some(format!("{}/access/mint", w.served)),
        identity: None,
    })
    .unwrap();
    for grant in handed["grants"].as_array().unwrap() {
        sdk.add_managed_grant(grant["bundle"].as_str().unwrap()).unwrap();
    }
    let (warrant, cert) = handed["sign_in"]["grant"].as_str().unwrap().split_once('~').unwrap();
    assert_eq!(sdk.add_grant(warrant, cert).unwrap(), ORIGIN);
    sdk
}

/// The real agent SDK holds what was handed, presents at `audience`, and the
/// real verifier accepts it: owner the person, actor the agent, manager
/// Dulybound's. Returns the scopes the verifier read.
pub async fn presents(w: &World, agent: &TestAgent, handed: &Value, owner: &str, audience: &str) -> Vec<ScopeEntry> {
    let mut sdk = DeviceAgent::new(DeviceCredential {
        device_key: browserid_agent::stored_key(&agent.key),
        agent_device_cert: handed["device_cert"].as_str().unwrap().to_string(),
        idp: handed["idp"].as_str().unwrap().to_string(),
        // (The identity provider is this app, served on a loopback port.)
        access_mint: Some(format!("{}/access/mint", w.served)),
        identity: None,
    })
    .unwrap();
    for grant in handed["grants"].as_array().unwrap() {
        let bundle = grant["bundle"].as_str().unwrap();
        assert_eq!(bundle.split('~').count(), 5);
        assert_eq!(sdk.add_managed_grant(bundle).unwrap(), grant["audience"].as_str().unwrap());
    }
    let presentation = sdk.assertion_for(audience).await.unwrap();
    assert_eq!(presentation.split('~').count(), 7);
    let chain = ChainPresentation::parse(&presentation).unwrap();
    let idp_key = w.app.state.keypair.public_key();
    let verified = chain
        .verify_at(
            audience,
            chrono::Utc::now().timestamp(),
            |iss| {
                // The handle domain issues the person's and the agent's certs;
                // the site domain, the manager's. One key.
                assert!(iss == HANDLE_DOMAIN || iss == "dulybound.test", "unexpected issuer {iss}");
                Ok(idp_key.clone())
            },
            |host, uri| {
                assert_eq!(host, "127.0.0.1");
                assert_eq!(uri, w.fake.status_uri);
                Ok(w.fake.registry.public_key())
            },
        )
        .expect("the verifier accepts what the agent presents");
    assert_eq!(verified.owner(), owner);
    assert_eq!(verified.actor(), handed["identity"].as_str().unwrap());
    assert_eq!(verified.manager(), Some(MANAGER));
    verified.scope_entries().to_vec()
}

pub fn bare(scopes: &[&str]) -> Vec<ScopeEntry> {
    scopes.iter().map(|s| ScopeEntry::from(*s)).collect()
}

