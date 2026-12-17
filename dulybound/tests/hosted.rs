//! Hosted agents and OAuth (onboarding milestone 2): an MCP client registers,
//! the person allows it on the connect page, the client trades the code for
//! tokens, and dulybound-mcp turns a token into an agent whose key works.
//!
//! The world is agents.rs's: the broker and the registry are faked on a
//! loopback port, and what the agent presents is checked by the real verifier.

mod common;

use axum::http::{header, Request, StatusCode};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use browserid_core::device::DeviceCert;
use browserid_core::KeyPair;
use common::world::*;
use common::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const SAM_ID: &str = "sam@users.dulybound.test";
const CALLBACK: &str = "http://localhost:4567/callback";
const VERIFIER: &str = "a-verifier-of-at-least-forty-three-characters-0123456789";

fn challenge() -> String {
    B64.encode(Sha256::digest(VERIFIER.as_bytes()))
}

async fn register(app: &App) -> String {
    let reply = api(app, "/oauth/register", json!({ "client_name": "Claude Code", "redirect_uris": ["http://localhost/callback"] })).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let body = reply.json();
    assert_eq!(body["token_endpoint_auth_method"], "none");
    body["client_id"].as_str().unwrap().to_string()
}

fn query(client: &str) -> String {
    format!(
        "response_type=code&client_id={client}&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state=st8&resource={}",
        urlencode(CALLBACK),
        challenge(),
        urlencode(MCP_ORIGIN)
    )
}

