//! Stage 3: what a person allows Dulybound, connecting an agent, and My agents.
//!
//! The router is driven in-process. Two things outside it are faked on a
//! loopback port, in the shapes the real ones have:
//!
//!   * the broker's provision endpoints (`/agent-provision/request`, `/poll`),
//!     with the test standing in for the person's wallet: it gets a real
//!     config cert from this identity provider and signs the grants asked for;
//!   * the registry's manager lane (`/api/v1/agents/register`, `/retire`),
//!     which checks the `Proof` header as registry-api-v1 §5.7 states it.
//!
//! What an agent is handed is checked with the real things: the agent SDK
//! (`browserid_agent::DeviceAgent`) holds the bundle, mints at this server
//! and presents, and `ChainPresentation::verify_at` accepts it.

mod common;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use browserid_agent::manager::request_proof;
use browserid_agent::{DeviceAgent, DeviceCredential};
use browserid_core::chain::{object_hash, AgentRecord, AgentRegistration, ChainPresentation, MANAGE_AGENTS};
use browserid_core::device::{Binding, DeviceCert, HolderMatcher, Warrant};
use browserid_core::{KeyPair, Purpose, ScopeEntry, StatusRef};
use common::*;
use dulybound::manager::MANAGER_HOLDER;
use dulybound::store::Store;
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const BEN: &str = "ben@example.com";
const ADA_ID: &str = "ada@users.dulybound.test";

// --------------------------------------------------------------------------
// The fake broker and registry
// --------------------------------------------------------------------------

enum Answer {
    Pending,
    Denied,
    Completed(Vec<Value>),
    Delivered,
}

struct Fake {
    /// `127.0.0.1:<port>`
    domain: String,
    base: String,
    registry: KeyPair,
    status_uri: String,
    /// Provision requests by code: the body filed, and the person's answer.
    requests: Mutex<Vec<(String, Value, Answer)>>,
    /// Registrations by `grantor|manager|agent`.
    registrations: Mutex<HashMap<String, String>>,
    /// Agents cut off at the registry.
    retired: Mutex<HashSet<String>>,
    /// The person withdrew the manager grant at the registry.
    grant_withdrawn: AtomicBool,
    /// The registry answers 503 to everything.
    registry_down: AtomicBool,
    /// (path, body) of every registry call that passed the lane checks.
    calls: Mutex<Vec<(String, Value)>>,
}

async fn provision_request(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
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

async fn provision_poll(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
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
fn check_lane(f: &Fake, headers: &HeaderMap, path: &str, body: &str) -> (Value, DeviceCert) {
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

fn refusal(status: StatusCode, error: &str, reason: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": error, "reason": reason, "error_description": "refused by the fake registry" })))
}

async fn registry_register(State(f): State<Arc<Fake>>, headers: HeaderMap, body: String) -> (StatusCode, Json<Value>) {
    if f.registry_down.load(Ordering::SeqCst) {
        return refusal(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "down");
    }
    let (v, cert) = check_lane(&f, &headers, "/api/v1/agents/register", &body);
    let mut fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["agent", "device_cert", "warrant"]);
    let grant = Warrant::parse(v["warrant"].as_str().unwrap()).unwrap();
    let g = grant.claims();
    assert!(cert.authorizes_identity(&g.grantee), "the cert names the grant's grantee");
    assert!(g.scopes.iter().any(|s| s.scope() == MANAGE_AGENTS), "the grant may be passed on");
    if f.grant_withdrawn.load(Ordering::SeqCst) {
        return refusal(StatusCode::UNPROCESSABLE_ENTITY, "invalid_warrant", "grant_not_live");
    }
    let agent = v["agent"].as_str().unwrap();
    let key = format!("{}|{}|{agent}", g.grantor, g.grantee);
    if f.retired.lock().unwrap().contains(&key) {
        return refusal(StatusCode::CONFLICT, "conflict", "agent_revoked");
    }
    let mut regs = f.registrations.lock().unwrap();
    let next = 77 + regs.len() as u64;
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

async fn registry_retire(State(f): State<Arc<Fake>>, headers: HeaderMap, body: String) -> StatusCode {
    if f.registry_down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    let (v, cert) = check_lane(&f, &headers, "/api/v1/agents/retire", &body);
    let mut fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["agent", "device_cert", "grantor", "manager"]);
    assert!(cert.authorizes_identity(v["manager"].as_str().unwrap()));
    let key = format!("{}|{}|{}", v["grantor"].as_str().unwrap(), v["manager"].as_str().unwrap(), v["agent"].as_str().unwrap());
    f.retired.lock().unwrap().insert(key);
    StatusCode::NO_CONTENT
}

async fn start_fake() -> Arc<Fake> {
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
        calls: Mutex::new(Vec::new()),
    });
    let router = Router::new()
        .route("/agent-provision/request", post(provision_request))
        .route("/agent-provision/poll", post(provision_poll))
        .route("/api/v1/agents/register", post(registry_register))
        .route("/api/v1/agents/retire", post(registry_retire))
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    fake
}

// --------------------------------------------------------------------------
// The world: the app, the fake, and the app on a loopback port for the SDK
// --------------------------------------------------------------------------

struct World {
    app: App,
    fake: Arc<Fake>,
    /// The app itself, served: where the agent SDK mints its access certs.
    served: String,
}

