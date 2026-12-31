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

use std::sync::atomic::Ordering;

use axum::http::{header, Request, StatusCode};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use browserid_agent::manager::request_proof;
use browserid_agent::{DeviceAgent, DeviceCredential};
use browserid_core::chain::{object_hash, AgentRecord, AgentRegistration, MANAGE_AGENTS};
use browserid_core::device::{DeviceCert, Warrant};
use browserid_core::{KeyPair, Purpose};
use common::world::*;
use common::*;
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const BEN: &str = "ben@example.com";
const ADA_ID: &str = "ada@users.dulybound.test";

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
    assert!(arrive.body.contains("<h1 class=\"h2\">Sign in to continue</h1>") && arrive.body.contains("You need to sign in to see this request."));
    assert!(!arrive.body.contains("No password"));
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

    // 4. The lead-in: one thing, before the wallet.
    let lead = get(app, &agent.link, Some(&browser)).await;
    assert_eq!(lead.status, StatusCode::OK);
    for text in [
        "Let Dulybound manage your agents",
        "identities are kept by BrowserID. It will ask you to confirm.",
        ">Continue</button>",
        "/include.js",
    ] {
        assert!(lead.body.contains(text), "the lead-in lacks {text:?}");
    }
    // Allowing the link before then does nothing.
    let early = allow_link(app, &browser, &agent, "Scout", HIRING_LIMITS).await;
    assert_eq!(early.location(), agent.link);
    assert!(app.state.store.agents(1).unwrap().is_empty());

    // 5. The trip: ONE request at the broker, for everything.
    let filed = post_json(app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({})).await;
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
                { "audience": RECORD_AUDIENCE, "scopes": ["manage:agents", "record:write", "record:read"] },
                { "audience": RELAY_AUDIENCE, "scopes": ["manage:agents", "message"] },
            ])
        );
    }
    // Asking again while it is open files nothing new.
    let again = post_json(app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({})).await;
    assert_eq!(again.json()["code"], code.as_str());
    assert_eq!(w.fake.requests.lock().unwrap().len(), 1);
    let poll = |browser: Browser| async move { post_json(app, "/api/grants/poll", Some(&browser), Some(&browser.csrf), json!({})).await };
    assert_eq!(poll(browser.clone()).await.json()["status"], "pending");
    let wallet = wallet(app, &browser).await;
    wallet.allow(&w.fake, &code);
    assert_eq!(poll(browser.clone()).await.json()["status"], "allowed");
    assert_eq!(poll(browser.clone()).await.json()["status"], "none");
    let grants = app.state.store.grants(1).unwrap();
    assert_eq!(grants.len(), 2);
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
        "<span class=\"lbl\">Pays with</span><div class=\"grow\"><span class=\"b\">Test money</span></div>",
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
        assert_eq!(calls[0].1["agent"], "ada+scout.sandbox@users.dulybound.test");
        assert_eq!(Warrant::parse(calls[0].1["warrant"].as_str().unwrap()).unwrap().claims().audience, RECORD_AUDIENCE);
    }
    let row = app.state.store.agent_by_identity("ada+scout.sandbox@users.dulybound.test").unwrap().unwrap();
    assert_eq!((row.kind.as_str(), row.state.as_str(), row.paused), ("hiring", "connected", false));
    assert_eq!(row.limits, json!({ "budget": 30_000, "single_deal": 15_000, "min_rating": 85, "held": 0, "deliver_hours": 6, "review_hours": 6, "max_revisions": 2 }));
    assert_eq!(row.public_key, agent.key.public_key().to_typed());
    assert_eq!(AgentRegistration::parse(&row.registration).unwrap().claims().grantee, row.identity);

    // The agent learns of it, and is handed what it needs.
    let handed = agent.poll(app).await.json();
    assert_eq!(handed["status"], "done");
    assert_eq!(handed["identity"], "ada+scout.sandbox@users.dulybound.test");
    assert_eq!(handed["owner"], ADA_ID);
    assert_eq!(handed["manager"], MANAGER);
    assert_eq!(handed["idp"], format!("https://{HANDLE_DOMAIN}"));
    assert_eq!(handed["access_mint"], format!("https://{HANDLE_DOMAIN}/access/mint"));
    assert_eq!(handed["refresh"], format!("{ORIGIN}/api/agents/credentials"));
    assert_eq!(handed["holder"], row.holder.as_str());
    assert_eq!(handed["limits"], json!({ "budget": "300.00", "single_deal": "150.00", "max_job": "0.00", "min_rating": 85, "refuse_open_debt": 1, "held": 0, "deliver_hours": 6, "review_hours": 6, "max_revisions": 2 }));
    let audiences: Vec<&str> = handed["grants"].as_array().unwrap().iter().map(|g| g["audience"].as_str().unwrap()).collect();
    assert_eq!(audiences, [RECORD_AUDIENCE, RELAY_AUDIENCE], "nothing is handed over for the paymaster");
    let device_cert = DeviceCert::parse(handed["device_cert"].as_str().unwrap()).unwrap();
    device_cert.verify(&app.state.keypair.public_key()).unwrap();
    assert_eq!(device_cert.public_key(), &agent.key.public_key());
    assert_eq!(device_cert.purpose(), Purpose::Authentication);

    // The verifier accepts what the agent presents, at both audiences.
    let scopes = presents(&w, &agent, &handed, ADA_ID, RECORD_AUDIENCE).await;
    assert_eq!(scopes, bare(&["record:write", "record:read"]));
    assert_eq!(presents(&w, &agent, &handed, ADA_ID, RELAY_AUDIENCE).await, bare(&["message"]));

    // My agents shows it, with its limits and its history.
    let mine = agents_pages(app, &browser).await;
    assert_eq!(mine.status, StatusCode::OK);
    for text in ["<p class=\"b\">Scout <span class=\"stamp t-test\">Sandbox</span></p>", "$300.00 PER MONTH", "<p class=\"sm b\">Connected</p>", "By @ada.", "href=\"/agents/ada/scout.sandbox\""] {
        assert!(mine.body.contains(text), "My agents lacks {text:?}");
    }
    assert!(!mine.body.contains("Let Dulybound manage your agents"));
}

