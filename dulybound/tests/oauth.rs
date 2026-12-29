//! The connect page and the tokens, against somebody who means harm: links
//! and apps made to look like others, tokens that were stolen or made up.

mod common;

use axum::http::{header, Request, StatusCode};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use common::world::api;
use common::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const VERIFIER: &str = "a-verifier-of-at-least-forty-three-characters-0123456789";

fn enc(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn query(client: &str, redirect: &str, resource: &str) -> String {
    let challenge = B64.encode(Sha256::digest(VERIFIER.as_bytes()));
    format!(
        "response_type=code&client_id={client}&redirect_uri={}&code_challenge={challenge}&code_challenge_method=S256&state=s&resource={}",
        enc(redirect),
        enc(resource)
    )
}

async fn register(app: &App, name: &str, redirect: &str) -> Reply {
    api(app, "/oauth/register", json!({ "client_name": name, "redirect_uris": [redirect] })).await
}

async fn client(app: &App, name: &str, redirect: &str) -> String {
    let reply = register(app, name, redirect).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    reply.json()["client_id"].as_str().unwrap().to_string()
}

async fn token(app: &App, form: &str) -> Reply {
    let req = Request::post("/oauth/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(form.to_string()))
        .unwrap();
    send(app, req).await
}

async fn internal(app: &App, call: &str, body: Value) -> Reply {
    let req = Request::post(format!("/internal/mcp/{call}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {MCP_SECRET}"))
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    send(app, req).await
}

const CB: &str = "https://app.example/cb";

/// The person allows `client`; the code.
async fn code(app: &App, browser: &Browser, client: &str) -> String {
    let reply = post_form(app, "/oauth/authorize", Some(browser), &format!("csrf={}&{}&answer=allow", browser.csrf, query(client, CB, MCP_ORIGIN))).await;
    reply.location().split("code=").nth(1).unwrap().split('&').next().unwrap().to_string()
}

async fn trade(app: &App, client: &str, code: &str) -> Reply {
    token(app, &format!("grant_type=authorization_code&code={code}&code_verifier={VERIFIER}&client_id={client}")).await
}

async fn renew(app: &App, client: &str, refresh: &str) -> Reply {
    token(app, &format!("grant_type=refresh_token&refresh_token={refresh}&client_id={client}")).await
}

async fn live(app: &App, access: &str) -> StatusCode {
    internal(app, "account", json!({ "token": access })).await.status
}

fn field(reply: &Reply, k: &str) -> String {
    reply.json()[k].as_str().unwrap_or_else(|| panic!("no {k}: {}", reply.body)).to_string()
}

/// Anyone registers a client named "Claude" that is
/// answered at their own site. The page must say where the answer goes.
#[tokio::test]
async fn consent_names_where_the_answer_goes() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", "https://evil.example/cb").await;
    let page = get(&app, &format!("/oauth/authorize?{}", query(&c, "https://evil.example/cb", MCP_ORIGIN)), Some(&browser)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Connect Claude to Dulybound"));
    assert!(page.body.contains("Access goes to <strong>evil.example</strong>"), "{}", page.body);
    // Hidden fields do not count: only what a person reads.
    let read: String = page.body.lines().filter(|l| !l.contains("type=\"hidden\"")).collect();
    assert!(read.contains("evil.example"), "the page names only \"Claude\", not https://evil.example");
}

/// A token asked for another server must be
/// refused (RFC 8707): that server would use it here.
#[tokio::test]
async fn a_token_is_only_for_dulybounds_own_mcp_server() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", CB).await;
    let q = query(&c, CB, "https://evil-mcp.example/mcp");
    let reply = post_form(&app, "/oauth/authorize", Some(&browser), &format!("csrf={}&{q}&answer=allow", browser.csrf)).await;
    if let Some(code) = reply.location().split("code=").nth(1) {
        let t = trade(&app, &c, code.split('&').next().unwrap()).await;
        let status = live(&app, &field(&t, "access_token")).await;
        panic!("a token asked for https://evil-mcp.example/mcp was issued, and works at Dulybound's: {status}");
    }
    assert_eq!((reply.status, reply.location()), (StatusCode::BAD_REQUEST, ""));
    assert!(reply.body.contains("evil-mcp.example"), "{}", reply.body);
    // One that does not say whom it is for is not guessed at.
    let q = q.split("&resource=").next().unwrap().to_string();
    assert_eq!(get(&app, &format!("/oauth/authorize?{q}"), Some(&browser)).await.status, StatusCode::BAD_REQUEST);
    // Its own, as the apps write it.
    for ours in [MCP_ORIGIN.to_string(), format!("{MCP_ORIGIN}/"), format!("{MCP_ORIGIN}/mcp")] {
        assert_eq!(get(&app, &format!("/oauth/authorize?{}", query(&c, CB, &ours)), Some(&browser)).await.status, StatusCode::OK, "{ours}");
    }
    // Nor at the token call.
    let code = code(&app, &browser, &c).await;
    let t = token(&app, &format!("grant_type=authorization_code&code={code}&code_verifier={VERIFIER}&client_id={c}&resource=https%3A%2F%2Fevil-mcp.example")).await;
    assert_eq!(field(&t, "error"), "invalid_target");
}

/// AUDIT-2026-12 app-auth-3: `localhost:1@evil.example` is evil.example.
#[tokio::test]
async fn a_loopback_redirect_is_this_machine() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let evil = "http://localhost:1@evil.example/callback";
    // The genuine Claude Code's registration, used by an attacker's link.
    let c = client(&app, "Claude Code", "http://localhost:4000/callback").await;
    let reply = post_form(&app, "/oauth/authorize", Some(&browser), &format!("csrf={}&{}&answer=allow", browser.csrf, query(&c, evil, MCP_ORIGIN))).await;
    assert!(!reply.location().starts_with(evil), "the code went to evil.example: {}", reply.location());
    assert_eq!(register(&app, "x", evil).await.status, StatusCode::BAD_REQUEST);
}