async fn world() -> World {
    let fake = start_fake().await;
    let mut config = config(false);
    config.broker_domain = fake.domain.clone();
    let app = app_with_config(config, Store::open_in_memory().unwrap(), record::Canned::tests_record());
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
struct Wallet {
    config: KeyPair,
    config_cert: String,
    next_idx: Mutex<u64>,
}

async fn wallet(app: &App, browser: &Browser) -> Wallet {
    let (device, config) = (KeyPair::generate(), KeyPair::generate());
    let body = json!({ "device_pubkey": device.public_key().to_typed(), "config_pubkey": config.public_key().to_typed() });
    let reply = post_json(app, "/device_cert", Some(browser), Some(&browser.csrf), body).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    Wallet { config, config_cert: reply.json()["config_cert"].as_str().unwrap().to_string(), next_idx: Mutex::new(1) }
}

impl Wallet {
    /// Sign every grant of the request filed under `code`, as the broker's
    /// page does when the person allows it: all of them, or none.
    fn allow(&self, fake: &Fake, code: &str) {
        self.allow_at(fake, code, &fake.status_uri);
    }

    /// The same, with the grants living at the registry `status_uri` names.
    fn allow_at(&self, fake: &Fake, code: &str, status_uri: &str) {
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

    fn decline(&self, fake: &Fake, code: &str) {
        let mut requests = fake.requests.lock().unwrap();
        requests.iter_mut().find(|r| r.0 == code).unwrap().2 = Answer::Denied;
    }
}

/// The trip to the wallet, whole: the page asks, the person allows, the page
/// learns of it. Returns the code of the request filed.
async fn allow_dulybound(w: &World, browser: &Browser, wallet: &Wallet, ceiling: &str) -> String {
    let filed = post_json(&w.app, "/api/grants/request", Some(browser), Some(&browser.csrf), json!({ "ceiling": ceiling })).await;
    assert_eq!(filed.status, StatusCode::OK, "{}", filed.body);
    let code = filed.json()["code"].as_str().unwrap().to_string();
    wallet.allow(&w.fake, &code);
    let polled = post_json(&w.app, "/api/grants/poll", Some(browser), Some(&browser.csrf), json!({})).await;
    assert_eq!(polled.json()["status"], "allowed", "{}", polled.body);
    code
}

/// A person with a handle who has allowed Dulybound both things.
async fn person(w: &World, address: &str, handle: &str) -> (Browser, Wallet) {
    let browser = sign_in_with_handle(&w.app, address, handle).await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(w, &browser, &wallet, "$100.00").await;
    (browser, wallet)
}

// --------------------------------------------------------------------------
// The agent
// --------------------------------------------------------------------------

struct TestAgent {
    key: KeyPair,
    code: String,
    /// The link's path on this site.
    link: String,
}

fn hiring_wants() -> Value {
    json!({ "budget": "500.00", "single_deal": "200.00", "min_rating": 80 })
}

async fn api(app: &App, path: &str, body: Value) -> Reply {
    post_json(app, path, None, None, body).await
}

async fn ask(app: &App, name: &str, kind: &str, wants: Value) -> TestAgent {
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
    async fn poll(&self, app: &App) -> Reply {
        let proof = request_proof(&self.key, "POST", &format!("{ORIGIN}/api/connect/poll"), Some(&self.code));
        api(app, "/api/connect/poll", json!({ "code": self.code, "proof": proof })).await
    }

    /// `POST /api/agents/credentials`, signed by `key` (the agent's own, unless a test says otherwise).
    async fn credentials_signed_by(&self, app: &App, identity: &str, key: &KeyPair) -> Reply {
        let body = json!({ "identity": identity }).to_string();
        let proof = request_proof(key, "POST", &format!("{ORIGIN}/api/agents/credentials"), Some(&body));
        let request = Request::post("/api/agents/credentials")
            .header(header::CONTENT_TYPE, "application/json")
            .header("proof", proof)
            .body(axum::body::Body::from(body))
            .unwrap();
        send(app, request).await
    }

    async fn credentials(&self, app: &App, identity: &str) -> Reply {
        self.credentials_signed_by(app, identity, &self.key).await
    }
}

/// Answer an open link as the person: the code matches, these limits, Allow.
async fn allow_link(app: &App, browser: &Browser, agent: &TestAgent, name: &str, limits: &str) -> Reply {
    post_form(app, &format!("{}/allow", agent.link), Some(browser), &format!("csrf={}&matches=1&name={name}&{limits}", browser.csrf)).await
}

const HIRING_LIMITS: &str = "budget=500.00&single_deal=200.00&min_rating=80";

/// Ask, allow, and poll: a connected agent and what it was handed.
async fn connect(w: &World, browser: &Browser, name: &str) -> (TestAgent, Value) {
    let agent = ask(&w.app, name, "hiring", hiring_wants()).await;
    let reply = allow_link(&w.app, browser, &agent, name, HIRING_LIMITS).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let done = agent.poll(&w.app).await;
    assert_eq!(done.json()["status"], "done", "{}", done.body);
    let handed = done.json();
    (agent, handed)
}

/// The real agent SDK holds what was handed, presents at `audience`, and the
/// real verifier accepts it: owner the person, actor the agent, manager
/// Dulybound's. Returns the scopes the verifier read.
async fn presents(w: &World, agent: &TestAgent, handed: &Value, owner: &str, audience: &str) -> Vec<ScopeEntry> {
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

fn bare(scopes: &[&str]) -> Vec<ScopeEntry> {
    scopes.iter().map(|s| ScopeEntry::from(*s)).collect()
}

// --------------------------------------------------------------------------
// The whole path for a new person
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_new_person_follows_the_link_to_a_connected_agent() {
    let w = world().await;
    let app = &w.app;
    let agent = ask(app, "Scout", "hiring", hiring_wants()).await;
    assert_eq!(agent.poll(app).await.json(), json!({ "status": "pending" }));

    // 1. Arriving from the link, signed out: who is asking, and the way in.
    let arrive = get(app, &agent.link, None).await;
    assert_eq!(arrive.status, StatusCode::OK);
    assert!(arrive.body.contains("An agent wants to act for you on Dulybound"));
    assert!(arrive.body.contains("Claude Code on a test machine"));
    assert!(arrive.body.contains(&format!("data-next=\"{}\"", agent.link)));
    assert!(!arrive.body.contains("$500.00"), "what it asks for is shown after signing in");

    // 2, 3. Signed in, without a handle: choose one, and come back.
    let browser = sign_in(app, ADA).await;
    let reply = get(app, &agent.link, Some(&browser)).await;
    let back = agent.link.replace('/', "%2F");
    assert_eq!(reply.location(), format!("/welcome/handle?next={back}"));
    let chosen = post_form(
        app,
        &format!("/welcome/handle?next={back}"),
        Some(&browser),
        &format!("csrf={}&handle=ada&show_domain=1&next={back}", browser.csrf),
    )
    .await;
    assert_eq!(chosen.status, StatusCode::SEE_OTHER, "{}", chosen.body);
    assert_eq!(chosen.location(), agent.link);

    // 4. The lead-in: two things, with the ceiling, before the wallet.
    let lead = get(app, &agent.link, Some(&browser)).await;
    assert_eq!(lead.status, StatusCode::OK);
    for text in [
        "Two things to allow, once",
        "Dulybound may manage agents and deals for you.",
        "a month of your money, through pay.test.",
        "A budget of <span class=\"id\">$500.00</span> a month",
        "Less than your agent asked for.",
        "name=\"ceiling\" type=\"text\" value=\"$100.00\"",
        "Continue to my identity provider",
        "/include.js",
    ] {
        assert!(lead.body.contains(text), "the lead-in lacks {text:?}");
    }
    // Allowing the link before then does nothing.
    let early = allow_link(app, &browser, &agent, "Scout", HIRING_LIMITS).await;
    assert_eq!(early.location(), agent.link);
    assert!(app.state.store.agents(1).unwrap().is_empty());

    // 5. The trip: ONE request at the broker, for everything.
    let filed = post_json(app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({ "ceiling": "$250.00" })).await;
    assert_eq!(filed.status, StatusCode::OK, "{}", filed.body);
    let filed = filed.json();
    assert_eq!(filed["identity"], ADA_ID);
    let code = filed["code"].as_str().unwrap().to_string();
    assert_eq!(filed["verification_uri"], format!("{}/agent-provision?code={code}", w.fake.base));
    {
        let requests = w.fake.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let body = &requests[0].1;
        assert_eq!(body["grantor"], ADA_ID);
        assert_eq!(body["grantee"], MANAGER);
        assert_eq!(body["grantee_holder"], "svc.dulybound-manager");
        assert_eq!(
            body["grants"],
            json!([
                { "audience": RECORD_AUDIENCE, "scopes": ["manage:agents", "action:post", "path:/agreements/**", "path:/u/**", "path:/communities/**"] },
                { "audience": RELAY_AUDIENCE, "scopes": ["manage:agents", "message"] },
                { "audience": PAYMASTER, "scopes": ["pay:setup", { "scope": "pay:commit", "cap": { "amount": "250.00", "currency": "USD", "window": "P1M" } }] },
            ])
        );
    }
    // Asking again while it is open files nothing new.
    let again = post_json(app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({ "ceiling": "250" })).await;
    assert_eq!(again.json()["code"], code.as_str());
    assert_eq!(w.fake.requests.lock().unwrap().len(), 1);
    let poll = |browser: Browser| async move { post_json(app, "/api/grants/poll", Some(&browser), Some(&browser.csrf), json!({})).await };
    assert_eq!(poll(browser.clone()).await.json()["status"], "pending");
    let wallet = wallet(app, &browser).await;
    wallet.allow(&w.fake, &code);
    assert_eq!(poll(browser.clone()).await.json()["status"], "allowed");
    assert_eq!(poll(browser.clone()).await.json()["status"], "none");
    let grants = app.state.store.grants(1).unwrap();
    assert_eq!(grants.len(), 3);
    let money = grants.iter().find(|g| g.audience == PAYMASTER).unwrap();
    assert_eq!(money.cap, Some(json!({ "amount": "250.00", "currency": "USD", "window": "P1M" })));
    assert!(grants.iter().all(|g| g.pair.split('~').count() == 2 && g.withdrawn_at.is_none()));

    // 6. The request: the code, what it asked for, the limits.
    let request = get(app, &agent.link, Some(&browser)).await;
    assert_eq!(request.status, StatusCode::OK);
    for text in [
        "An agent is asking to act for you",
        "Claude Code on a test machine",
        &format!("<p class=\"code\">{}</p>", agent.code),
        "Check the code first",
        "name=\"name\" type=\"text\" value=\"Scout\"",
        "name=\"budget\" type=\"text\" value=\"$500.00\"",
        "Asked for $200.00",
        "Your ceiling is $250.00 a month across all agents.",
        "<span class=\"b\">pay.test</span>",
        "id=\"allow\" disabled",
    ] {
        assert!(request.body.contains(text), "the request lacks {text:?}");
    }
    // Allow stays off until the code is checked, whatever the page's script does.
    let unchecked = post_form(app, &format!("{}/allow", agent.link), Some(&browser), &format!("csrf={}&name=Scout&{HIRING_LIMITS}", browser.csrf)).await;
    assert_eq!(unchecked.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(unchecked.body.contains("Check the code first. Allow stays off until you answer."));
    // And needs the session's CSRF value.
    let forged = post_form(app, &format!("{}/allow", agent.link), Some(&browser), &format!("csrf=x&matches=1&name=Scout&{HIRING_LIMITS}")).await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);
    assert_eq!(agent.poll(app).await.json()["status"], "pending");

    // Allow, with less than it asked for.
    let allowed = allow_link(app, &browser, &agent, "Scout", "budget=%24300.00&single_deal=150&min_rating=85").await;
    assert_eq!(allowed.status, StatusCode::SEE_OTHER, "{}", allowed.body);
    let done = get(app, &agent.link, Some(&browser)).await;
    assert!(done.body.contains("Scout is connected"));
    assert!(done.body.contains("$300.00 PER MONTH") && done.body.contains("Agents rated 85 or higher"));

    // The registry was asked once, under the record grant.
    {
        let calls = w.fake.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/api/v1/agents/register");
        assert_eq!(calls[0].1["agent"], "ada+scout@users.dulybound.test");
        assert_eq!(Warrant::parse(calls[0].1["warrant"].as_str().unwrap()).unwrap().claims().audience, RECORD_AUDIENCE);
    }
    let row = app.state.store.agent_by_identity("ada+scout@users.dulybound.test").unwrap().unwrap();
    assert_eq!((row.kind.as_str(), row.state.as_str(), row.paused), ("hiring", "connected", false));
    assert_eq!(row.limits, json!({ "budget": 30_000, "single_deal": 15_000, "min_rating": 85 }));
    assert_eq!(row.public_key, agent.key.public_key().to_typed());
    assert_eq!(AgentRegistration::parse(&row.registration).unwrap().claims().grantee, row.identity);

    // The agent learns of it, and is handed what it needs.
    let handed = agent.poll(app).await.json();
    assert_eq!(handed["status"], "done");
    assert_eq!(handed["identity"], "ada+scout@users.dulybound.test");
    assert_eq!(handed["owner"], ADA_ID);
    assert_eq!(handed["manager"], MANAGER);
    assert_eq!(handed["idp"], format!("https://{HANDLE_DOMAIN}"));
    assert_eq!(handed["access_mint"], format!("https://{HANDLE_DOMAIN}/access/mint"));
    assert_eq!(handed["refresh"], format!("{ORIGIN}/api/agents/credentials"));
    assert_eq!(handed["holder"], row.holder.as_str());
    assert_eq!(handed["limits"], json!({ "budget": "300.00", "single_deal": "150.00", "min_rating": 85 }));
    let audiences: Vec<&str> = handed["grants"].as_array().unwrap().iter().map(|g| g["audience"].as_str().unwrap()).collect();
    assert_eq!(audiences, [RECORD_AUDIENCE, RELAY_AUDIENCE], "nothing is handed over for the paymaster");
    let device_cert = DeviceCert::parse(handed["device_cert"].as_str().unwrap()).unwrap();
    device_cert.verify(&app.state.keypair.public_key()).unwrap();
    assert_eq!(device_cert.public_key(), &agent.key.public_key());
    assert_eq!(device_cert.purpose(), Purpose::Authentication);

    // The verifier accepts what the agent presents, at both audiences.
    let scopes = presents(&w, &agent, &handed, ADA_ID, RECORD_AUDIENCE).await;
    assert_eq!(scopes, bare(&["action:post", "path:/agreements/**", "path:/u/**", "path:/communities/**"]));
    assert_eq!(presents(&w, &agent, &handed, ADA_ID, RELAY_AUDIENCE).await, bare(&["message"]));

    // My agents shows it, with its limits and its history.
    let mine = get(app, "/my/agents", Some(&browser)).await;
    assert_eq!(mine.status, StatusCode::OK);
    for text in ["<h2 class=\"h1\">Scout</h2>", "$300.00 PER MONTH", "<p class=\"sm b\">Connected</p>", "By @ada.", "href=\"/agents/ada/scout\""] {
        assert!(mine.body.contains(text), "My agents lacks {text:?}");
    }
    assert!(!mine.body.contains("Dulybound cannot manage agents for you yet"));
}

// --------------------------------------------------------------------------
// The trip, declined
// --------------------------------------------------------------------------

#[tokio::test]
async fn declining_at_the_wallet_changes_nothing() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    let filed = post_json(&w.app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({ "ceiling": "100" })).await;
    wallet.decline(&w.fake, filed.json()["code"].as_str().unwrap());
    let polled = post_json(&w.app, "/api/grants/poll", Some(&browser), Some(&browser.csrf), json!({})).await;
    assert_eq!(polled.json()["status"], "declined");
    assert!(w.app.state.store.grants(1).unwrap().is_empty());
    // The page has the canvas's "not allowed" card ready, and My agents still asks.
    let lead = get(&w.app, "/settings/allow?next=/my/agents", Some(&browser)).await;
    assert!(lead.body.contains("Dulybound was not allowed to manage agents for you"));
    assert!(lead.body.contains("data-next=\"/my/agents\""));
    assert!(get(&w.app, "/my/agents", Some(&browser)).await.body.contains("Dulybound cannot manage agents for you yet"));
    // The grants endpoints are the signed-in person's own.
    assert_eq!(post_json(&w.app, "/api/grants/request", None, None, json!({ "ceiling": "100" })).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(post_json(&w.app, "/api/grants/request", Some(&browser), None, json!({ "ceiling": "100" })).await.status, StatusCode::FORBIDDEN);
    let bad = post_json(&w.app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({ "ceiling": "lots" })).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn grants_the_wallet_did_not_sign_for_this_person_are_not_kept() {
    let w = world().await;
    let ada = sign_in_with_handle(&w.app, ADA, "ada").await;
    let ben = sign_in_with_handle(&w.app, BEN, "ben").await;
    // Ben's wallet answers Ada's request: its config cert is for ben@….
    let bens_wallet = wallet(&w.app, &ben).await;
    let filed = post_json(&w.app, "/api/grants/request", Some(&ada), Some(&ada.csrf), json!({ "ceiling": "100" })).await;
    bens_wallet.allow(&w.fake, filed.json()["code"].as_str().unwrap());
    let polled = post_json(&w.app, "/api/grants/poll", Some(&ada), Some(&ada.csrf), json!({})).await;
    assert_eq!(polled.json()["status"], "failed");
    assert!(w.app.state.store.grants(1).unwrap().is_empty());
}

// --------------------------------------------------------------------------
// A returning person, declining, and links that do not work
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_returning_person_goes_straight_to_the_request() {
    let w = world().await;
    let (browser, _wallet) = person(&w, ADA, "ada").await;
    let filed_before = w.fake.requests.lock().unwrap().len();
    let agent = ask(&w.app, "Examiner", "selling", json!({ "max_job": "400", "min_rating": 60 })).await;
    let request = get(&w.app, &agent.link, Some(&browser)).await;
    assert_eq!(request.status, StatusCode::OK);
    for text in [
        "An agent is asking to work for others in your name",
        "name=\"max_job\" type=\"text\" value=\"$400.00\"",
        "From buyers rated",
        "Being paid does not use it.",
        "It can never accept a job beyond this, and you can pause it at any time.",
    ] {
        assert!(request.body.contains(text), "a selling request lacks {text:?}");
    }
    assert!(!request.body.contains("name=\"budget\""));
    let reply = allow_link(&w.app, &browser, &agent, "Examiner", "max_job=400&min_rating=60").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let handed = agent.poll(&w.app).await.json();
    assert_eq!(handed["status"], "done");
    assert_eq!(handed["kind"], "selling");
    assert_eq!(handed["limits"], json!({ "max_job": "400.00", "min_rating": 60 }));
    presents(&w, &agent, &handed, ADA_ID, RECORD_AUDIENCE).await;
    // No second trip to the wallet.
    assert_eq!(w.fake.requests.lock().unwrap().len(), filed_before);
    let mine = get(&w.app, "/my/agents", Some(&browser)).await;
    assert!(mine.body.contains("UP TO $400.00") && mine.body.contains("t-working"));
}

#[tokio::test]
async fn declining_a_request_closes_the_link() {
    let w = world().await;
    let (browser, _wallet) = person(&w, ADA, "ada").await;
    let agent = ask(&w.app, "Scout", "hiring", hiring_wants()).await;
    let reply = post_form(&w.app, &format!("{}/decline", agent.link), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(reply.location(), agent.link);
    assert!(get(&w.app, &agent.link, Some(&browser)).await.body.contains("You declined this request"));
    assert_eq!(agent.poll(&w.app).await.json(), json!({ "status": "declined" }));
    // Closed for good: it cannot be allowed after all.
    let late = allow_link(&w.app, &browser, &agent, "Scout", HIRING_LIMITS).await;
    assert_eq!(late.location(), agent.link);
    assert!(w.app.state.store.agents(1).unwrap().is_empty());
    assert!(w.fake.calls.lock().unwrap().is_empty(), "nothing was registered");

    // "It does not match": someone else's agent sent the link.
    let other = ask(&w.app, "Scout", "hiring", hiring_wants()).await;
    post_form(&w.app, &format!("{}/mismatch", other.link), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    let page = get(&w.app, &other.link, Some(&browser)).await;
    assert!(page.body.contains("Do not allow this agent") && page.body.contains("This link did not come from your agent."));
    assert_eq!(other.poll(&w.app).await.json()["status"], "declined");
}

#[tokio::test]
async fn expired_used_and_unknown_links() {
    let w = world().await;
    let (ada, _) = person(&w, ADA, "ada").await;
    let (ben, _) = person(&w, BEN, "ben").await;

    // Unknown.
    assert_eq!(get(&w.app, "/connect/ZZZ-ZZZ", Some(&ada)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(api(&w.app, "/api/connect/poll", json!({ "code": "ZZZ-ZZZ", "proof": "x" })).await.status, StatusCode::NOT_FOUND);

    // Expired: fifteen minutes.
    let agent = ask(&w.app, "Scout", "hiring", hiring_wants()).await;
    w.app.state.store.age_connect_link(&agent.code, 15 * 60 + 1).unwrap();
    let page = get(&w.app, &agent.link, Some(&ada)).await;
    assert!(page.body.contains("This link has expired") && page.body.contains("works for 15 minutes"));
    assert!(get(&w.app, &agent.link, None).await.body.contains("This link has expired"));
    assert_eq!(allow_link(&w.app, &ada, &agent, "Scout", HIRING_LIMITS).await.location(), agent.link);
    assert!(w.app.state.store.agents(1).unwrap().is_empty());
    assert_eq!(agent.poll(&w.app).await.json(), json!({ "status": "expired" }));

    // Used: it works once. The person who used it sees what they connected;
    // anyone else, that it is spent, and they cannot use it too.
    let (agent, _) = connect(&w, &ada, "Scout").await;
    assert!(get(&w.app, &agent.link, Some(&ada)).await.body.contains("Scout is connected"));
    for other in [Some(&ben), None] {
        let page = get(&w.app, &agent.link, other).await;
        assert!(page.body.contains("This link has already been used"), "{}", page.body);
        assert!(!page.body.contains("Scout is connected"));
    }
    assert_eq!(allow_link(&w.app, &ben, &agent, "Scout", HIRING_LIMITS).await.location(), agent.link);
    assert!(w.app.state.store.agents(2).unwrap().is_empty());
    assert_eq!(w.app.state.store.agents(1).unwrap().len(), 1);

    // Only the agent that asked learns what became of a link: the poll is
    // signed by the key the link was asked with.
    let stranger = KeyPair::generate();
    let proof = request_proof(&stranger, "POST", &format!("{ORIGIN}/api/connect/poll"), Some(&agent.code));
    assert_eq!(api(&w.app, "/api/connect/poll", json!({ "code": agent.code, "proof": proof })).await.status, StatusCode::FORBIDDEN);
    let elsewhere = request_proof(&agent.key, "POST", "https://other.example/api/connect/poll", Some(&agent.code));
    assert_eq!(api(&w.app, "/api/connect/poll", json!({ "code": agent.code, "proof": elsewhere })).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn what_an_agent_may_ask_for() {
    let w = world().await;
    let key = KeyPair::generate().public_key().to_typed();
    let ask = |body: Value| api(&w.app, "/api/connect", body);
    for bad in [
        json!({ "name": "Scout", "kind": "buying", "wants": hiring_wants(), "public_key": key }),
        json!({ "name": "Scout", "kind": "hiring", "wants": hiring_wants(), "public_key": "not a key" }),
        json!({ "name": "", "kind": "hiring", "wants": hiring_wants(), "public_key": key }),
        json!({ "name": "Scout", "kind": "hiring", "wants": { "budget": "500" }, "public_key": key }),
        json!({ "name": "Scout", "kind": "selling", "wants": { "max_job": "5", "budget": "9" }, "public_key": key }),
    ] {
        let reply = ask(bad.clone()).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{bad}: {}", reply.body);
        assert!(reply.json()["error"].is_string());
    }
    // Ten a minute for one caller; another caller is counted apart.
    let good = json!({ "name": "Scout", "kind": "hiring", "wants": hiring_wants(), "public_key": key });
    let from = |ip: &'static str, body: Value| {
        let request = Request::post("/api/connect")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-forwarded-for", ip)
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        send(&w.app, request)
    };
    for _ in 0..10 {
        assert_eq!(from("203.0.113.7", good.clone()).await.status, StatusCode::OK);
    }
    assert_eq!(from("203.0.113.7", good.clone()).await.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(from("203.0.113.8", good.clone()).await.status, StatusCode::OK);
}

// --------------------------------------------------------------------------
// Narrowing
// --------------------------------------------------------------------------

#[tokio::test]
async fn an_agent_is_never_passed_more_than_the_person_allowed() {
    let w = world().await;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (_, handed) = connect(&w, &browser, "Scout").await;
    let stored = w.app.state.store.grants(1).unwrap();
    let grants = handed["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 2);
    for grant in grants {
        let audience = grant["audience"].as_str().unwrap();
        assert_ne!(audience, PAYMASTER, "the ceiling is Dulybound's to use, never an agent's");
        let parts: Vec<&str> = grant["bundle"].as_str().unwrap().split('~').collect();
        let record = AgentRecord::parse(parts[0]).unwrap();
        let claims = record.claims();
        // The grant it hangs from is the one the person signed for this audience.
        let held = stored.iter().find(|g| g.audience == audience).unwrap();
        let (warrant, owner_cert) = held.pair.split_once('~').unwrap();
        assert_eq!(parts[3], warrant);
        assert_eq!(parts[4], owner_cert);
        assert_eq!(claims.parent, object_hash(warrant));
        let allowed = Warrant::parse(warrant).unwrap().claims().scopes.clone();
        assert!(allowed.iter().any(|s| s.scope() == MANAGE_AGENTS));
        // Never the marker, never a scope the grant lacks, never money.
        assert!(!claims.scopes.is_empty());
        for scope in &claims.scopes {
            assert_ne!(scope.scope(), MANAGE_AGENTS);
            assert!(!scope.scope().starts_with("pay:"));
            assert!(allowed.contains(scope), "{audience}: {scope:?} is not in the grant");
        }
        assert_eq!(claims.scopes.len(), allowed.len() - 1, "everything but the marker");
        assert_eq!((claims.grantor.as_str(), claims.manager.as_str()), (ADA_ID, MANAGER));
        assert_eq!(claims.grantee, "ada+scout@users.dulybound.test");
        // Twenty-four hours, and the limits are nowhere in it.
        assert_eq!(claims.exp - claims.iat, 24 * 3600);
        assert_eq!(grant["expires_at"], claims.exp);
        let payload = String::from_utf8(B64.decode(parts[0].split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert!(!payload.contains("budget") && !payload.contains("500"));
    }
}

// --------------------------------------------------------------------------
// Fresh credentials, pause, cut off
// --------------------------------------------------------------------------

#[tokio::test]
async fn pausing_stops_fresh_credentials_and_resuming_brings_them_back() {
    let w = world().await;
    let app = &w.app;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();

    // Fresh records, for the agent that signs with its own key.
    let fresh = agent.credentials(app, identity).await;
    assert_eq!(fresh.status, StatusCode::OK, "{}", fresh.body);
    let fresh = fresh.json();
    assert!(fresh.get("status").is_none());
    assert_eq!(fresh["identity"], identity);
    presents(&w, &agent, &fresh, ADA_ID, RECORD_AUDIENCE).await;
    assert_eq!(agent.credentials_signed_by(app, identity, &KeyPair::generate()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(api(app, "/api/agents/credentials", json!({ "identity": identity })).await.status, StatusCode::FORBIDDEN);
    assert_eq!(agent.credentials(app, "ada+nobody@users.dulybound.test").await.status, StatusCode::NOT_FOUND);

    // Paused: at once, and nothing fresh.
    let id = app.state.store.agent_by_identity(identity).unwrap().unwrap().id;
    let csrf = format!("csrf={}", browser.csrf);
    assert_eq!(post_form(app, &format!("/my/agents/{id}/pause"), Some(&browser), &csrf).await.location(), "/my/agents");
    let refused = agent.credentials(app, identity).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.json()["reason"], "paused");
    let polled = agent.poll(app).await;
    assert_eq!((polled.status, polled.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("paused")));
    let mine = get(app, "/my/agents", Some(&browser)).await;
    assert!(mine.body.contains("t-paused") && mine.body.contains("Paused by you on") && mine.body.contains(">Resume</button>"));

    // Resumed.
    post_form(app, &format!("/my/agents/{id}/resume"), Some(&browser), &csrf).await;
    assert_eq!(agent.credentials(app, identity).await.status, StatusCode::OK);
    let whats: Vec<String> = app.state.store.history(1).unwrap().into_iter().filter(|h| h.agent_id == Some(id)).map(|h| h.what).collect();
    assert_eq!(whats, ["Resumed", "Paused", "Connected"]);

    // Pause all agents.
    connect(&w, &browser, "Runner").await;
    post_form(app, "/my/agents/pause-all", Some(&browser), &csrf).await;
    assert!(app.state.store.agents(1).unwrap().iter().all(|a| a.paused));
    assert_eq!(agent.credentials(app, identity).await.json()["reason"], "paused");

    // Someone else cannot touch it, and a forged form does nothing.
    let ben = sign_in_with_handle(app, BEN, "ben").await;
    assert_eq!(post_form(app, &format!("/my/agents/{id}/resume"), Some(&ben), &format!("csrf={}", ben.csrf)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(post_form(app, &format!("/my/agents/{id}/resume"), Some(&browser), "csrf=x").await.status, StatusCode::FORBIDDEN);
    assert!(app.state.store.agent(id).unwrap().unwrap().paused);
}

#[tokio::test]
async fn cutting_off_retires_the_agent_and_is_final() {
    let w = world().await;
    let app = &w.app;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    let id = app.state.store.agent_by_identity(identity).unwrap().unwrap().id;
    let csrf = format!("csrf={}", browser.csrf);

    // Asked once more, in the page: nothing happens on the first press.
    let first = post_form(app, &format!("/my/agents/{id}/cut-off"), Some(&browser), &csrf).await;
    assert_eq!(first.location(), format!("/my/agents?cut={id}"));
    let step = get(app, &format!("/my/agents?cut={id}"), Some(&browser)).await;
    assert!(step.body.contains("Cut off Scout for good.") && step.body.contains("name=\"sure\" value=\"1\""));
    assert_eq!(app.state.store.agent(id).unwrap().unwrap().state, "connected");

    // Confirmed: retired at the registry.
    let cut = post_form(app, &format!("/my/agents/{id}/cut-off"), Some(&browser), &format!("{csrf}&sure=1")).await;
    assert_eq!(cut.location(), "/my/agents");
    {
        let calls = w.fake.calls.lock().unwrap();
        let (path, body) = calls.last().unwrap();
        assert_eq!(path, "/api/v1/agents/retire");
        assert_eq!((body["grantor"].as_str(), body["manager"].as_str(), body["agent"].as_str()), (Some(ADA_ID), Some(MANAGER), Some(identity)));
    }
    assert_eq!(app.state.store.agent(id).unwrap().unwrap().state, "cut_off");

    // Final: no credentials, no access certs, no resuming, no limits.
    let refused = agent.credentials(app, identity).await;
    assert_eq!((refused.status, refused.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("cut_off")));
    assert_eq!(agent.poll(app).await.json()["reason"], "cut_off");
    let mut sdk = DeviceAgent::new(DeviceCredential {
        device_key: browserid_agent::stored_key(&agent.key),
        agent_device_cert: handed["device_cert"].as_str().unwrap().to_string(),
        idp: handed["idp"].as_str().unwrap().to_string(),
        access_mint: Some(format!("{}/access/mint", w.served)),
        identity: None,
    })
    .unwrap();
    assert!(sdk.mint(None).await.is_err(), "the identity provider mints nothing for an agent cut off");
    post_form(app, &format!("/my/agents/{id}/resume"), Some(&browser), &csrf).await;
    post_form(app, &format!("/my/agents/{id}/limits"), Some(&browser), &format!("{csrf}&budget=1&single_deal=1&min_rating=1")).await;
    let row = app.state.store.agent(id).unwrap().unwrap();
    assert_eq!((row.state.as_str(), row.limits["budget"].as_u64()), ("cut_off", Some(50_000)));
    let mine = get(app, "/my/agents", Some(&browser)).await;
    for text in ["t-cut", "Cut off by you on", "It cannot be resumed here.", "Remove from this list"] {
        assert!(mine.body.contains(text), "My agents lacks {text:?}");
    }
    assert!(!mine.body.contains(">Resume</button>") && !mine.body.contains(">Pause</button>"));

    // Its name is not used twice.
    let second = ask(app, "Scout", "hiring", hiring_wants()).await;
    let reply = allow_link(app, &browser, &second, "Scout", HIRING_LIMITS).await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert!(reply.body.contains("A name is not used twice. Choose another."));
    // Under another name, the same link connects.
    assert_eq!(allow_link(app, &browser, &second, "Scout-Two", HIRING_LIMITS).await.status, StatusCode::SEE_OTHER);
    assert_eq!(second.poll(app).await.json()["identity"], "ada+scout-two@users.dulybound.test");

    // Removed from the list: gone from the page, kept in the database.
    post_form(app, &format!("/my/agents/{id}/remove"), Some(&browser), &csrf).await;
    assert_eq!(app.state.store.agent(id).unwrap().unwrap().state, "removed");
    assert!(!get(app, "/my/agents", Some(&browser)).await.body.contains("<h2 class=\"h1\">Scout</h2>"));
    assert_eq!(agent.credentials(app, identity).await.json()["reason"], "removed");
    assert_eq!(post_form(app, &format!("/my/agents/{id}/pause"), Some(&browser), &csrf).await.status, StatusCode::NOT_FOUND);

    // Removing one that is still connected retires it first.
    let two = app.state.store.agent_by_identity("ada+scout-two@users.dulybound.test").unwrap().unwrap().id;
    let retired_before = w.fake.retired.lock().unwrap().len();
    post_form(app, &format!("/my/agents/{two}/remove"), Some(&browser), &csrf).await;
    assert_eq!(w.fake.retired.lock().unwrap().len(), retired_before + 1);
    assert_eq!(app.state.store.agent(two).unwrap().unwrap().state, "removed");
}

#[tokio::test]
async fn an_agent_cut_off_at_the_identity_provider_is_seen_when_it_next_asks() {
    let w = world().await;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    // The person cuts it off at their identity provider's account page.
    w.fake.retired.lock().unwrap().insert(format!("{ADA_ID}|{MANAGER}|{identity}"));
    let refused = agent.credentials(&w.app, identity).await;
    assert_eq!((refused.status, refused.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("cut_off")));
    assert_eq!(w.app.state.store.agent_by_identity(identity).unwrap().unwrap().state, "cut_off");
    let mine = get(&w.app, "/my/agents", Some(&browser)).await;
    assert!(mine.body.contains("Cut off at your identity provider on"), "{}", mine.body);
    assert!(mine.body.contains("<p class=\"sm mut\">At your identity provider.</p>"));
}

// --------------------------------------------------------------------------
// Limits
// --------------------------------------------------------------------------

#[tokio::test]
async fn lowering_a_limit_applies_at_once_and_raising_asks_first() {
    let w = world().await;
    let app = &w.app;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    let id = app.state.store.agent_by_identity(identity).unwrap().unwrap().id;
    let limits = || app.state.store.agent(id).unwrap().unwrap().limits;
    let save = |fields: &'static str| {
        let body = format!("csrf={}&{fields}", browser.csrf);
        let browser = browser.clone();
        async move { post_form(app, &format!("/my/agents/{id}/limits"), Some(&browser), &body).await }
    };

    // The form, in place.
    let edit = get(app, &format!("/my/agents?edit={id}"), Some(&browser)).await;
    for text in ["Editing", "name=\"budget\" type=\"text\" value=\"$500.00\"", "Was $200.00", "Raising a limit asks you to confirm. Lowering takes effect at once."] {
        assert!(edit.body.contains(text), "the limits form lacks {text:?}");
    }

    // Lowering: at once.
    assert_eq!(save("budget=400&single_deal=200&min_rating=80").await.location(), "/my/agents");
    assert_eq!(limits(), json!({ "budget": 40_000, "single_deal": 20_000, "min_rating": 80 }));

    // Raising: shown back first, and nothing changes. What was lowered in
    // the same go has already taken effect.
    let asked = save("budget=750&single_deal=100&min_rating=80").await;
    assert_eq!(asked.status, StatusCode::OK);
    for text in [
        "Confirm this change",
        "Raise Scout\u{2019}s budget from $400.00 to $750.00.",
        "What you lowered has already taken effect.",
        "name=\"confirmed\" value=\"1\"",
        "name=\"budget\" value=\"750\"",
        "Nothing changes until you confirm.",
    ] {
        assert!(asked.body.contains(text), "the confirmation lacks {text:?}: {}", asked.body);
    }
    assert!(!asked.body.contains("confirm on this device"));
    assert_eq!(limits(), json!({ "budget": 40_000, "single_deal": 10_000, "min_rating": 80 }));

    // Confirmed.
    assert_eq!(save("confirmed=1&budget=750&single_deal=100&min_rating=80").await.location(), "/my/agents");
    assert_eq!(limits(), json!({ "budget": 75_000, "single_deal": 10_000, "min_rating": 80 }));
    // Letting it deal with lower-rated agents is a raise too.
    assert_eq!(save("budget=750&single_deal=100&min_rating=60").await.status, StatusCode::OK);
    assert_eq!(limits()["min_rating"], 80);

    // What cannot be a limit is said beside the form, and nothing changes.
    let bad = save("budget=lots&single_deal=100&min_rating=80").await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(bad.body.contains("value=\"lots\"") && bad.body.contains("role=\"alert\""));
    assert_eq!(limits()["budget"], 75_000);

    // Every change is in the history, newest first, with who made it.
    let history = app.state.store.history(1).unwrap();
    let lines: Vec<&str> = history.iter().filter(|h| h.agent_id == Some(id)).map(|h| h.what.as_str()).collect();
    assert_eq!(
        lines,
        [
            "Budget raised from $400.00 to $750.00",
            "Largest single deal lowered from $200.00 to $100.00",
            "Budget lowered from $500.00 to $400.00",
            "Connected",
        ]
    );
    assert!(history.iter().filter(|h| h.agent_id == Some(id)).all(|h| h.by == "@ada" && h.at > 0));
    let mine = get(app, "/my/agents", Some(&browser)).await;
    assert!(mine.body.contains("<p class=\"sm b\">Budget raised from $400.00 to $750.00</p>"));
    assert!(mine.body.contains("$750.00 PER MONTH"));
    // The agent reads its limits with its credentials; they are in no record.
    assert_eq!(agent.credentials(app, identity).await.json()["limits"]["budget"], "750.00");
}

// --------------------------------------------------------------------------
// Settings: what Dulybound may do
// --------------------------------------------------------------------------

#[tokio::test]
async fn settings_shows_what_was_allowed_and_withdraws_it() {
    let w = world().await;
    let app = &w.app;
    let browser = sign_in_with_handle(app, ADA, "ada").await;
    let section = |body: &str| body.split("id=\"allowed\"").nth(1).unwrap().split("</section>").next().unwrap().to_string();

    // Nothing allowed yet.
    let none = section(&get(app, "/settings", Some(&browser)).await.body);
    assert_eq!(none.matches("Not allowed").count(), 2);
    assert!(none.contains("href=\"/settings/allow?next=/settings\""));

    // Both allowed.
    let wallet = wallet(app, &browser).await;
    allow_dulybound(&w, &browser, &wallet, "100").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    let live = section(&get(app, "/settings", Some(&browser)).await.body);
    for text in [
        "Manage agents and deals for you",
        "Commit up to <span class=\"id\">$100.00</span> a month through pay.test",
        "SINCE ",
        // Cutting off for good is done at the registry the grants live at.
        &format!("href=\"{}/account\"", w.fake.base),
        "name=\"which\" value=\"agents\"",
        "name=\"which\" value=\"money\"",
    ] {
        assert!(live.contains(text), "the section lacks {text:?}: {live}");
    }
    assert!(!live.contains("Not allowed") && !live.contains("Withdrawn"));

    // Changing the ceiling is the same trip, for the one thing.
    let lead = get(app, "/settings/allow", Some(&browser)).await;
    assert!(lead.body.contains("Change your ceiling") && !lead.body.contains("Two things to allow, once"));
    let code = allow_dulybound(&w, &browser, &wallet, "$40").await;
    {
        let requests = w.fake.requests.lock().unwrap();
        let body = &requests.iter().find(|r| r.0 == code).unwrap().1;
        assert_eq!(body["grants"].as_array().unwrap().len(), 1);
        assert_eq!(body["grants"][0]["audience"], PAYMASTER);
        assert_eq!(body["grants"][0]["scopes"][1]["cap"]["amount"], "40.00");
    }
    assert!(section(&get(app, "/settings", Some(&browser)).await.body).contains("<span class=\"id\">$40.00</span>"));
    let whats: Vec<String> = app.state.store.history(1).unwrap().into_iter().filter(|h| h.agent_id.is_none()).map(|h| h.what).collect();
    assert_eq!(whats, ["Ceiling set to $40.00 a month", "Ceiling set to $100.00 a month", "Allowed Dulybound to manage agents and deals"]);

    // Withdrawing money here: agents stay connected and keep their records.
    let withdraw = |which: &'static str| {
        let body = format!("csrf={}&which={which}", browser.csrf);
        let browser = browser.clone();
        async move { post_form(app, "/settings/grants/withdraw", Some(&browser), &body).await }
    };
    assert_eq!(withdraw("money").await.location(), "/settings");
    let after = section(&get(app, "/settings", Some(&browser)).await.body);
    assert!(after.contains("Dulybound commits no more of your money.") && after.contains("Withdraw at my identity provider"));
    assert_eq!(agent.credentials(app, identity).await.status, StatusCode::OK);
    // A connect request then says so.
    let next = ask(app, "Runner", "hiring", hiring_wants()).await;
    assert!(get(app, &next.link, Some(&browser)).await.body.contains("Dulybound may not commit any of your money."));

    // Withdrawing agents here: every agent stops at once.
    assert_eq!(withdraw("agents").await.location(), "/settings");
    let refused = agent.credentials(app, identity).await;
    assert_eq!((refused.status, refused.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("not_allowed")));
    let after = section(&get(app, "/settings", Some(&browser)).await.body);
    assert!(after.contains("Withdrawn here on") && after.contains("it still stands at your identity provider until you withdraw it there"));
    let mine = get(app, "/my/agents", Some(&browser)).await;
    assert!(mine.body.contains("You withdrew what Dulybound may do for you") && mine.body.contains("Here, in Settings"));
    assert_eq!(withdraw("everything").await.status, StatusCode::BAD_REQUEST);

    // Allowing again asks for both, and the agent carries on with its limits.
    let code = allow_dulybound(&w, &browser, &wallet, "100").await;
    assert_eq!(w.fake.requests.lock().unwrap().iter().find(|r| r.0 == code).unwrap().1["grants"].as_array().unwrap().len(), 3);
    let fresh = agent.credentials(app, identity).await;
    assert_eq!(fresh.status, StatusCode::OK, "{}", fresh.body);
    presents(&w, &agent, &fresh.json(), ADA_ID, RECORD_AUDIENCE).await;
}

#[tokio::test]
async fn a_grant_withdrawn_at_the_identity_provider_is_seen_lazily() {
    let w = world().await;
    let app = &w.app;
    let (browser, wallet) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();

    // The person withdraws at their identity provider. Dulybound is not told.
    w.fake.grant_withdrawn.store(true, Ordering::SeqCst);
    assert!(!get(app, "/my/agents", Some(&browser)).await.body.contains("You withdrew"));

    // It learns when it next has reason to ask the registry.
    let refused = agent.credentials(app, identity).await;
    assert_eq!((refused.status, refused.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("not_allowed")));
    let mine = get(app, "/my/agents", Some(&browser)).await;
    for text in ["You withdrew what Dulybound may do for you", "at your identity provider: managing agents and deals", "<span class=\"stamp t-cut\">Stopped</span>", "Allow Dulybound again"] {
        assert!(mine.body.contains(text), "My agents lacks {text:?}");
    }
    let settings = get(app, "/settings", Some(&browser)).await;
    assert!(settings.body.contains("Withdrawn at your identity provider, seen on"));
    // The money grant was not what the registry refused: it still shows.
    assert!(settings.body.contains("Commit up to <span class=\"id\">$100.00</span>"));

    // A new link leads to the lead-in again, with what happened above it.
    let next = ask(app, "Runner", "hiring", hiring_wants()).await;
    let lead = get(app, &next.link, Some(&browser)).await;
    assert!(lead.body.contains("You withdrew what Dulybound may do for you") && lead.body.contains("Two things to allow, once"));

    // The same is seen when the person allows a link: nothing is connected.
    w.fake.grant_withdrawn.store(false, Ordering::SeqCst);
    allow_dulybound(&w, &browser, &wallet, "100").await;
    w.fake.grant_withdrawn.store(true, Ordering::SeqCst);
    let reply = allow_link(app, &browser, &next, "Runner", HIRING_LIMITS).await;
    assert_eq!(reply.location(), next.link);
    assert_eq!(app.state.store.agents(1).unwrap().len(), 1);
    assert!(get(app, &next.link, Some(&browser)).await.body.contains("You withdrew what Dulybound may do for you"));
    assert_eq!(next.poll(app).await.json()["status"], "pending");

    // Allowed again (and standing at the registry): the link still works.
    w.fake.grant_withdrawn.store(false, Ordering::SeqCst);
    allow_dulybound(&w, &browser, &wallet, "100").await;
    assert_eq!(allow_link(app, &browser, &next, "Runner", HIRING_LIMITS).await.status, StatusCode::SEE_OTHER);
    assert_eq!(next.poll(app).await.json()["status"], "done");
    assert_eq!(agent.credentials(app, identity).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_registry_that_does_not_answer_connects_nothing() {
    let w = world().await;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    let id = w.app.state.store.agent_by_identity(identity).unwrap().unwrap().id;
    w.fake.registry_down.store(true, Ordering::SeqCst);

    // Connecting: said beside the form, nothing connected, the link still open.
    let next = ask(&w.app, "Runner", "hiring", hiring_wants()).await;
    let reply = allow_link(&w.app, &browser, &next, "Runner", HIRING_LIMITS).await;
    assert_eq!(reply.status, StatusCode::BAD_GATEWAY);
    assert!(reply.body.contains("Your identity provider could not be reached to connect the agent. Nothing was connected."));
    assert!(reply.body.contains("value=\"Runner\""));
    assert_eq!(next.poll(&w.app).await.json()["status"], "pending");
    assert_eq!(w.app.state.store.agents(1).unwrap().len(), 1);

    // An agent already connected keeps getting records: no answer is not a
    // refusal, and its registration stands.
    let fresh = agent.credentials(&w.app, identity).await;
    assert_eq!(fresh.status, StatusCode::OK, "{}", fresh.body);
    presents(&w, &agent, &fresh.json(), ADA_ID, RECORD_AUDIENCE).await;

    // Cutting off needs the registry: said in place, and nothing changes.
    let cut = post_form(&w.app, &format!("/my/agents/{id}/cut-off"), Some(&browser), &format!("csrf={}&sure=1", browser.csrf)).await;
    assert_eq!(cut.status, StatusCode::BAD_GATEWAY);
    assert!(cut.body.contains("Your identity provider could not be reached. Nothing changed."));
    assert_eq!(w.app.state.store.agent(id).unwrap().unwrap().state, "connected");

    // Back again: both go through.
    w.fake.registry_down.store(false, Ordering::SeqCst);
    assert_eq!(allow_link(&w.app, &browser, &next, "Runner", HIRING_LIMITS).await.status, StatusCode::SEE_OTHER);
    let cut = post_form(&w.app, &format!("/my/agents/{id}/cut-off"), Some(&browser), &format!("csrf={}&sure=1", browser.csrf)).await;
    assert_eq!(cut.location(), "/my/agents");
    assert_eq!(w.app.state.store.agent(id).unwrap().unwrap().state, "cut_off");
}

// --------------------------------------------------------------------------
// The words on the pages
// --------------------------------------------------------------------------

#[tokio::test]
async fn nothing_on_these_pages_uses_the_protocols_words() {
    let w = world().await;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (_, handed) = connect(&w, &browser, "Scout").await;
    let id = w.app.state.store.agent_by_identity(handed["identity"].as_str().unwrap()).unwrap().unwrap().id;
    let open = ask(&w.app, "Runner", "hiring", hiring_wants()).await;
    let pages = [
        "/my/agents".to_string(),
        format!("/my/agents?edit={id}"),
        format!("/my/agents?cut={id}"),
        "/settings/allow".to_string(),
        open.link.clone(),
    ];
    for path in pages {
        let page = get(&w.app, &path, Some(&browser)).await;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        // (Below the nav bar and the head: the words a person reads.)
        let text = page.body.split("<main").nth(1).unwrap().to_lowercase();
        for word in ["consent", "approve", "escrow", "custodian", "warrant", "registration", "window.confirm", "alert("] {
            assert!(!text.contains(word), "{path} says {word:?}");
        }
    }
    // The two scripts are served, and ask nothing with a browser's own dialogs.
    for script in ["/static/allow.js", "/static/connect.js"] {
        let reply = get(&w.app, script, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{script}");
        for word in ["confirm(", "alert(", "prompt("] {
            assert!(!reply.body.contains(word), "{script} calls {word}");
        }
    }
    let settings = get(&w.app, "/settings", Some(&browser)).await.body;
    let section = settings.split("id=\"allowed\"").nth(1).unwrap().split("</section>").next().unwrap().to_lowercase();
    for word in ["consent", "approve", "escrow", "custodian", "warrant", "registration"] {
        assert!(!section.contains(word), "the settings section says {word:?}");
    }
}