// --------------------------------------------------------------------------
// The trip, declined
// --------------------------------------------------------------------------

#[tokio::test]
async fn declining_at_the_wallet_changes_nothing() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    let filed = post_json(&w.app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({})).await;
    wallet.decline(&w.fake, filed.json()["code"].as_str().unwrap());
    let polled = post_json(&w.app, "/api/grants/poll", Some(&browser), Some(&browser.csrf), json!({})).await;
    assert_eq!(polled.json()["status"], "declined");
    assert!(w.app.state.store.grants(1).unwrap().is_empty());
    // The page has the canvas's "not allowed" card ready, and My agents still asks.
    let lead = get(&w.app, "/settings/allow?next=/my/agents", Some(&browser)).await;
    assert!(lead.body.contains("Dulybound was not allowed to manage agents for you"));
    assert!(lead.body.contains("data-next=\"/my/agents\""));
    assert!(agents_pages(&w.app, &browser).await.body.contains("Let Dulybound manage your agents"));
    // The grants endpoints are the signed-in person's own.
    assert_eq!(post_json(&w.app, "/api/grants/request", None, None, json!({})).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(post_json(&w.app, "/api/grants/request", Some(&browser), None, json!({})).await.status, StatusCode::FORBIDDEN);
}

// The broker signed people's grants in the retired browserid-warrant-v1
// format until 2026-12-14, and agents refuse a bundle carrying one. Dulybound
// keeps none that arrive, and asks again for any it already holds.
#[tokio::test]
async fn a_grant_in_the_retired_v1_format_is_not_kept_and_one_held_is_asked_for_again() {
    let w = world().await;
    let ada = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &ada).await;
    let filed = post_json(&w.app, "/api/grants/request", Some(&ada), Some(&ada.csrf), json!({})).await;
    wallet.allow_v1(&w.fake, filed.json()["code"].as_str().unwrap());
    let polled = post_json(&w.app, "/api/grants/poll", Some(&ada), Some(&ada.csrf), json!({})).await;
    assert_eq!(polled.json()["status"], "failed");
    assert!(w.app.state.store.grants(1).unwrap().is_empty());

    // Held from before the fix: both manager grants in v1.
    for (audience, scopes) in [
        (RECORD_AUDIENCE, vec!["manage:agents", "record:write", "record:read"]),
        (RELAY_AUDIENCE, vec!["manage:agents", "message"]),
    ] {
        let pair = wallet.v1_pair(ADA_ID, MANAGER, "svc.dulybound-manager", audience, scopes.into_iter().map(String::from).collect());
        let exp = chrono::Utc::now().timestamp() + 86_400;
        w.app.state.store.put_grant(1, audience, &pair, None, exp).unwrap();
    }
    assert!(agents_pages(&w.app, &ada).await.body.contains("Let Dulybound manage your agents"));
    // Allowing again, now in v2, replaces them.
    allow_dulybound(&w, &ada, &wallet).await;
    assert!(w.app.state.store.grants(1).unwrap().iter().all(|g| g.current_format()));
    assert!(!agents_pages(&w.app, &ada).await.body.contains("Let Dulybound manage your agents"));
}

