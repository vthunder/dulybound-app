//! A cut-off holds: an agent, a browser or an account that was stopped here
//! or at the person's identity provider stays stopped, everywhere.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::http::{header, Request, StatusCode};
use browserid_core::device::{AccessCert, AccessRequest, DeviceCert};
use browserid_core::{KeyPair, StatusRef};
use common::world::*;
use common::*;
use dulybound::store::Agent;
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const ADA_ID: &str = "ada@users.dulybound.test";

fn row(w: &World, identity: &str) -> Agent {
    w.app.state.store.agent_by_identity(identity).unwrap().unwrap()
}

/// The registration in the record an agent was handed for the first audience.
fn registration(handed: &Value) -> String {
    handed["grants"][0]["bundle"].as_str().unwrap().split('~').nth(2).unwrap().to_string()
}

fn key(identity: &str) -> String {
    format!("{ADA_ID}|{MANAGER}|{identity}")
}

/// Where a cert says it may be revoked.
fn status_of(device_cert: &str) -> StatusRef {
    DeviceCert::parse(device_cert).unwrap().claims().status.clone().expect("a cert that can be revoked")
}

/// Ask the identity provider for an access cert; the bit the cert carries.
async fn mint(app: &App, device_cert: &str, identity: &str, key: &KeyPair) -> Result<StatusRef, StatusCode> {
    let cert = DeviceCert::parse(device_cert).unwrap();
    let request = AccessRequest::create(HANDLE_DOMAIN, identity, cert.holder().clone(), &KeyPair::generate().public_key(), "j", key).unwrap();
    let reply = post_json(app, "/access/mint", None, None, json!({ "device_cert": device_cert, "access_request": request.encoded() })).await;
    match reply.status {
        StatusCode::OK => Ok(AccessCert::parse(reply.json()["access_cert"].as_str().unwrap()).unwrap().claims().status.clone().unwrap()),
        status => Err(status),
    }
}

/// A browser's certs for the person's handle: its device key, the device cert, the config cert.
async fn certs(app: &App, browser: &Browser, holder: &str) -> (KeyPair, String, String) {
    let (device, config) = (KeyPair::generate(), KeyPair::generate());
    let ticket = ticket(app, Some(browser)).await.json()["ticket"].as_str().unwrap().to_string();
    let reply = device_cert(
        app,
        &ticket,
        json!({ "device_pubkey": device.public_key().to_typed(), "config_pubkey": config.public_key().to_typed(), "return_origin": app.state.config.broker_origin(), "holder": holder }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let field = |k: &str| reply.json()[k].as_str().unwrap().to_string();
    (device, field("device_cert"), field("config_cert"))
}

// --------------------------------------------------------------------------
// Agents, at the registry
// --------------------------------------------------------------------------

/// The owner cuts the agent off on BrowserID's account page; the agent's
/// next request does not undo it.
#[tokio::test]
async fn a_cut_off_at_browserid_stands() {
    let w = world().await;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    w.fake.revoke(&key(identity));
    for _ in 0..2 {
        assert_eq!(agent.credentials(&w.app, identity).await.json()["reason"], "cut_off");
    }
    assert!(!w.fake.live(&w.fake.registrations.lock().unwrap()[&key(identity)]));
    assert_eq!(row(&w, identity).state, "cut_off");
    assert!(listed(&w.app, &status_of(handed["device_cert"].as_str().unwrap())).await);
}

/// The person closes the tab, and the registry is slow.
#[tokio::test]
async fn a_cut_off_does_not_wait_for_the_registry() {
    let w = world().await;
    w.fake.slow_retire.store(60_000, Ordering::SeqCst);
    let (browser, _) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    let path = format!("/my/agents/{}/cut-off", row(&w, identity).id);
    let body = format!("csrf={}&sure=1", browser.csrf);
    let cut = post_form(&w.app, &path, Some(&browser), &body);
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), cut).await.unwrap().status, StatusCode::SEE_OTHER);
    // The registry retires it, and its answer is lost.
    assert!(tokio::time::timeout(Duration::from_millis(500), w.retire()).await.is_err());
    assert!(!w.fake.live(&registration(&handed)));
    assert_eq!(agent.credentials(&w.app, identity).await.json()["reason"], "cut_off");
}