fn urlencode(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Allow on the connect page, as the person; the code sent back.
async fn allow(app: &App, browser: &Browser, client: &str, agent: &str) -> String {
    let body = format!("csrf={}&{}&agent={agent}&answer=allow", browser.csrf, query(client));
    let reply = post_form(app, "/oauth/authorize", Some(browser), &body).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let to = reply.location();
    assert!(to.starts_with(&format!("{CALLBACK}?code=")), "{to}");
    assert!(to.ends_with("&state=st8"), "{to}");
    to.split("code=").nth(1).unwrap().split('&').next().unwrap().to_string()
}

async fn token(app: &App, form: &str) -> Reply {
    let req = Request::post("/oauth/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(form.to_string()))
        .unwrap();
    send(app, req).await
}

async fn trade(app: &App, client: &str, code: &str) -> Value {
    let reply = token(app, &format!("grant_type=authorization_code&code={code}&code_verifier={VERIFIER}&client_id={client}&redirect_uri={}", urlencode(CALLBACK))).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply.json()
}

async fn internal(app: &App, secret: &str, access: &str) -> Reply {
    let req = Request::post("/internal/mcp/agent")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {secret}"))
        .body(axum::body::Body::from(json!({ "token": access }).to_string()))
        .unwrap();
    send(app, req).await
}

#[tokio::test]
async fn an_mcp_client_connects_and_its_agent_presents() {
    let w = world().await;
    let app = &w.app;

    // Discovery names the endpoints.
    let meta = get(app, "/.well-known/oauth-authorization-server", None).await.json();
    assert_eq!(meta["issuer"], ORIGIN);
    assert_eq!(meta["authorization_endpoint"], format!("{ORIGIN}/oauth/authorize"));
    assert_eq!(meta["code_challenge_methods_supported"], json!(["S256"]));

    let client = register(app).await;

    // Signed out, the connect page sends the person to sign in, and back.
    let away = get(app, &format!("/oauth/authorize?{}", query(&client)), None).await;
    assert_eq!(away.status, StatusCode::SEE_OTHER);
    assert!(away.location().starts_with("/sign-in?next=%2Foauth%2Fauthorize%3F"), "{}", away.location());

    // Signed in with a handle but Dulybound not allowed: the lead-in first.
    let fresh = sign_in_with_handle(app, "sam@example.com", "sam").await;
    let lead = get(app, &format!("/oauth/authorize?{}", query(&client)), Some(&fresh)).await;
    assert!(lead.location().starts_with("/settings/allow?next=%2Foauth%2Fauthorize"), "{}", lead.location());
    let wallet = wallet(app, &fresh).await;
    allow_dulybound(&w, &fresh, &wallet, "$100.00").await;
    let browser = fresh;

    // The page names the client and the agent it would make.
    let page = get(app, &format!("/oauth/authorize?{}", query(&client)), Some(&browser)).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("Connect Claude Code to Dulybound"));
    let named = page.body.replace("&#x27;", "'");
    assert!(named.contains("Sam's Claude Code") && named.contains("sam+claude-code@users.dulybound.test"), "{}", page.body);

    // Allow: a code, traded once for tokens.
    let code = allow(app, &browser, &client, "new").await;
    let tokens = trade(app, &client, &code).await;
    assert_eq!(tokens["token_type"], "Bearer");
    let access = tokens["access_token"].as_str().unwrap().to_string();
    let refresh = tokens["refresh_token"].as_str().unwrap().to_string();
    let again = token(app, &format!("grant_type=authorization_code&code={code}&code_verifier={VERIFIER}&client_id={client}")).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(again.json()["error"], "invalid_grant");

    // dulybound-mcp turns the token into the agent; only with its secret.
    assert_eq!(internal(app, "wrong-secret-wrong-secret-wrong-sec", &access).await.status, StatusCode::UNAUTHORIZED);
    let reply = internal(app, MCP_SECRET, &access).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let found = reply.json();
    assert_eq!(found["identity"], "sam+claude-code@users.dulybound.test");
    assert_eq!(found["display"], "Sam's Claude Code");
    let handed = &found["credentials"];
    assert_eq!(handed["owner"], SAM_ID);
    assert_eq!(handed["kind"], "hiring");
    assert_eq!(handed["limits"]["single_deal"], "0.00", "a new hosted agent asks before every deal");

    // Its key is the one its device cert names, and what it presents verifies.
    let seed = B64.decode(found["device_key"].as_str().unwrap().strip_prefix("mldsa44:").unwrap()).unwrap();
    let key = KeyPair::from_seed(&seed).unwrap();
    let cert = DeviceCert::parse(handed["device_cert"].as_str().unwrap()).unwrap();
    assert_eq!(cert.public_key(), &key.public_key());
    let agent = TestAgent { key, code: String::new(), link: String::new() };
    presents(&w, &agent, handed, SAM_ID, RECORD_AUDIENCE).await;
    // The key is sealed at rest.
    let row = app.state.store.agent_by_identity("sam+claude-code@users.dulybound.test").unwrap().unwrap();
    assert!(row.sealed_key.as_deref().unwrap().starts_with("xc1:"));
    assert!(!row.sealed_key.as_deref().unwrap().contains(&B64.encode(&seed)));

    // A refresh token is used once.
    let renewed = token(app, &format!("grant_type=refresh_token&refresh_token={refresh}&client_id={client}")).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.body);
    let reused = token(app, &format!("grant_type=refresh_token&refresh_token={refresh}&client_id={client}")).await;
    assert_eq!(reused.json()["error"], "invalid_grant");
    let access2 = renewed.json()["access_token"].as_str().unwrap().to_string();

    // Connecting again offers the same agent, and picking it keeps it.
    let page = get(app, &format!("/oauth/authorize?{}", query(&client)), Some(&browser)).await;
    assert!(page.body.contains(&format!("value=\"{}\"", row.id)), "{}", page.body);
    assert!(page.body.contains(&format!("value=\"{}\" checked", row.id)) && page.body.contains("already used from Claude Code"), "{}", page.body);
    // Another app: a new agent is picked, named after that app, and the
    // one of a like name gets the next number.
    for (app_name, display, identity) in [
        ("Claude", "Sam's Claude<", "sam+claude@users.dulybound.test"),
        ("Claude Code (other)", "Sam's Claude Code 2<", "sam+claude-code-2@users.dulybound.test"),
    ] {
        let reply = api(app, "/oauth/register", json!({ "client_name": app_name, "redirect_uris": ["http://localhost/callback"] })).await;
        let other = reply.json()["client_id"].as_str().unwrap().to_string();
        let page = get(app, &format!("/oauth/authorize?{}", query(&other)), Some(&browser)).await;
        let named = page.body.replace("&#x27;", "'");
        assert!(named.contains("value=\"new\" checked") && named.contains(display) && named.contains(identity), "{}", page.body);
    }
    let code = allow(app, &browser, &client, &row.id.to_string()).await;
    let access3 = trade(app, &client, &code).await["access_token"].as_str().unwrap().to_string();
    assert_eq!(internal(app, MCP_SECRET, &access3).await.json()["agent_id"], row.id);

    // Disconnecting on My agents withdraws every token.
    let mine = get(app, "/my/agents", Some(&browser)).await.body;
    assert!(mine.contains("Runs in Claude Code, 1 app connected now. Dulybound keeps its key.") && mine.contains("Disconnect apps"), "{mine}");
    let off = post_form(app, &format!("/my/agents/{}/disconnect", row.id), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(off.status, StatusCode::SEE_OTHER);
    for t in [&access, &access2, &access3] {
        let gone = internal(app, MCP_SECRET, t).await;
        assert_eq!(gone.status, StatusCode::UNAUTHORIZED, "{}", gone.body);
        assert_eq!(gone.json()["error"], "invalid_token");
    }
    assert!(!get(app, "/my/agents", Some(&browser)).await.body.contains("Disconnect apps"));
}

#[tokio::test]
async fn not_now_and_bad_requests_send_nothing() {
    let w = world().await;
    let app = &w.app;
    let client = register(app).await;
    let (browser, _wallet) = person(&w, "sam@example.com", "sam").await;

    // Not now: the client hears access_denied, and no agent is made.
    let body = format!("csrf={}&{}&agent=new&answer=deny", browser.csrf, query(&client));
    let reply = post_form(app, "/oauth/authorize", Some(&browser), &body).await;
    assert!(reply.location().starts_with(&format!("{CALLBACK}?error=access_denied")), "{}", reply.location());
    assert!(app.state.store.agent_by_identity("sam+claude-code@users.dulybound.test").unwrap().is_none());

    // A redirect the client did not register is never followed.
    let q = query(&client).replace(&urlencode(CALLBACK), &urlencode("https://evil.example/cb"));
    let page = get(app, &format!("/oauth/authorize?{q}"), Some(&browser)).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(page.location().is_empty());

    // No PKCE: answered at the redirect, with an error.
    let q = query(&client).replace("code_challenge_method=S256", "code_challenge_method=plain");
    let reply = get(app, &format!("/oauth/authorize?{q}"), Some(&browser)).await;
    assert!(reply.location().starts_with(&format!("{CALLBACK}?error=invalid_request")), "{}", reply.location());

    // A plain http redirect to another machine is not registered.
    let reply = api(app, "/oauth/register", json!({ "client_name": "X", "redirect_uris": ["http://example.com/cb"] })).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    // A wrong verifier gets nothing.
    let code = allow(app, &browser, &client, "new").await;
    let reply = token(app, &format!("grant_type=authorization_code&code={code}&code_verifier={}x&client_id={client}", &VERIFIER[1..])).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn a_new_person_gets_a_handle_from_their_address_and_starter_credit() {
    let w = world().await;
    let app = &w.app;
    let client = register(app).await;
    // Someone already has @sam.
    let _other = sign_in_with_handle(app, "other@example.com", "sam").await;

    // Signed in, no handle yet: the connect page picks one, with no screen.
    let browser = sign_in(app, "sam+news@example.com").await;
    let reply = get(app, &format!("/oauth/authorize?{}", query(&client)), Some(&browser)).await;
    assert!(reply.location().starts_with("/settings/allow?next="), "{} {}", reply.status, reply.location());
    let account = app.state.store.find_or_create_account("sam+news@example.com").unwrap();
    assert_eq!(account.handle.as_deref(), Some("sam2"));
    assert!(!account.show_domain, "the address stays private");

    let wallet = wallet(app, &browser).await;
    allow_dulybound(&w, &browser, &wallet, "$100.00").await;
    let before = app.paymaster.balance("sam2@users.dulybound.test");
    let code = allow(app, &browser, &client, "new").await;
    assert!(!code.is_empty());
    assert!(app.state.store.agent_by_identity("sam2+claude-code@users.dulybound.test").unwrap().unwrap().hosted());
    assert_eq!(app.paymaster.balance("sam2@users.dulybound.test"), before + 1000, "$10 of test credit");

    // A second agent gets none.
    allow(app, &browser, &client, "new").await;
    assert!(app.state.store.agent_by_identity("sam2+claude-code-2@users.dulybound.test").unwrap().is_some());
    assert_eq!(app.paymaster.balance("sam2@users.dulybound.test"), before + 1000);
}

/// A hosted agent, connected: its SDK, signed in as itself here.
async fn hosted_agent(w: &World, browser: &Browser) -> (browserid_agent::DeviceAgent, i64) {
    let client = register(&w.app).await;
    let code = allow(&w.app, browser, &client, "new").await;
    let access = trade(&w.app, &client, &code).await["access_token"].as_str().unwrap().to_string();
    let found = internal(&w.app, MCP_SECRET, &access).await.json();
    let seed = B64.decode(found["device_key"].as_str().unwrap().strip_prefix("mldsa44:").unwrap()).unwrap();
    let key = KeyPair::from_seed(&seed).unwrap();
    (sdk_agent(w, &key, &found["credentials"]), found["agent_id"].as_i64().unwrap())
}

async fn check(w: &World, sdk: &mut browserid_agent::DeviceAgent, price: &str) -> Value {
    let presentation = sdk.assertion_for(ORIGIN).await.unwrap();
    let deal = json!({
        "counterparty": "glossa+writer@users.example.com", "paymaster": PAYMASTER_IDENTITY, "title": "Summarize an article in 200 words",
        "price": { "amount": price, "currency": "USD" }, "fees": { "paymaster": "1.00", "adjudicator": "0.00" },
        "payment": "on_completion", "schedule": { "deliver_secs": 3600, "review_secs": 600, "max_revisions": 0 },
    });
    let reply = post_json(&w.app, "/api/agents/check", None, None, json!({ "presentation": presentation, "deal": deal })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply.json()
}

#[tokio::test]
async fn a_hosted_agent_asks_first_and_the_approve_card_answers() {
    let w = world().await;
    let app = &w.app;
    let (browser, _wallet) = person(&w, "sam@example.com", "sam").await;
    let (mut sdk, agent_id) = hosted_agent(&w, &browser).await;

    // A new hosted agent asks before every deal: a link to show the person.
    let asked = check(&w, &mut sdk, "3.00").await;
    assert_eq!(asked["ok"], false, "{asked}");
    let id = asked["asked"].as_i64().unwrap_or_else(|| panic!("{asked}"));
    assert_eq!(asked["link"], format!("{ORIGIN}/r/{id}"));
    // The mail waits ten minutes: the agent shows the link first.
    let now = app.state.now();
    assert!(app.state.store.due_mail(now, 10).unwrap().is_empty());
    assert_eq!(app.state.store.due_mail(now + 601, 10).unwrap().len(), 1);

    // The short link, and the card.
    assert_eq!(get(app, &format!("/r/{id}"), Some(&browser)).await.location(), format!("/requests/{id}"));
    let page = get(app, &format!("/requests/{id}"), Some(&browser)).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    for want in ["Approve hiring", "for $4.00", "You pay only when it&rsquo;s delivered.", "Approve $4.00", "name=\"under\" value=\"5.00\"", "name=\"monthly\" value=\"20.00\""] {
        assert!(page.body.contains(want), "{want} in {}", page.body);
    }
    // Seen: the mail will not go.
    assert!(app.state.store.due_mail(now + 601, 10).unwrap().is_empty());

    // Approve, and don't ask under $5, at most $20 a month.
    let body = format!("csrf={}&dont_ask=1&under=5.00&monthly=20.00", browser.csrf);
    let reply = post_form(app, &format!("/requests/{id}/approve"), Some(&browser), &body).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let agent = app.state.store.agent(agent_id).unwrap().unwrap();
    assert_eq!((agent.limits["single_deal"].clone(), agent.limits["budget"].clone()), (json!(500), json!(2000)));
    let page = get(app, &format!("/requests/{id}"), Some(&browser)).await;
    assert!(page.body.contains("id=\"timeline\""), "{}", page.body);
    let timeline = get(app, &format!("/requests/{id}/timeline"), Some(&browser)).await;
    assert_eq!(timeline.json()["found"], false);

    // The next small deal needs no answer.
    let next = check(&w, &mut sdk, "4.00").await;
    assert_eq!(next["ok"], true, "{next}");
}