#[tokio::test]
async fn grants_the_wallet_did_not_sign_for_this_person_are_not_kept() {
    let w = world().await;
    let ada = sign_in_with_handle(&w.app, ADA, "ada").await;
    let ben = sign_in_with_handle(&w.app, BEN, "ben").await;
    // Ben's wallet answers Ada's request: its config cert is for ben@….
    let bens_wallet = wallet(&w.app, &ben).await;
    let filed = post_json(&w.app, "/api/grants/request", Some(&ada), Some(&ada.csrf), json!({})).await;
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
    ] {
        assert!(request.body.contains(text), "a selling request lacks {text:?}");
    }
    assert!(!request.body.contains("name=\"budget\""));
    // No lines of explanation under the form (bean 7rkb).
    assert!(!request.body.contains("It can never") && !request.body.contains("Allow is off until"));
    let reply = allow_link(&w.app, &browser, &agent, "Examiner", "max_job=400&min_rating=60").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let handed = agent.poll(&w.app).await.json();
    assert_eq!(handed["status"], "done");
    assert_eq!(handed["kind"], "selling");
    assert_eq!(
        handed["limits"],
        json!({ "budget": "0.00", "single_deal": "0.00", "max_job": "400.00", "min_rating": 60, "refuse_open_debt": 1, "held": 0, "deliver_hours": 6, "review_hours": 6, "max_revisions": 2 })
    );
    presents(&w, &agent, &handed, ADA_ID, RECORD_AUDIENCE).await;
    // No second trip to the wallet.
    assert_eq!(w.fake.requests.lock().unwrap().len(), filed_before);
    let mine = agents_pages(&w.app, &browser).await;
    assert!(mine.body.contains("<span class=\"id\">$400.00</span>") && !mine.body.contains("t-working"));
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
    assert!(page.body.contains("The codes do not match") && page.body.contains("This link did not come from your agent."));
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
        assert_eq!(claims.grantee, "ada+scout.sandbox@users.dulybound.test");
        // Twenty-four hours, and the limits are nowhere in it.
        assert_eq!(claims.exp - claims.iat, 24 * 3600);
        assert_eq!(grant["expires_at"], claims.exp);
        let payload = String::from_utf8(B64.decode(parts[0].split('.').nth(1).unwrap()).unwrap()).unwrap();
        // Not a substring search for "500": a time or a hash can hold those
        // digits by chance. No field names a limit, and no value is one.
        fn walk(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(m) => m.iter().for_each(|(k, v)| { out.push(k.clone()); walk(v, out) }),
                Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
                Value::String(s) => out.push(s.clone()),
                Value::Number(n) => out.push(n.to_string()),
                _ => {}
            }
        }
        let mut seen = vec![];
        walk(&serde_json::from_str(&payload).unwrap(), &mut seen);
        for x in &seen {
            assert!(!x.contains("budget") && !x.contains("limit"), "{x}");
            assert!(!["500", "500.00", "$500.00", "50000"].contains(&x.as_str()), "{x}");
        }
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
    assert_eq!(post_form(app, &format!("/my/agents/{id}/pause"), Some(&browser), &csrf).await.location(), format!("/my/agents/{id}"));
    let refused = agent.credentials(app, identity).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.json()["reason"], "paused");
    let polled = agent.poll(app).await;
    assert_eq!((polled.status, polled.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("paused")));
    let mine = agents_pages(app, &browser).await;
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
    assert_eq!(first.location(), format!("/my/agents/{id}?cut=1"));
    let step = get(app, &format!("/my/agents/{id}?cut=1"), Some(&browser)).await;
    assert!(step.body.contains("Cut off Scout for good.") && step.body.contains("name=\"sure\" value=\"1\""));
    assert_eq!(app.state.store.agent(id).unwrap().unwrap().state, "connected");

    // Confirmed: stopped here, then retired at the registry.
    let cut = post_form(app, &format!("/my/agents/{id}/cut-off"), Some(&browser), &format!("{csrf}&sure=1")).await;
    assert_eq!(cut.location(), format!("/my/agents/{id}"));
    w.retire().await;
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
    let mine = agents_pages(app, &browser).await;
    for text in ["t-cut", "Cut off by you on", "Remove from this list"] {
        assert!(mine.body.contains(text), "My agents lacks {text:?}");
    }
    assert!(!mine.body.contains("It cannot be resumed here"));
    assert!(!mine.body.contains(">Resume</button>") && !mine.body.contains(">Pause</button>"));

    // While it is in the list its name stays its own.
    let second = ask(app, "Scout", "hiring", hiring_wants()).await;
    let reply = allow_link(app, &browser, &second, "Scout", HIRING_LIMITS).await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert!(reply.body.contains("Remove it there to use the name again"));
    // Under another name, the same link connects.
    assert_eq!(allow_link(app, &browser, &second, "Scout-Two", HIRING_LIMITS).await.status, StatusCode::SEE_OTHER);
    assert_eq!(second.poll(app).await.json()["identity"], "ada+scout-two.sandbox@users.dulybound.test");

    // Removed from the list: gone from the page, kept in the database.
    post_form(app, &format!("/my/agents/{id}/remove"), Some(&browser), &csrf).await;
    assert_eq!(app.state.store.agent(id).unwrap().unwrap().state, "removed");
    assert!(!agents_pages(app, &browser).await.body.contains("<p class=\"b\">Scout <span class=\"stamp t-test\">Sandbox</span></p>"));
    assert_eq!(agent.credentials(app, identity).await.json()["reason"], "removed");
    assert_eq!(post_form(app, &format!("/my/agents/{id}/pause"), Some(&browser), &csrf).await.status, StatusCode::NOT_FOUND);

    // Removing one that is still connected retires it too.
    let two = app.state.store.agent_by_identity("ada+scout-two.sandbox@users.dulybound.test").unwrap().unwrap().id;
    let retired_before = w.fake.retired.lock().unwrap().len();
    post_form(app, &format!("/my/agents/{two}/remove"), Some(&browser), &csrf).await;
    w.retire().await;
    assert_eq!(w.fake.retired.lock().unwrap().len(), retired_before + 1);
    assert_eq!(app.state.store.agent(two).unwrap().unwrap().state, "removed");
}