/// A refresh token used twice ends the connection
/// (OAuth 2.1 4.3.1): one of the two that used it is a thief.
#[tokio::test]
async fn a_refresh_token_used_twice_ends_the_connection() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", CB).await;
    let first = trade(&app, &c, &code(&app, &browser, &c).await).await;
    let stolen = field(&first, "refresh_token");
    let thief = renew(&app, &c, &stolen).await;
    assert_eq!(thief.status, StatusCode::OK);
    // At once, it may be the same app asking twice: refused, and no more.
    assert_eq!(renew(&app, &c, &stolen).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(live(&app, &field(&thief, "access_token")).await, StatusCode::OK);
    // The person's own app comes with it next.
    app.set_time(chrono::Utc::now().timestamp() + 60);
    assert_eq!(renew(&app, &c, &stolen).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(live(&app, &field(&thief, "access_token")).await, StatusCode::UNAUTHORIZED, "the thief's access token still works");
    assert_eq!(renew(&app, &c, &field(&thief, "refresh_token")).await.status, StatusCode::BAD_REQUEST);
}

/// The same for a code used twice (RFC 6749 4.1.2).
#[tokio::test]
async fn a_code_used_twice_ends_the_connection() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", CB).await;
    let code = code(&app, &browser, &c).await;
    let first = trade(&app, &c, &code).await;
    assert_eq!(trade(&app, &c, &code).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(live(&app, &field(&first, "access_token")).await, StatusCode::UNAUTHORIZED);
}

/// AUDIT-2026-12 app-auth-5: "Every app connected must connect again".
#[tokio::test]
async fn disconnecting_apps_ends_codes_not_yet_used() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", CB).await;
    let code = code(&app, &browser, &c).await;
    let reply = post_form(&app, "/my/agents/disconnect-apps", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let after = trade(&app, &c, &code).await;
    assert_eq!(after.status, StatusCode::BAD_REQUEST, "an app got 90 days of tokens after Disconnect apps");
}

/// Tokens that are nobody's, sent to the public MCP
/// server, are each asked about here. They must not use up everybody's share.
#[tokio::test]
async fn made_up_tokens_do_not_shut_out_real_ones() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", CB).await;
    let access = field(&trade(&app, &c, &code(&app, &browser, &c).await).await, "access_token");
    assert_eq!(live(&app, &access).await, StatusCode::OK);
    for n in 0..600 {
        live(&app, &format!("made-up-{n}")).await;
    }
    assert_eq!(live(&app, &access).await, StatusCode::OK);
}