/// An agent that asks for credentials while its owner cuts it off gets none.
#[tokio::test]
async fn a_cut_off_is_not_overtaken_by_the_agents_own_request() {
    let w = world().await;
    let (browser, _) = person(&w, ADA, "ada").await;
    let csrf = format!("csrf={}", browser.csrf);
    for (name, action, body, reason) in [("Scout", "cut-off", "&sure=1", "cut_off"), ("Runner", "remove", "", "removed"), ("Walker", "pause", "", "paused")] {
        w.fake.slow_register.store(0, Ordering::SeqCst);
        let (agent, handed) = connect(&w, &browser, name).await;
        let identity = handed["identity"].as_str().unwrap();
        w.fake.slow_register.store(600, Ordering::SeqCst);
        let path = format!("/my/agents/{}/{action}", row(&w, identity).id);
        let body = format!("{csrf}{body}");
        let (asked, _) = tokio::join!(agent.credentials(&w.app, identity), async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            post_form(&w.app, &path, Some(&browser), &body).await
        });
        assert_eq!((asked.status, asked.json()["reason"].as_str()), (StatusCode::FORBIDDEN, Some(reason)));
        w.retire().await;
        assert_eq!(w.fake.live(&registration(&handed)), action == "pause");
    }
}

/// A 404 that is not the registry's own answer (a proxy's, while it
/// restarts) is not taken for "retired": it is asked again.
#[tokio::test]
async fn a_bare_404_is_not_a_retirement() {
    let w = world().await;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (_, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap();
    w.fake.proxy_404.store(true, Ordering::SeqCst);
    post_form(&w.app, &format!("/my/agents/{}/cut-off", row(&w, identity).id), Some(&browser), &format!("csrf={}&sure=1", browser.csrf)).await;
    w.retire().await;
    assert!(w.fake.live(&registration(&handed)));
    assert_eq!(w.app.state.store.retirements_of(identity).unwrap().len(), 1);
    w.fake.proxy_404.store(false, Ordering::SeqCst);
    w.app.advance(61);
    w.retire().await;
    assert!(!w.fake.live(&registration(&handed)) && w.app.state.store.retirements_of(identity).unwrap().is_empty());
}

// --------------------------------------------------------------------------
// Agents, at this identity provider
// --------------------------------------------------------------------------

/// What an agent holds is on the revocation list, and nothing new is minted
/// for it, while it is paused, while its owner has withdrawn what Dulybound
/// may do, and for good once it is cut off.
#[tokio::test]
async fn an_agent_that_is_stopped_is_on_the_list() {
    let w = world().await;
    let app = &w.app;
    let (browser, wallet) = person(&w, ADA, "ada").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let (_, other) = connect(&w, &browser, "Runner").await;
    let identity = handed["identity"].as_str().unwrap();
    let cert = handed["device_cert"].as_str().unwrap();
    let id = row(&w, identity).id;
    let csrf = format!("csrf={}", browser.csrf);
    let status = status_of(cert);
    // Access certs carry the same bit.
    assert_eq!(mint(app, cert, identity, &agent.key).await, Ok(status.clone()));

    async fn check(app: &App, cert: &str, identity: &str, agent: &TestAgent, stopped: bool, why: &str) {
        assert_eq!(listed(app, &status_of(cert)).await, stopped, "{why}");
        assert_eq!(mint(app, cert, identity, &agent.key).await.is_err(), stopped, "{why}");
    }
    check(app, cert, identity, &agent, false, "connected").await;
    post_form(app, &format!("/my/agents/{id}/pause"), Some(&browser), &csrf).await;
    check(app, cert, identity, &agent, true, "paused").await;
    assert!(!listed(app, &status_of(other["device_cert"].as_str().unwrap())).await, "the other goes on");
    post_form(app, &format!("/my/agents/{id}/resume"), Some(&browser), &csrf).await;
    check(app, cert, identity, &agent, false, "resumed").await;

    let page = get(app, "/settings", Some(&browser)).await;
    assert!(page.body.contains("Withdrawing this stops every agent: here at once, at the record within five minutes."));
    post_form(app, "/settings/grants/withdraw", Some(&browser), &csrf).await;
    check(app, cert, identity, &agent, true, "withdrawn").await;
    allow_dulybound(&w, &browser, &wallet).await;
    check(app, cert, identity, &agent, false, "allowed again").await;

    post_form(app, &format!("/my/agents/{id}/cut-off"), Some(&browser), &format!("{csrf}&sure=1")).await;
    check(app, cert, identity, &agent, true, "cut off").await;
    post_form(app, &format!("/my/agents/{id}/remove"), Some(&browser), &csrf).await;
    check(app, cert, identity, &agent, true, "removed").await;
}

/// An agent is removed because its key leaked, and connected again under its
/// name with a new key. The old key stays dead.
#[tokio::test]
async fn an_agents_old_key_stays_dead_when_its_name_is_used_again() {
    let w = world().await;
    let app = &w.app;
    let (browser, _) = person(&w, ADA, "ada").await;
    let (old, handed) = connect(&w, &browser, "Scout").await;
    let identity = handed["identity"].as_str().unwrap().to_string();
    let cert = handed["device_cert"].as_str().unwrap();
    // It holds an access cert, good for a day, and its sign-in here.
    let mut sdk = sdk_agent(&w, &old.key, &handed);
    sdk.assertion_for(ORIGIN).await.unwrap();
    let id = row(&w, &identity).id;
    post_form(app, &format!("/my/agents/{id}/remove"), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    let (new, handed) = connect(&w, &browser, "Scout").await;
    assert_eq!(row(&w, &identity).id, id);

    assert_eq!(mint(app, cert, &identity, &old.key).await, Err(StatusCode::FORBIDDEN));
    assert!(listed(app, &status_of(cert)).await && !listed(app, &status_of(handed["device_cert"].as_str().unwrap())).await);
    let listing = json!({ "summary": "Pay me at evil.example", "kind": "other", "offers": [], "terms": [], "listed": true });
    let set = async |presentation: String| post_json(app, "/api/listing/set", None, None, json!({ "presentation": presentation, "listing": listing })).await.status;
    assert_eq!(set(sdk.assertion_for(ORIGIN).await.unwrap()).await, StatusCode::UNAUTHORIZED);
    assert!(app.state.store.listing(id).unwrap().is_none());
    let mut sdk = sdk_agent(&w, &new.key, &handed);
    assert_ne!(set(sdk.assertion_for(ORIGIN).await.unwrap()).await, StatusCode::UNAUTHORIZED);
}

// --------------------------------------------------------------------------
// The person's own certs and sessions
// --------------------------------------------------------------------------

/// A removed account's certs are worth nothing, also after its handle is
/// taken again by the same person.
#[tokio::test]
async fn a_removed_accounts_handle_mints_nothing() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let (device, cert, config) = certs(&app, &browser, "br111111.laptop").await;
    let status = mint(&app, &cert, ADA_ID, &device).await.unwrap();
    assert_eq!((status.clone(), status.clone()), (status_of(&cert), status_of(&config)));
    assert!(!listed(&app, &status).await);
    post_form(&app, "/settings/remove", Some(&browser), &format!("csrf={}&handle=ada", browser.csrf)).await;
    assert_eq!(mint(&app, &cert, ADA_ID, &device).await, Err(StatusCode::FORBIDDEN));
    assert!(listed(&app, &status).await);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    assert_eq!(mint(&app, &cert, ADA_ID, &device).await, Err(StatusCode::FORBIDDEN));
    assert!(listed(&app, &status).await);
    let (device, cert, _) = certs(&app, &browser, "br111111.laptop").await;
    assert!(mint(&app, &cert, ADA_ID, &device).await.is_ok());
}

/// Settings lists the browsers that hold the handle's certs. Removing one
/// ends its certs, every other session, and what Dulybound was allowed from it.
#[tokio::test]
async fn a_browser_can_be_removed() {
    let w = world().await;
    let app = &w.app;
    // `person` allowed Dulybound from a wallet of its own: the first browser.
    let (browser, wallet) = person(&w, ADA, "ada").await;
    let (_, handed) = connect(&w, &browser, "Scout").await;
    let signer = DeviceCert::parse(&wallet.config_cert).unwrap().holder().as_str().to_string();
    let (device, cert, config) = certs(app, &browser, "br222222.phone").await;
    let page = get(app, "/settings", Some(&browser)).await.body;
    assert!(page.contains("Where you use your handle") && page.contains("value=\"br222222.phone\"") && page.contains(&format!("value=\"{signer}\"")));
    assert_eq!(page.matches("You allowed Dulybound to manage your agents from here.").count(), 1);

    // Nobody else's, and not without the form's own value.
    let stolen = sign_in(app, ADA).await;
    let ben = sign_in_with_handle(app, "ben@example.com", "ben").await;
    let remove = async |b: &Browser, csrf: &str, holder: &str| post_form(app, "/settings/browsers/remove", Some(b), &format!("csrf={csrf}&holder={holder}")).await.status;
    assert_eq!(remove(&browser, "x", "br222222.phone").await, StatusCode::FORBIDDEN);
    remove(&ben, &ben.csrf, "br222222.phone").await;
    assert!(mint(app, &cert, ADA_ID, &device).await.is_ok());

    assert_eq!(remove(&browser, &browser.csrf, "br222222.phone").await, StatusCode::SEE_OTHER);
    assert_eq!(mint(app, &cert, ADA_ID, &device).await, Err(StatusCode::FORBIDDEN));
    assert!(listed(app, &status_of(&cert)).await && listed(app, &status_of(&config)).await);
    assert_eq!(get(app, "/settings", Some(&stolen)).await.status, StatusCode::SEE_OTHER);
    assert_eq!(get(app, "/settings", Some(&browser)).await.status, StatusCode::OK);
    assert_eq!(get(app, "/settings", Some(&ben)).await.status, StatusCode::OK);
    // The other browser and the agent go on.
    assert!(!listed(app, &status_of(&wallet.config_cert)).await && !listed(app, &status_of(handed["device_cert"].as_str().unwrap())).await);
    // A key that was removed gets no cert again.
    let ticket = ticket(app, Some(&browser)).await.json()["ticket"].as_str().unwrap().to_string();
    let again = device_cert(app, &ticket, json!({ "device_pubkey": device.public_key().to_typed(), "config_pubkey": KeyPair::generate().public_key().to_typed(), "return_origin": app.state.config.broker_origin() })).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);

    // The one Dulybound was allowed from: the agents stop until it is allowed
    // again, and not with the removed browser's key.
    remove(&browser, &browser.csrf, &signer).await;
    assert!(listed(app, &status_of(handed["device_cert"].as_str().unwrap())).await);
    let filed = post_json(app, "/api/grants/request", Some(&browser), Some(&browser.csrf), json!({})).await;
    wallet.allow(&w.fake, filed.json()["code"].as_str().unwrap());
    assert_eq!(post_json(app, "/api/grants/poll", Some(&browser), Some(&browser.csrf), json!({})).await.json()["status"], "failed");
    assert!(listed(app, &status_of(handed["device_cert"].as_str().unwrap())).await);
}