#[tokio::test]
async fn a_new_agent_is_a_sandbox_agent_with_a_sandbox_address() {
    let w = world().await;
    let app = &w.app;
    let store = &app.state.store;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (_, handed) = connect(&w, &browser, "Scout").await;
    assert_eq!(handed["identity"], "ada+scout.sandbox@users.dulybound.test");
    let scout = store.agent_by_identity("ada+scout.sandbox@users.dulybound.test").unwrap().unwrap();
    assert_eq!((scout.name.as_str(), scout.display.as_str(), scout.world.as_str(), scout.test), ("scout.sandbox", "Scout", "sandbox", true));
    let page = get(app, &format!("/my/agents/{}", scout.id), Some(&browser)).await.body;
    for text in ["<span class=\"stamp t-test\">Sandbox</span>", "<p class=\"id mut\">ada+scout.sandbox@users.dulybound.test</p>", "href=\"/agents/ada/scout.sandbox\""] {
        assert!(page.contains(text), "the agent's page lacks {text:?}");
    }

    // An agent from before sandbox addresses holds the plain one. It is a
    // sandbox agent all the same, and its name is taken.
    let key = KeyPair::generate().public_key().to_string();
    let limits = json!({ "budget": 1_000 });
    store.create_connect_link("OLD-LNK", "a test machine", "Clerk", "hiring", &limits, &key, 900).unwrap();
    let older = dulybound::store::NewAgent {
        identity: "ada+clerk@users.dulybound.test",
        account_id: scout.account_id,
        name: "clerk",
        display: "Clerk",
        label: "a test machine",
        kind: "hiring",
        limits: &limits,
        registration: "",
        public_key: &key,
        holder: "agent:clerk",
    };
    let clerk = store.connect_agent("OLD-LNK", &older, "@ada", "").unwrap().expect("the link was open");
    assert!(store.agent(clerk).unwrap().unwrap().test);
    let again = ask(app, "Clerk", "hiring", hiring_wants()).await;
    let reply = allow_link(app, &browser, &again, "Clerk", HIRING_LIMITS).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert!(reply.body.contains("You already have an agent named Clerk."));
    assert!(store.agent_by_identity("ada+clerk.sandbox@users.dulybound.test").unwrap().is_none());

    // The ending is Dulybound's own: nobody names an agent with it.
    let odd = ask(app, "Odd", "hiring", hiring_wants()).await;
    let reply = allow_link(app, &browser, &odd, "Odd.sandbox", HIRING_LIMITS).await;
    assert_ne!(reply.status, StatusCode::SEE_OTHER);
    assert!(reply.body.contains("does not end in .sandbox"), "{}", reply.body);

    // Which world an agent is in is kept with it, never read from its address.
    store.set_agent_world(scout.id, dulybound::store::WORLD_LIVE).unwrap();
    let live = store.agent(scout.id).unwrap().unwrap();
    assert_eq!((live.identity.as_str(), live.test), ("ada+scout.sandbox@users.dulybound.test", false));
}