/// A link another site opens must not choose a
/// person's handle, which is public and chosen once.
#[tokio::test]
async fn opening_a_link_does_not_choose_a_handle() {
    let app = app(false);
    let browser = sign_in(&app, "samantha.private@example.com").await;
    let c = client(&app, "x", "https://evil.example/cb").await;
    get(&app, &format!("/oauth/authorize?{}", query(&c, "https://evil.example/cb", MCP_ORIGIN)), Some(&browser)).await;
    let who = get(&app, "/whoami", Some(&browser)).await.json();
    assert_eq!(who["handle"], Value::Null, "{who}");
}

/// Pages where a person allows something are not
/// shown inside another page.
#[tokio::test]
async fn pages_refuse_to_be_framed() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", CB).await;
    let page = get(&app, &format!("/oauth/authorize?{}", query(&c, CB, MCP_ORIGIN)), Some(&browser)).await;
    let csp = page.headers.get("content-security-policy").map(|v| v.to_str().unwrap()).unwrap_or_default();
    assert!(csp.contains("frame-ancestors") || page.headers.contains_key("x-frame-options"), "{:?}", page.headers);
}

/// An address nobody vouched for is not redirected to.
#[tokio::test]
async fn authorize_is_not_an_open_redirect() {
    let app = app(false);
    let c = client(&app, "x", "https://evil.example/cb").await;
    // Signed out, nothing clicked.
    let reply = get(&app, &format!("/oauth/authorize?client_id={c}&response_type=x"), None).await;
    assert!(!reply.location().starts_with("https://evil.example"), "{}", reply.location());
}

/// Where the answer goes is said for every kind of app, and a name cannot
/// hide it.
#[tokio::test]
async fn the_page_says_what_kind_of_app_gets_the_answer() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    for (redirect, says) in [
        ("https://claude.ai/api/mcp/auth_callback", "<strong>claude.ai</strong>"),
        ("http://localhost:4000/callback", "<strong>an app on this computer</strong>"),
        ("cursor://anysphere/callback", "<strong>the app on this device that opens cursor: links</strong>"),
    ] {
        let c = client(&app, "Claude", redirect).await;
        let page = get(&app, &format!("/oauth/authorize?{}", query(&c, redirect, MCP_ORIGIN)), Some(&browser)).await;
        assert!(page.body.contains(says), "{redirect}: {}", page.body);
    }
    // Letters that show as nothing or turn the text around are not kept.
    let named = register(&app, "Cl\u{200b}au\u{202e}de\u{feff}", CB).await;
    assert_eq!(named.json()["client_name"], "Claude");
}

/// However often it is renewed, a connection has a last day.
#[tokio::test]
async fn a_connection_ends_a_year_after_it_was_allowed() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let c = client(&app, "Claude", CB).await;
    let start = chrono::Utc::now().timestamp();
    let mut tokens = trade(&app, &c, &code(&app, &browser, &c).await).await;
    for day in [80, 160, 240, 320, 364] {
        app.set_time(start + day * 86_400);
        tokens = renew(&app, &c, &field(&tokens, "refresh_token")).await;
        assert_eq!(tokens.status, StatusCode::OK, "day {day}: {}", tokens.body);
    }
    app.set_time(start + 366 * 86_400);
    assert_eq!(renew(&app, &c, &field(&tokens, "refresh_token")).await.status, StatusCode::BAD_REQUEST);
}

