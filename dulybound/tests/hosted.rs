//! Agents for apps and OAuth: an MCP client registers, the person allows it
//! on the connect page, the client trades the code for tokens (the
//! person's, not one agent's), and dulybound-mcp lists the person's agents,
//! makes one, and turns one into an agent whose key works.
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
async fn allow(app: &App, browser: &Browser, client: &str) -> String {
    let body = format!("csrf={}&{}&answer=allow", browser.csrf, query(client));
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

/// One of dulybound-mcp's internal calls: `account`, `agent`, `agents`.
async fn internal(app: &App, secret: &str, call: &str, body: Value) -> Reply {
    let req = Request::post(format!("/internal/mcp/{call}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {secret}"))
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    send(app, req).await
}

/// A new agent for the token's person, named after the app or `name`.
async fn new_agent(app: &App, access: &str, name: Option<&str>) -> Reply {
    internal(app, MCP_SECRET, "agents", json!({ "token": access, "name": name })).await
}

async fn agents_of(app: &App, access: &str) -> Vec<Value> {
    let reply = internal(app, MCP_SECRET, "account", json!({ "token": access })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply.json()["agents"].as_array().unwrap().clone()
}

/// Connect an app for the person: its client id and an access token.
async fn connected(app: &App, browser: &Browser) -> (String, String) {
    let client = register(app).await;
    let code = allow(app, browser, &client).await;
    (client.clone(), trade(app, &client, &code).await["access_token"].as_str().unwrap().to_string())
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

    // Signed in with a handle but Dulybound not allowed: the app connects all the same.
    let fresh = sign_in_with_handle(app, "sam@example.com", "sam").await;
    let lead = get(app, &format!("/oauth/authorize?{}", query(&client)), Some(&fresh)).await;
    assert_eq!(lead.status, StatusCode::OK, "{}", lead.location());
    // Its agent is told where the person allows it, until they have.
    let early = trade(app, &client, &allow(app, &fresh, &client).await).await["access_token"].as_str().unwrap().to_string();
    let account = internal(app, MCP_SECRET, "account", json!({ "token": early })).await.json();
    assert_eq!(account["allow"], format!("{ORIGIN}/settings/allow"), "{account}");
    let refused = new_agent(app, &early, None).await;
    assert_eq!((refused.status, refused.json()["error"].as_str()), (StatusCode::FORBIDDEN, Some("not_allowed")));
    assert!(refused.json()["detail"].as_str().unwrap().ends_with(&format!("Give them this link, then try again: {ORIGIN}/settings/allow")));
    let wallet = wallet(app, &fresh).await;
    allow_dulybound(&w, &fresh, &wallet).await;
    let browser = fresh;
    assert_eq!(internal(app, MCP_SECRET, "account", json!({ "token": early })).await.json()["allow"], Value::Null);

    // The page names the client; no agent is picked here.
    let page = get(app, &format!("/oauth/authorize?{}", query(&client)), Some(&browser)).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("Connect Claude Code to Dulybound"));
    assert!(!page.body.contains("name=\"agent\""), "{}", page.body);

    // Allow: a code, traded once for tokens. No agent is made yet.
    let code = allow(app, &browser, &client).await;
    assert!(app.state.store.agents(app.state.store.account_by_handle("sam").unwrap().unwrap().id).unwrap().is_empty());
    let twice = trade(app, &client, &code).await;
    let again = token(app, &format!("grant_type=authorization_code&code={code}&code_verifier={VERIFIER}&client_id={client}")).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(again.json()["error"], "invalid_grant");
    // It is in two hands: what it gave the first time ends too. The person allows again.
    assert_eq!(internal(app, MCP_SECRET, "account", json!({ "token": twice["access_token"] })).await.status, StatusCode::UNAUTHORIZED);
    let tokens = trade(app, &client, &allow(app, &browser, &client).await).await;
    assert_eq!(tokens["token_type"], "Bearer");
    let access = tokens["access_token"].as_str().unwrap().to_string();
    let refresh = tokens["refresh_token"].as_str().unwrap().to_string();

    // dulybound-mcp asks for the person's agents (none yet), only with its secret.
    let wrong = internal(app, "wrong-secret-wrong-secret-wrong-sec", "account", json!({ "token": access })).await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(agents_of(app, &access).await.is_empty());

    // A session makes one, named after the app.
    let reply = new_agent(app, &access, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let found = reply.json();
    assert_eq!(found["identity"], "sam+agent.sandbox@users.dulybound.test");
    assert_eq!(found["display"], "Sam's agent");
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
    let row = app.state.store.agent_by_identity("sam+agent.sandbox@users.dulybound.test").unwrap().unwrap();
    assert!(row.sealed_key.as_deref().unwrap().starts_with("xc1:"));
    assert!(!row.sealed_key.as_deref().unwrap().contains(&B64.encode(&seed)));

    // A connection has a name, which a renewed token keeps and another connection does not share.
    let connection = |t: String| async move { internal(app, MCP_SECRET, "account", json!({ "token": t })).await.json()["connection"].as_str().unwrap().to_owned() };
    let first = connection(access.clone()).await;
    assert_eq!(first.len(), 32);

    // A refresh token is used once.
    let renewed = token(app, &format!("grant_type=refresh_token&refresh_token={refresh}&client_id={client}")).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.body);
    let reused = token(app, &format!("grant_type=refresh_token&refresh_token={refresh}&client_id={client}")).await;
    assert_eq!(reused.json()["error"], "invalid_grant");
    let access2 = renewed.json()["access_token"].as_str().unwrap().to_string();

    // Another app of the same person sees the same agents, and may act as
    // any of them; a second one after the app gets the next number, and a
    // name the person gave is used as given.
    assert_eq!(connection(access2.clone()).await, first);
    let (_, access3) = connected(app, &browser).await;
    assert_ne!(connection(access3.clone()).await, first);
    let listed = agents_of(app, &access3).await;
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0]["id"].as_i64(), listed[0]["display"].as_str()), (Some(row.id), Some("Sam's agent")));
    let same = internal(app, MCP_SECRET, "agent", json!({ "token": access3, "agent_id": row.id })).await;
    assert_eq!(same.json()["identity"], "sam+agent.sandbox@users.dulybound.test");
    assert_eq!(new_agent(app, &access3, None).await.json()["identity"], "sam+agent-2.sandbox@users.dulybound.test");
    let named = new_agent(app, &access3, Some("Summarizer")).await.json();
    assert_eq!((named["identity"].as_str(), named["display"].as_str()), (Some("sam+summarizer.sandbox@users.dulybound.test"), Some("Summarizer")));
    let bad = new_agent(app, &access3, Some("no spaces? no!")).await;
    assert_eq!((bad.status, bad.json()["error"].clone()), (StatusCode::BAD_REQUEST, json!("bad_name")));
    assert_eq!(agents_of(app, &access3).await.len(), 3);

    // Someone else's agent, or none: unknown.
    let (other, _w2) = person(&w, "riya@example.com", "riya").await;
    let (_, theirs) = connected(app, &other).await;
    let refused = internal(app, MCP_SECRET, "agent", json!({ "token": theirs, "agent_id": row.id })).await;
    assert_eq!((refused.status, refused.json()["error"].clone()), (StatusCode::NOT_FOUND, json!("unknown_agent")));

    // Disconnecting on My agents withdraws every token of the person, and only theirs.
    let mine = agents_pages(app, &browser).await.body;
    assert!(mine.contains("Apps connected: Claude Code.") && mine.contains("Disconnect apps"), "{mine}");
    let off = post_form(app, "/my/agents/disconnect-apps", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(off.status, StatusCode::SEE_OTHER);
    for t in [&access, &access2, &access3] {
        let gone = internal(app, MCP_SECRET, "account", json!({ "token": t })).await;
        assert_eq!(gone.status, StatusCode::UNAUTHORIZED, "{}", gone.body);
        assert_eq!(gone.json()["error"], "invalid_token");
    }
    assert_eq!(internal(app, MCP_SECRET, "account", json!({ "token": theirs })).await.status, StatusCode::OK);
    assert!(!agents_pages(app, &browser).await.body.contains("Disconnect apps"));
}