#[tokio::test]
async fn a_removed_agents_name_can_be_connected_again() {
    let w = world().await;
    let app = &w.app;
    let (browser, _) = person(&w, ADA, "ada").await;
    let csrf = format!("csrf={}", browser.csrf);
    let (first, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap().to_string();
    let before = app.state.store.agent_by_identity(&identity).unwrap().unwrap();
    let listing = dulybound::store::Listing { agent_id: before.id, summary: "Summaries".into(), kind: "other".into(), offers: vec![], terms: vec![], listed: true, updated_at: 1, updated_by: "owner".into() };
    app.state.store.put_listing(&listing).unwrap();

    // The registry holds no registration of it under this manager (it was
    // made when the manager went by another address): Remove still removes.
    let key = format!("{ADA_ID}|{MANAGER}|{identity}");
    w.fake.registrations.lock().unwrap().remove(&key);
    let removed = post_form(app, &format!("/my/agents/{}/remove", before.id), Some(&browser), &csrf).await;
    assert_eq!(removed.location(), "/my/agents");
    assert_eq!(app.state.store.agent(before.id).unwrap().unwrap().state, "removed");
    w.retire().await;
    assert!(w.fake.retired.lock().unwrap().is_empty() && app.state.store.retirements_of(&identity).unwrap().is_empty());

    // The same name again: the same agent, with the new key and nothing listed.
    let second = ask(app, "Scout", "hiring", hiring_wants()).await;
    assert_eq!(allow_link(app, &browser, &second, "Scout", HIRING_LIMITS).await.status, StatusCode::SEE_OTHER);
    assert_eq!(second.poll(app).await.json()["identity"], identity.as_str());
    let after = app.state.store.agent_by_identity(&identity).unwrap().unwrap();
    assert_eq!((after.id, after.state.as_str(), after.paused), (before.id, "connected", false));
    assert_ne!(after.public_key, before.public_key);
    assert!(app.state.store.listing(after.id).unwrap().is_none());
    let history = app.state.store.history(after.account_id).unwrap();
    for what in ["Connected", "Removed", "Connected again"] {
        assert!(history.iter().any(|h| h.what == what && h.agent_id == Some(after.id)), "history lacks {what:?}");
    }
    assert!(agents_pages(app, &browser).await.body.contains("<p class=\"b\">Scout <span class=\"stamp t-test\">Sandbox</span></p>"));
    // The key it had before gets nothing.
    assert_ne!(first.credentials(app, &identity).await.status, StatusCode::OK);
    assert_eq!(second.credentials(app, &identity).await.status, StatusCode::OK);

    // Removed while registered: the registry retires it. Connected once
    // more it has a registration of its own, and the old one stays ended.
    let old = w.fake.registrations.lock().unwrap()[&key].clone();
    post_form(app, &format!("/my/agents/{}/remove", after.id), Some(&browser), &csrf).await;
    let third = ask(app, "Scout", "hiring", hiring_wants()).await;
    assert_eq!(allow_link(app, &browser, &third, "Scout", HIRING_LIMITS).await.status, StatusCode::SEE_OTHER);
    w.retire().await;
    let handed = third.poll(app).await.json();
    presents(&w, &third, &handed, ADA_ID, RECORD_AUDIENCE).await;
    let new = w.fake.registrations.lock().unwrap()[&key].clone();
    assert!(!w.fake.live(&old) && w.fake.live(&new));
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
    let mine = agents_pages(&w.app, &browser).await;
    assert!(mine.body.contains("Cut off at BrowserID on"), "{}", mine.body);
    assert!(mine.body.contains("<p class=\"sm mut\">At BrowserID.</p>"));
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
    let edit = get(app, &format!("/my/agents/{id}?edit=limits"), Some(&browser)).await;
    for text in ["Editing", "name=\"budget\" type=\"text\" value=\"$500.00\"", "Was $200.00", "Raising a limit asks you to confirm. Lowering takes effect at once."] {
        assert!(edit.body.contains(text), "the limits form lacks {text:?}");
    }

    // Lowering: at once.
    assert_eq!(save("budget=400&single_deal=200&min_rating=80").await.location(), format!("/my/agents/{id}"));
    assert_eq!(limits(), json!({ "budget": 40_000, "single_deal": 20_000, "min_rating": 80, "held": 0, "deliver_hours": 6, "review_hours": 6, "max_revisions": 2 }));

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
        "name=\"was_budget\" value=\"40000\"",
    ] {
        assert!(asked.body.contains(text), "the confirmation lacks {text:?}: {}", asked.body);
    }
    assert!(!asked.body.contains("confirm on this device") && !asked.body.contains("Nothing changes until you confirm."));
    assert_eq!(limits(), json!({ "budget": 40_000, "single_deal": 10_000, "min_rating": 80, "held": 0, "deliver_hours": 6, "review_hours": 6, "max_revisions": 2 }));

    // What was lowered since, in another tab, stays so: the question named the
    // budget alone, and is put again.
    save("budget=400&single_deal=10&min_rating=80").await;
    assert_eq!(save("confirmed=1&was_budget=40000&budget=750&single_deal=100&min_rating=80").await.status, StatusCode::OK);
    assert_eq!((limits()["budget"].clone(), limits()["single_deal"].clone()), (json!(40_000), json!(1_000)));
    // Nor is a raise confirmed from another figure than it was asked about.
    assert_eq!(save("confirmed=1&was_budget=50000&budget=750&single_deal=10&min_rating=80").await.status, StatusCode::OK);
    assert_eq!(limits()["budget"], 40_000);

    // Confirmed.
    assert_eq!(save("confirmed=1&was_budget=40000&was_single_deal=1000&budget=750&single_deal=100&min_rating=80").await.location(), format!("/my/agents/{id}"));
    assert_eq!(limits(), json!({ "budget": 75_000, "single_deal": 10_000, "min_rating": 80, "held": 0, "deliver_hours": 6, "review_hours": 6, "max_revisions": 2 }));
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
            "Largest single deal raised from $10.00 to $100.00",
            "Budget raised from $400.00 to $750.00",
            "Largest single deal lowered from $100.00 to $10.00",
            "Largest single deal lowered from $200.00 to $100.00",
            "Budget lowered from $500.00 to $400.00",
            "Connected",
        ]
    );
    assert!(history.iter().filter(|h| h.agent_id == Some(id)).all(|h| h.by == "@ada" && h.at > 0));
    let mine = agents_pages(app, &browser).await;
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
    assert_eq!(none.matches("Not allowed").count(), 1);
    assert!(none.contains("href=\"/settings/allow?next=/settings\""));

    // Allowed.
    let wallet = wallet(app, &browser).await;
    allow_dulybound(&w, &browser, &wallet).await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    let live = section(&get(app, "/settings", Some(&browser)).await.body);
    for text in [
        "Manage agents and deals for you",
        "SINCE ",
        // Cutting off for good is done at the registry the grants live at.
        &format!("href=\"{}/account\"", w.fake.base),
        "action=\"/settings/grants/withdraw\"",
    ] {
        assert!(live.contains(text), "the section lacks {text:?}: {live}");
    }
    assert!(!live.contains("Not allowed") && !live.contains("Withdrawn"));

    // Nothing more to ask: the lead-in goes on, and no request is filed.
    assert_eq!(get(app, "/settings/allow?next=/payments", Some(&browser)).await.location(), "/payments");
    let more = post_json(app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({})).await;
    assert_eq!(more.status, StatusCode::BAD_REQUEST);
    let whats: Vec<String> = app.state.store.history(1).unwrap().into_iter().filter(|h| h.agent_id.is_none()).map(|h| h.what).collect();
    assert_eq!(whats, ["Allowed Dulybound to manage agents and deals"]);

    let withdraw = || {
        let body = format!("csrf={}", browser.csrf);
        let browser = browser.clone();
        async move { post_form(app, "/settings/grants/withdraw", Some(&browser), &body).await }
    };
    // Withdrawing agents here: every agent stops at once.
    assert_eq!(withdraw().await.location(), "/settings");
    let refused = agent.credentials(app, identity).await;
    assert_eq!((refused.status, refused.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("not_allowed")));
    let after = section(&get(app, "/settings", Some(&browser)).await.body);
    assert!(after.contains("Withdrawn here on") && after.contains("it still stands at BrowserID until you withdraw it there"));
    let mine = agents_pages(app, &browser).await;
    assert!(mine.body.contains("You withdrew what Dulybound may do for you") && mine.body.contains("Here, in Settings"));

    // Allowing again, and the agent carries on with its limits.
    let code = allow_dulybound(&w, &browser, &wallet).await;
    assert_eq!(w.fake.requests.lock().unwrap().iter().find(|r| r.0 == code).unwrap().1["grants"].as_array().unwrap().len(), 2);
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
    assert!(!agents_pages(app, &browser).await.body.contains("You withdrew"));

    // It learns when it next has reason to ask the registry.
    let refused = agent.credentials(app, identity).await;
    assert_eq!((refused.status, refused.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some("not_allowed")));
    let mine = agents_pages(app, &browser).await;
    for text in ["You withdrew what Dulybound may do for you", "at BrowserID: managing agents and deals", "<span class=\"stamp t-cut\">Stopped</span>", "Allow Dulybound again"] {
        assert!(mine.body.contains(text), "My agents lacks {text:?}");
    }
    let settings = get(app, "/settings", Some(&browser)).await;
    assert!(settings.body.contains("Withdrawn at BrowserID, seen on"));

    // A new link leads to the lead-in again, with what happened above it.
    let next = ask(app, "Runner", "hiring", hiring_wants()).await;
    let lead = get(app, &next.link, Some(&browser)).await;
    assert!(lead.body.contains("You withdrew what Dulybound may do for you") && lead.body.contains("Let Dulybound manage your agents"));

    // The same is seen when the person allows a link: nothing is connected.
    w.fake.grant_withdrawn.store(false, Ordering::SeqCst);
    allow_dulybound(&w, &browser, &wallet).await;
    w.fake.grant_withdrawn.store(true, Ordering::SeqCst);
    let reply = allow_link(app, &browser, &next, "Runner", HIRING_LIMITS).await;
    assert_eq!(reply.location(), next.link);
    assert_eq!(app.state.store.agents(1).unwrap().len(), 1);
    assert!(get(app, &next.link, Some(&browser)).await.body.contains("You withdrew what Dulybound may do for you"));
    assert_eq!(next.poll(app).await.json()["status"], "pending");

    // Allowed again (and standing at the registry): the link still works.
    w.fake.grant_withdrawn.store(false, Ordering::SeqCst);
    allow_dulybound(&w, &browser, &wallet).await;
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
    assert!(reply.body.contains("BrowserID could not be reached to connect the agent. Nothing was connected."));
    assert!(reply.body.contains("value=\"Runner\""));
    assert_eq!(next.poll(&w.app).await.json()["status"], "pending");
    assert_eq!(w.app.state.store.agents(1).unwrap().len(), 1);

    // An agent already connected keeps getting records: no answer is not a
    // refusal, and its registration stands.
    let fresh = agent.credentials(&w.app, identity).await;
    assert_eq!(fresh.status, StatusCode::OK, "{}", fresh.body);
    presents(&w, &agent, &fresh.json(), ADA_ID, RECORD_AUDIENCE).await;

    // Cutting off does not need it: the agent is stopped here, and retired
    // there when it answers.
    let cut = post_form(&w.app, &format!("/my/agents/{id}/cut-off"), Some(&browser), &format!("csrf={}&sure=1", browser.csrf)).await;
    assert_eq!(cut.location(), format!("/my/agents/{id}"));
    assert_eq!(w.app.state.store.agent(id).unwrap().unwrap().state, "cut_off");
    assert_eq!(agent.credentials(&w.app, identity).await.json()["reason"], "cut_off");
    w.retire().await;
    assert!(w.fake.retired.lock().unwrap().is_empty());
    // Its name is not connected again while what it was still stands there.
    post_form(&w.app, &format!("/my/agents/{id}/remove"), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    let again = ask(&w.app, "Scout", "hiring", hiring_wants()).await;
    assert_eq!(allow_link(&w.app, &browser, &again, "Scout", HIRING_LIMITS).await.status, StatusCode::BAD_GATEWAY);

    // Back again: connecting goes through, and in a minute the retiring.
    w.fake.registry_down.store(false, Ordering::SeqCst);
    assert_eq!(allow_link(&w.app, &browser, &next, "Runner", HIRING_LIMITS).await.status, StatusCode::SEE_OTHER);
    w.retire().await;
    assert!(w.fake.retired.lock().unwrap().is_empty());
    w.app.advance(61);
    w.retire().await;
    assert!(w.fake.retired.lock().unwrap().contains(&format!("{ADA_ID}|{MANAGER}|{identity}")));
}