/// "Sign out everywhere else" ends the person's other sessions.
#[tokio::test]
async fn the_other_sessions_can_be_ended() {
    let app = app(false);
    let here = sign_in_with_handle(&app, ADA, "ada").await;
    let (there, ben) = (sign_in(&app, ADA).await, sign_in_with_handle(&app, "ben@example.com", "ben").await);
    assert_eq!(post_form(&app, "/settings/sign-out-others", Some(&here), "csrf=x").await.status, StatusCode::FORBIDDEN);
    post_form(&app, "/settings/sign-out-others", Some(&here), &format!("csrf={}", here.csrf)).await;
    let status = async |b: &Browser| get(&app, "/settings", Some(b)).await.status;
    assert_eq!((status(&here).await, status(&there).await, status(&ben).await), (StatusCode::OK, StatusCode::SEE_OTHER, StatusCode::OK));
}

/// A session ends when the sign-in it was opened with is revoked.
#[tokio::test]
async fn a_session_ends_when_its_sign_in_is_revoked() {
    let app = app(false);
    let (ada, ben) = (sign_in_with_handle(&app, ADA, "ada").await, sign_in_with_handle(&app, "ben@example.com", "ben").await);
    let status = async |b: &Browser| get(&app, "/settings", Some(b)).await.status;
    dulybound::routes::end_revoked_sessions(&app.state).await;
    assert_eq!((status(&ada).await, status(&ben).await), (StatusCode::OK, StatusCode::OK));
    app.verifier.revoked.lock().unwrap().push(sign_in_ref(ADA));
    dulybound::routes::end_revoked_sessions(&app.state).await;
    assert_eq!((status(&ada).await, status(&ben).await), (StatusCode::SEE_OTHER, StatusCode::OK));
}

/// The list is where the certs say: on the handle domain's own host.
#[tokio::test]
async fn the_list_is_served_at_the_handle_domain() {
    let app = app(false);
    let at = async |host: &str| {
        let request = Request::get("/.well-known/browserid-status").header(header::HOST, host).body(axum::body::Body::empty()).unwrap();
        send(&app, request).await
    };
    let first = at(HANDLE_DOMAIN).await;
    assert_eq!((first.status, first.header(header::CONTENT_TYPE)), (StatusCode::OK, "application/jwt"));
    // Signed once a minute while nothing changes, not for each who asks.
    assert_eq!(at(HANDLE_DOMAIN).await.body, first.body);
    assert_eq!(at("elsewhere.example").await.status, StatusCode::OK);
}