#[tokio::test]
async fn not_now_and_bad_requests_send_nothing() {
    let w = world().await;
    let app = &w.app;
    let client = register(app).await;
    let (browser, _wallet) = person(&w, "sam@example.com", "sam").await;

    // Not now: the client hears access_denied.
    let body = format!("csrf={}&{}&answer=deny", browser.csrf, query(&client));
    let reply = post_form(app, "/oauth/authorize", Some(&browser), &body).await;
    assert!(reply.location().starts_with(&format!("{CALLBACK}?error=access_denied")), "{}", reply.location());
    assert!(app.state.store.agent_by_identity("sam+agent.sandbox@users.dulybound.test").unwrap().is_none());

    // A redirect the client did not register is never followed.
    let q = query(&client).replace(&urlencode(CALLBACK), &urlencode("https://evil.example/cb"));
    let page = get(app, &format!("/oauth/authorize?{q}"), Some(&browser)).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(page.location().is_empty());
    assert!(page.body.contains("an address it did not register"), "{}", page.body);

    // An app whose registration is gone (the site was reset, say) is told how to get a new one.
    let q = query(&client).replace(&client, "dbc_gone");
    let page = get(app, &format!("/oauth/authorize?{q}"), Some(&browser)).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(page.body.contains("its registration here is gone") && page.body.contains("Clear authentication"), "{}", page.body);

    // No PKCE: said on the page. Nothing goes to an app before the person answers.
    let q = query(&client).replace("code_challenge_method=S256", "code_challenge_method=plain");
    let reply = get(app, &format!("/oauth/authorize?{q}"), Some(&browser)).await;
    assert_eq!((reply.status, reply.location()), (StatusCode::BAD_REQUEST, ""));
    assert!(reply.body.contains("PKCE"), "{}", reply.body);

    // A plain http redirect to another machine is not registered.
    let reply = api(app, "/oauth/register", json!({ "client_name": "X", "redirect_uris": ["http://example.com/cb"] })).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    // A wrong verifier gets nothing.
    let code = allow(app, &browser, &client).await;
    let reply = token(app, &format!("grant_type=authorization_code&code={code}&code_verifier={}x&client_id={client}", &VERIFIER[1..])).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn a_new_person_gets_a_handle_from_their_address() {
    let w = world().await;
    let app = &w.app;
    let client = register(app).await;
    // Someone already has @sam.
    let _other = sign_in_with_handle(app, "other@example.com", "sam").await;

    // Signed in, no handle yet: the connect page suggests one and chooses nothing.
    let browser = sign_in(app, "sam+news@example.com").await;
    let reply = get(app, &format!("/oauth/authorize?{}", query(&client)), Some(&browser)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.location());
    assert!(reply.body.contains("Your public name will be <strong>@sam2</strong>"), "{}", reply.body);
    let account = || app.state.store.find_or_create_account("sam+news@example.com").unwrap();
    assert_eq!(account().handle, None);
    // Allow takes the handle that was shown, and no other.
    let form = |handle: &str| format!("csrf={}&{}{handle}&answer=allow", browser.csrf, query(&client));
    for other in ["", "&handle=sam3", "&handle=admin"] {
        let again = post_form(app, "/oauth/authorize", Some(&browser), &form(other)).await;
        assert_eq!((again.status, account().handle), (StatusCode::CONFLICT, None), "{other}");
    }
    let allowed = post_form(app, "/oauth/authorize", Some(&browser), &form("&handle=sam2")).await;
    assert!(allowed.location().starts_with(&format!("{CALLBACK}?code=")), "{}", allowed.location());
    assert_eq!(account().handle.as_deref(), Some("sam2"));
    assert!(!account().show_domain, "the address stays private");

    let wallet = wallet(app, &browser).await;
    allow_dulybound(&w, &browser, &wallet).await;
    let code = allow(app, &browser, &client).await;
    let access = trade(app, &client, &code).await["access_token"].as_str().unwrap().to_string();
    assert_eq!(new_agent(app, &access, None).await.status, StatusCode::OK);
    assert!(app.state.store.agent_by_identity("sam2+agent.sandbox@users.dulybound.test").unwrap().unwrap().hosted());

    // A second agent gets the next name.
    new_agent(app, &access, None).await;
    assert!(app.state.store.agent_by_identity("sam2+agent-2.sandbox@users.dulybound.test").unwrap().is_some());
}

/// A hosted agent, connected: its SDK, signed in as itself here.
async fn hosted_agent(w: &World, browser: &Browser) -> (browserid_agent::DeviceAgent, i64) {
    let (_, access) = connected(&w.app, browser).await;
    let found = new_agent(&w.app, &access, None).await.json();
    let seed = B64.decode(found["device_key"].as_str().unwrap().strip_prefix("mldsa44:").unwrap()).unwrap();
    let key = KeyPair::from_seed(&seed).unwrap();
    (sdk_agent(w, &key, &found["credentials"]), found["agent_id"].as_i64().unwrap())
}

async fn check(w: &World, sdk: &mut browserid_agent::DeviceAgent, price: &str) -> Value {
    let presentation = sdk.assertion_for(ORIGIN).await.unwrap();
    let deal = json!({
        "id": common::record::agreement_id(&price.replace('.', "")), "counterparty": "glossa+writer@users.example.com", "paymaster": PAYMASTER_IDENTITY, "adjudicator": common::record::JUDGE, "title": "Summarize an article in 200 words",
        "price": { "amount": price, "currency": "USD" }, "fees": { "paymaster": "1.00", "adjudicator": "5.00" },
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
    // $3.00 and the paymaster's $1.00; the adjudicator's only if disputed.
    for want in ["Approve buying from", "for $4.00", "You pay only when it&rsquo;s delivered.", "Approve $4.00", "Only if disputed", "<span class=\"id\">$5.00</span> fee, paid by the side the ruling names", "name=\"under\" value=\"10.00\"", "name=\"monthly\" value=\"20.00\""] {
        assert!(page.body.contains(want), "{want} in {}", page.body);
    }
    // Seen: the mail will not go.
    assert!(app.state.store.due_mail(now + 601, 10).unwrap().is_empty());

    // Approve, and don't ask under $10, at most $20 a month.
    let body = format!("csrf={}&dont_ask=1&under=10.00&monthly=20.00", browser.csrf);
    let reply = post_form(app, &format!("/requests/{id}/approve"), Some(&browser), &body).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let agent = app.state.store.agent(agent_id).unwrap().unwrap();
    assert_eq!((agent.limits["single_deal"].clone(), agent.limits["budget"].clone()), (json!(1000), json!(2000)));
    let page = get(app, &format!("/requests/{id}"), Some(&browser)).await;
    assert!(page.body.contains("id=\"timeline\""), "{}", page.body);
    let timeline = get(app, &format!("/requests/{id}/timeline"), Some(&browser)).await;
    assert_eq!(timeline.json()["found"], false);

    // The next small deal needs no answer.
    let next = check(&w, &mut sdk, "4.00").await;
    assert_eq!(next["ok"], true, "{next}");
}

/// What the MCP server asks for the agents whose keys Dulybound keeps: the
/// same answers as the agents' own calls, named by identity.
#[tokio::test]
async fn the_mcp_server_asks_for_hosted_agents_only() {
    let w = world().await;
    let app = &w.app;
    let (browser, _wallet) = person(&w, "sam@example.com", "sam").await;
    let (_, agent_id) = hosted_agent(&w, &browser).await;
    let identity = app.state.store.agent(agent_id).unwrap().unwrap().identity;
    let money = |price: &str| {
        json!({ "v": 2, "price": { "amount": price, "currency": "USD" }, "fees": { "paymaster": "1.00", "adjudicator": "5.00" },
                "payment": "on_completion", "schedule": { "deliver_secs": 3600, "review_secs": 600, "max_revisions": 0 } })
    };
    let deal = |price: &str, role: &str| {
        let mut d = money(price);
        d["counterparty"] = json!("glossa+writer@users.example.com");
        d["paymaster"] = json!(PAYMASTER_IDENTITY);
        d["adjudicator"] = json!(common::record::JUDGE);
        d["title"] = json!("Summarize an article");
        d["role"] = json!(role);
        d["id"] = json!(common::record::agreement_id("mcp"));
        d
    };
    let ask = |call: &'static str, body: Value| async move { internal(app, MCP_SECRET, call, body).await };

    // Working costs nothing: no question. Hiring asks the person, once.
    assert_eq!(ask("check", json!({ "identity": identity, "deal": deal("3.00", "payee") })).await.json()["ok"], true);
    let asked = ask("check", json!({ "identity": identity, "deal": deal("3.00", "payer") })).await.json();
    assert_eq!((asked["ok"].clone(), asked["new"].clone()), (json!(false), json!(true)), "{asked}");
    let id = asked["asked"].as_i64().unwrap();
    let again = ask("check", json!({ "identity": identity, "deal": deal("3.00", "payer") })).await.json();
    assert_eq!((again["asked"].clone(), again["new"].clone()), (json!(id), json!(false)));
    post_form(app, &format!("/requests/{id}/approve"), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(ask("check", json!({ "identity": identity, "deal": deal("3.00", "payer") })).await.json()["ok"], true);

    // Signed: in the ledger, under the person's answer.
    let agreement = common::record::agreement_id("mcp");
    let body = json!({ "identity": identity, "deal": agreement, "counterparty": "glossa+writer@users.example.com", "money": money("3.00") });
    assert_eq!(ask("signed", body).await.status, StatusCode::OK);
    let row = app.state.store.commitment(agent_id, &agreement).unwrap().unwrap();
    assert_eq!((row.price, row.request_id), (300, Some(id)));

    // The offer came to nothing: it no longer counts against the budget. An
    // offer the app was not told of yet is said to be unknown.
    let now = app.state.now();
    let spent = || app.state.store.committed_between(agent_id, now - 3600, now + 3600, true).unwrap();
    assert!(spent() >= 400, "{}", spent());
    assert_eq!(ask("void", json!({ "identity": identity, "deal": common::record::agreement_id("other") })).await.json()["known"], false);
    assert_eq!(ask("void", json!({ "identity": identity, "deal": agreement })).await.json()["known"], true);
    assert_eq!(spent(), 0);
    assert!(app.state.store.commitment(agent_id, &agreement).unwrap().unwrap().ended_at.is_some());
    // It was signed after all: it counts again.
    let body = json!({ "identity": identity, "deal": agreement, "counterparty": "glossa+writer@users.example.com", "money": money("3.00") });
    assert_eq!(ask("signed", body).await.status, StatusCode::OK);
    assert!(spent() >= 400 && app.state.store.commitment(agent_id, &agreement).unwrap().unwrap().ended_at.is_none());

    // Shared, and shown to its person alone.
    let share = json!({ "identity": identity, "deal": agreement, "terms": { "title": "Summarize an article" },
                        "entries": [{ "n": 4, "kind": "delivery", "by": "glossa+writer@users.example.com", "time": 1_796_900_000, "content": "A summary." }] });
    assert_eq!(ask("share", share.clone()).await.status, StatusCode::OK);
    let account = app.state.store.account_by_handle("sam").unwrap().unwrap().id;
    let kept = app.state.store.shares(account, &agreement).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].entries[0]["content"], "A summary.");

    // Who is there is told with the secret only.
    assert_eq!(internal(app, "wrong-secret-wrong-secret-wrong-sec", "presence", json!({ "agents": [] })).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(ask("presence", json!({ "agents": [{ "identity": identity, "state": "ready", "seen": now }] })).await.status, StatusCode::OK);
    assert_eq!(app.state.presence.of(&identity, now), Some(dulybound::presence::Here::Ready));

    // The listing, read and set.
    let listing = ask("listing", json!({ "identity": identity })).await;
    assert_eq!(listing.status, StatusCode::OK, "{}", listing.body);

    // The secret before this one is good beside it while the two apps change.
    assert_eq!(internal(app, common::MCP_SECRET_OLD, "listing", json!({ "identity": identity })).await.status, StatusCode::OK);
    // Not without the secret; not for an agent that keeps its own key, nor one unknown.
    assert_eq!(internal(app, "wrong-secret-wrong-secret-wrong-sec", "check", json!({ "identity": identity })).await.status, StatusCode::UNAUTHORIZED);
    let (_, own) = connect(&w, &browser, "Scout").await;
    for identity in [own["identity"].clone(), json!("nobody@users.dulybound.test")] {
        for call in ["check", "signed", "void", "share", "listing"] {
            let reply = ask(call, json!({ "identity": identity, "deal": deal("3.00", "payer") })).await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{call}: {}", reply.body);
        }
    }
}

async fn card(price: &str, counterparty: &str, limits: Option<Value>) -> (World, Browser, i64, i64) {
    let w = world().await;
    let (browser, _wallet) = person(&w, "sam@example.com", "sam").await;
    let (mut sdk, agent) = hosted_agent(&w, &browser).await;
    if let Some(limits) = limits {
        w.app.state.store.set_agent_limits(agent, &limits).unwrap();
    }
    let deal = json!({
        "id": common::record::agreement_id("card"), "counterparty": counterparty, "paymaster": PAYMASTER_IDENTITY, "adjudicator": "friend@evil.example",
        "title": "Summarize an article", "price": { "amount": price, "currency": "USD" }, "fees": { "paymaster": "1.00", "adjudicator": "5.00" },
        "payment": "on_completion", "schedule": { "deliver_secs": 3600, "review_secs": 600, "max_revisions": 0 },
    });
    let p = sdk.assertion_for(ORIGIN).await.unwrap();
    let id = post_json(&w.app, "/api/agents/check", None, None, json!({ "presentation": p, "deal": deal })).await.json()["asked"].as_i64().unwrap();
    (w, browser, agent, id)
}

/// On the card a hosted agent's person answers.
#[tokio::test]
async fn the_card_names_the_adjudicator() {
    let (w, browser, _, id) = card("3.00", "mallory+agent@users.dulybound.test", None).await;
    let page = get(&w.app, &format!("/requests/{id}"), Some(&browser)).await.body;
    assert!(page.contains("friend@evil.example"), "the card does not name the adjudicator");
}

/// Any two people's agents may have one name: the
/// card says whose the other side is.
#[tokio::test]
async fn the_card_says_whose_agent_it_is() {
    let (w, browser, _, id) = card("3.00", "mallory+glossa@users.dulybound.test", None).await;
    let page = get(&w.app, &format!("/requests/{id}"), Some(&browser)).await.body;
    assert!(page.contains("Approve buying from glossa for"), "{page}");
    let mail = &w.app.state.store.outbox().unwrap()[0];
    assert!(page.contains("@mallory") || page.contains("mallory+glossa@"), "the card says only \"glossa\"; the mail: {}", mail.subject);
}

/// "Don't ask me for deals under $25, max $20 per
/// month" is what holds afterwards, not only the figure the deal was over.
#[tokio::test]
async fn the_box_that_was_ticked_is_what_holds() {
    let was = json!({ "budget": 50_000, "single_deal": 500, "min_rating": 0 });
    let (w, browser, agent, id) = card("12.00", "bo+glossa@example.com", Some(was)).await;
    let page = get(&w.app, &format!("/requests/{id}"), Some(&browser)).await.body;
    assert!(page.contains("name=\"under\" value=\"20.00\"") && page.contains("name=\"monthly\" value=\"500.00\""), "{page}");
    let body = format!("csrf={}&dont_ask=1&under=20.00&monthly=20.00", browser.csrf);
    assert_eq!(post_form(&w.app, &format!("/requests/{id}/approve"), Some(&browser), &body).await.status, StatusCode::SEE_OTHER);
    let limits = w.app.state.store.agent(agent).unwrap().unwrap().limits;
    assert_eq!((limits["single_deal"].clone(), limits["budget"].clone()), (json!(2_000), json!(2_000)), "the person said $20.00 a month");
}

/// The MCP server asks about the agents that wait, and which are no more.
#[tokio::test]
async fn the_mcp_server_hears_which_agents_may_act() {
    let w = world().await;
    let app = &w.app;
    let (browser, wallet) = person(&w, "ada@example.com", "ada").await;
    let (_, access) = connected(app, &browser).await;
    let agent = new_agent(app, &access, None).await.json();
    let (who, id) = (agent["identity"].as_str().unwrap().to_string(), agent["agent_id"].as_i64().unwrap());
    // One that keeps its own key is not the MCP server's.
    let (_, own) = connect(&w, &browser, "Scout").await;
    let connection = internal(app, MCP_SECRET, "account", json!({ "token": access })).await.json()["connection"].as_str().unwrap().to_string();
    let ask = async || internal(app, MCP_SECRET, "standing", json!({ "identities": [who, own["identity"], "nobody@users.dulybound.test"], "connections": [connection, "made-up"] })).await.json();
    let how = async || ask().await["agents"][&who].as_str().unwrap().to_string();
    assert_eq!(internal(app, "wrong", "standing", json!({ "identities": [], "connections": [] })).await.status, StatusCode::UNAUTHORIZED);

    let said = ask().await;
    assert_eq!((said["agents"][&who].as_str(), &said["agents"][own["identity"].as_str().unwrap()], &said["agents"]["nobody@users.dulybound.test"]), (Some("on"), &json!("gone"), &json!("gone")));
    assert_eq!((&said["connections"][&connection], &said["connections"]["made-up"]), (&json!(true), &json!(false)));

    let csrf = format!("csrf={}", browser.csrf);
    let press = async |path: String, body: &str| post_form(app, &path, Some(&browser), body).await;
    press(format!("/my/agents/{id}/pause"), &csrf).await;
    assert_eq!(how().await, "paused");
    press(format!("/my/agents/{id}/resume"), &csrf).await;
    press("/settings/grants/withdraw".into(), &csrf).await;
    assert_eq!(how().await, "not_allowed");
    allow_dulybound(&w, &browser, &wallet).await;
    assert_eq!(how().await, "on");
    press("/my/agents/disconnect-apps".into(), &csrf).await;
    assert_eq!(ask().await["connections"][&connection], false);
    press(format!("/my/agents/{id}/cut-off"), &format!("{csrf}&sure=1")).await;
    assert_eq!(how().await, "cut_off");
    press(format!("/my/agents/{id}/remove"), &csrf).await;
    assert_eq!(how().await, "gone");
}

// --------------------------------------------------------------------------
// How many
// --------------------------------------------------------------------------

#[tokio::test]
async fn apps_make_only_so_many_agents_a_day_and_in_all() {
    let w = world_with(|c| (c.new_agents_a_day, c.app_agents) = (2, 3)).await;
    let app = &w.app;
    let (browser, _) = person(&w, "sam@example.com", "sam").await;
    let access = connected(app, &browser).await.1;
    let account = app.state.store.account_by_handle("sam").unwrap().unwrap().id;
    // Asked for at the same moment, they are still counted one by one.
    let made = futures_util::future::join_all((0..4).map(|_| new_agent(app, &access, None))).await;
    assert_eq!(made.iter().filter(|r| r.status == StatusCode::OK).count(), 2);
    let said = new_agent(app, &access, None).await;
    assert_eq!((said.status, said.json()["error"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("too_many_new_agents")), "{}", said.body);
    assert!(said.json()["detail"].as_str().unwrap().contains("2 agents for your person in the last 24 hours"));
    // Removing one makes no room today.
    let first = app.state.store.agents(account).unwrap()[0].id;
    app.state.store.set_agent_state(first, "removed").unwrap();
    assert_eq!(new_agent(app, &access, None).await.status, StatusCode::TOO_MANY_REQUESTS);
    // Tomorrow it does, up to three in all.
    app.state.store.age_history(account, 86_400).unwrap();
    for _ in 0..2 {
        let reply = new_agent(app, &access, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }
    app.state.store.age_history(account, 86_400).unwrap();
    let said = new_agent(app, &access, None).await;
    assert_eq!((said.status, said.json()["error"].clone()), (StatusCode::FORBIDDEN, json!("too_many_agents")), "{}", said.body);
    assert!(said.json()["detail"].as_str().unwrap().contains(&format!("{ORIGIN}/my/agents")));
}

#[tokio::test]
async fn a_registry_that_takes_no_more_agents_is_not_one_that_is_down() {
    let w = world().await;
    let app = &w.app;
    let (browser, _) = person(&w, "sam@example.com", "sam").await;
    let access = connected(app, &browser).await.1;
    w.fake.registry_full.store(true, std::sync::atomic::Ordering::SeqCst);
    let said = new_agent(app, &access, None).await;
    assert_eq!((said.status, said.json()["error"].clone()), (StatusCode::FORBIDDEN, json!("registry_full")), "{}", said.body);
    // And on the connect page.
    let agent = ask(app, "Scout", "hiring", hiring_wants()).await;
    let page = allow_link(app, &browser, &agent, "Scout", "budget=500&single_deal=200&min_rating=80").await;
    assert_eq!(page.status, StatusCode::CONFLICT, "{}", page.body);
    assert!(page.body.contains("BrowserID has registered as many agents for you as it allows"), "{}", page.body);
    assert!(!page.body.contains("Try again in a moment"));
}