/// Settings, Remove account: the person types their handle; the agents are
/// stopped, whether or not the registry answers; then nothing is left, and the same address signs up anew.
#[tokio::test]
async fn an_account_is_removed_and_made_anew() {
    let w = world().await;
    let app = &w.app;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap().to_string();
    let ben = sign_in_with_handle(app, BEN, "ben").await;
    let kept = |app: &App| app.state.store.account_by_handle("ada").unwrap().is_some() && app.state.store.agent_by_identity(&identity).unwrap().is_some_and(|a| a.state == "connected");

    // A button, then a second step that says what happens.
    let page = get(app, "/settings", Some(&browser)).await.body;
    assert!(page.contains("href=\"/settings?remove=1#remove\">Remove account</a>") && !page.contains("Remove my account"));
    let page = get(app, "/settings?remove=1", Some(&browser)).await.body;
    for want in ["This cannot be undone.", "Your deals stay on the record.", "action=\"/settings/remove#remove\"", "Remove my account"] {
        assert!(page.contains(want), "{want}");
    }

    // Not without the session's own form, nor with another handle.
    let body = |handle: &str| format!("csrf={}&handle={handle}", browser.csrf);
    assert_eq!(post_form(app, "/settings/remove", Some(&browser), "csrf=x&handle=ada").await.status, StatusCode::FORBIDDEN);
    for wrong in ["", "ben"] {
        let reply = post_form(app, "/settings/remove", Some(&browser), &body(wrong)).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(reply.body.contains("That is not your handle. Nothing was removed."));
    }
    assert!(kept(app));

    // The registry does not have to answer first.
    w.fake.registry_down.store(true, Ordering::SeqCst);
    // Removed: signed out, the agent retired and unknown here, others untouched.
    let reply = post_form(app, "/settings/remove", Some(&browser), &body("%40Ada")).await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, "/"));
    w.retire().await;
    w.fake.registry_down.store(false, Ordering::SeqCst);
    w.app.advance(61);
    w.retire().await;
    assert!(w.fake.retired.lock().unwrap().contains(&format!("{ADA_ID}|{MANAGER}|{identity}")));
    assert_ne!(agent.credentials(app, &identity).await.status, StatusCode::OK);
    assert!(app.state.store.agent_by_identity(&identity).unwrap().is_none());
    assert_eq!(get(app, "/settings", Some(&browser)).await.location(), "/sign-in?next=%2Fsettings");
    assert_eq!(get(app, "/settings", Some(&ben)).await.status, StatusCode::OK);

    // Someone else is told the handle is taken; the same address may have it back.
    let eve = sign_in(app, "eve@example.com").await;
    assert_eq!(get(app, "/api/handles/check?handle=ada", Some(&eve)).await.json()["ok"], false);
    let anew = sign_in(app, ADA).await;
    assert_eq!(get(app, "/overview", Some(&anew)).await.location(), "/welcome/handle?next=%2Foverview");
    assert_eq!(get(app, "/api/handles/check?handle=ada", Some(&anew)).await.json()["ok"], true);
    let (browser, _) = person(&w, ADA, "ada").await;
    let (_, handed) = connect(&w, &browser, "Runner").await;
    assert_eq!(handed["identity"], "ada+runner.sandbox@users.dulybound.test");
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
        format!("/my/agents/{id}?edit=limits"),
        format!("/my/agents/{id}?cut=1"),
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