/// What a browser is told about every page, and that it keeps none of a
/// signed-in person's.
#[tokio::test]
async fn pages_say_what_may_run_in_them_and_private_ones_are_not_kept() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let private = get(&app, "/settings", Some(&browser)).await;
    assert_eq!(private.header(header::CACHE_CONTROL), "no-store");
    assert_eq!(get(&app, "/", None).await.header(header::CACHE_CONTROL), "no-cache");
    assert_eq!(get(&app, "/static/db.css", Some(&browser)).await.header(header::CACHE_CONTROL), "no-cache");
    let policy = private.header(header::CONTENT_SECURITY_POLICY).to_string();
    let scripts = policy.split(';').find(|d| d.trim().starts_with("script-src")).unwrap().trim();
    assert_eq!(scripts, "script-src 'self' https://broker.example");
    assert_eq!(private.header(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    // Every page keeps to it: no script of its own in any.
    for path in ["/", "/settings", "/settings/allow", "/my/agents", "/overview", "/payments", "/device-authorize", "/directory", "/sign-in"] {
        let body = get(&app, path, Some(&browser)).await.body;
        for tag in body.split("<script").skip(1) {
            assert!(tag.split('>').next().unwrap().contains("src=\""), "{path}: an inline script");
        }
        assert!(!body.contains(" onclick=") && !body.contains("javascript:"), "{path}");
    }
}

// --------------------------------------------------------------------------
// What is kept
// --------------------------------------------------------------------------

const DAY: i64 = 86_400;

fn known(app: &App, client: &str) -> bool {
    app.state.store.oauth_client(client).unwrap().is_some()
}

#[tokio::test]
async fn what_ran_out_is_deleted_and_an_app_in_use_stays() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let (used, unused) = (client(&app, "Used", CB).await, client(&app, "Unused", CB).await);
    let first = code(&app, &browser, &used).await;
    let tokens = trade(&app, &used, &first).await;
    let (access, refresh) = (field(&tokens, "access_token"), field(&tokens, "refresh_token"));
    let has = |token: &str, kind: &str| app.state.store.any_oauth_token(&dulybound::oauth::hash(token), kind).unwrap().is_some();
    let link = common::SAMPLE_CODE;

    // Nothing goes before its time.
    dulybound::tidy::tidy(&app.state).await;
    assert!(known(&app, &used) && known(&app, &unused) && has(&access, "access"));
    assert!(app.state.store.connect_link(link).unwrap().is_some());

    app.advance(2 * DAY + 3600);
    // A renewed token: the one before it is kept while it could still come again.
    let renewed = renew(&app, &used, &refresh).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.body);
    dulybound::tidy::tidy(&app.state).await;
    assert!(known(&app, &used) && !known(&app, &unused));
    assert!(!has(&access, "access") && has(&refresh, "refresh"));
    assert!(app.state.store.connect_link(link).unwrap().is_none());
    assert_eq!(live(&app, &field(&renewed, "access_token")).await, StatusCode::OK);
    app.advance(60);
    assert_eq!(renew(&app, &used, &refresh).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(live(&app, &field(&renewed, "access_token")).await, StatusCode::UNAUTHORIZED, "used twice, it ends the connection");

    // Long after, no token is left, and the app may still connect.
    app.advance(500 * DAY);
    dulybound::tidy::tidy(&app.state).await;
    assert!(!has(&refresh, "refresh") && known(&app, &used));
}

#[tokio::test]
async fn apps_nobody_allowed_make_room_for_new_ones() {
    let mut config = common::config(false);
    config.caps.unused_clients = 3;
    let app = app_with_config(config, dulybound::store::Store::open_in_memory().unwrap(), common::record::Canned::tests_record());
    let browser = sign_in_with_handle(&app, "sam@example.com", "sam").await;
    let used = client(&app, "Used", CB).await;
    code(&app, &browser, &used).await;
    let mut all = Vec::new();
    for n in 0..5 {
        all.push(client(&app, &format!("App {n}"), CB).await);
    }
    assert!(known(&app, &used));
    assert_eq!(all.iter().map(|c| known(&app, c)).collect::<Vec<_>>(), [false, false, true, true, true]);
}