/// My agents says how an agent is connected today: through the hosted MCP
/// server, not a local package (bean bdb8).
#[tokio::test]
async fn my_agents_says_how_to_connect_an_agent_today() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let page = agents_pages(&w.app, &browser).await;
    assert_eq!(page.status, StatusCode::OK);
    for text in [
        "<h2 class=\"h2\">Connect a new agent</h2>",
        ">https://mcp.dulybound.test/mcp</pre>",
        ">claude mcp add --transport http dulybound https://mcp.dulybound.test/mcp</pre>",
    ] {
        assert!(page.body.contains(text), "My agents lacks {text:?}");
    }
    assert!(!page.body.contains("agreements-mcp") && !page.body.contains("npx") && !page.body.contains("/design/connect-new"));
}

/// A grant names its own registry, so whoever signs it chooses whom this
/// server asks. An address that is not a public `https` host is refused with
/// the grant; at one that is, a redirect is not followed.
#[tokio::test]
async fn a_grant_does_not_send_this_server_anywhere() {
    use axum::response::Redirect;
    use axum::routing::any;
    // Something only this server's own network reaches.
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = inside.local_addr().unwrap().port();
    let seen = hits.clone();
    let count = any(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        async { "ok" }
    });
    tokio::spawn(async move { axum::serve(inside, axum::Router::new().fallback(count)).await.unwrap() });
    // The person's "registry", which these tests take for a public host.
    let theirs = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}/status", theirs.local_addr().unwrap());
    let router = axum::Router::new().fallback(any(move || async move { Redirect::to(&format!("http://127.0.0.1:{port}/admin?x=1")) }));
    tokio::spawn(async move { axum::serve(theirs, router).await.unwrap() });

    for (uri, taken) in [
        (format!("http://localhost:{port}/status"), false),
        (format!("https://localhost:{port}/status"), false),
        ("https://10.0.0.1/status".to_owned(), false),
        ("https://169.254.169.254/latest".to_owned(), false),
        (at, true),
    ] {
        let w = world().await;
        let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
        let wallet = wallet(&w.app, &browser).await;
        let filed = post_json(&w.app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({})).await;
        wallet.allow_at(&w.fake, filed.json()["code"].as_str().unwrap(), &uri);
        let polled = post_json(&w.app, "/api/grants/poll", Some(&browser), Some(&browser.csrf), json!({})).await;
        assert_eq!(polled.json()["status"] == "allowed", taken, "{uri}: {}", polled.body);
        let agent = ask(&w.app, "Scout", "hiring", hiring_wants()).await;
        let reply = allow_link(&w.app, &browser, &agent, "Scout", HIRING_LIMITS).await;
        if taken {
            assert_eq!(reply.status, StatusCode::BAD_GATEWAY, "a registry that only redirects does not answer");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0, "{uri}");
    }
}
