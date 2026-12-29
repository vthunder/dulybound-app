//! Sign-in, sessions, accounts and handles, through the real router with
//! presentation verification stubbed (see `common::StubVerifier`).

mod common;

use axum::http::{header, StatusCode};
use common::{
    app, get, post_form, post_json, presentation, send, session_cookie, session_id, sign_in, sign_in_with_handle,
    App, Browser, HANDLE_DOMAIN, ORIGIN,
};
use dulybound::routes::HANDLE_CHECKS_PER_MINUTE;
use dulybound::screens::SCREENS;
use dulybound::store::SESSION_TTL_SECS;
use serde_json::json;

const ADA: &str = "ada@example.com";
const BOB: &str = "bob@example.org";

async fn present(app: &App, presentation: &str) -> common::Reply {
    post_json(app, "/session/from-presentation", None, None, json!({ "presentation": presentation })).await
}

fn handle_of(app: &App, address: &str) -> Option<String> {
    app.state.store.find_or_create_account(address).unwrap().handle
}

// --------------------------------------------------------------------------
// Sign-in
// --------------------------------------------------------------------------

/// "Sign in" opens the sign-in window on the page the person is on: every
/// page a visitor sees loads the broker's script and ours, and the nav bar's
/// "Sign in" is marked for it. A signed-in page loads neither.
#[tokio::test]
async fn sign_in_opens_the_window_from_any_page() {
    let app = app(false);
    for path in ["/", "/directory", "/sign-in?next=/my/agents"] {
        let page = get(&app, path, None).await;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        assert!(page.body.contains("<script src=\"https://broker.example/include.js\"></script>"), "{path}");
        assert!(page.body.contains("<script src=\"/static/sign-in.js\" defer></script>"), "{path}");
        assert!(page.body.contains("<a class=\"nv\" href=\"/sign-in\" data-sign-in"), "{path}");
    }
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let page = get(&app, "/", Some(&browser)).await;
    assert!(!page.body.contains("include.js") && !page.body.contains("sign-in.js") && !page.body.contains("data-sign-in"));
}

/// A sign-in that could not be checked is not a bad one: it may be tried
/// again.
#[tokio::test]
async fn a_sign_in_that_cannot_be_checked_now_says_so() {
    let app = app(false);
    let reply = present(&app, "unavailable|").await;
    assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("Try again in a moment.")));
}

/// The sign-in page is never the first step. It is what a signed-out visitor
/// gets at a signed-in page's address: one button, which opens the window,
/// and no email field of ours.
#[tokio::test]
async fn the_sign_in_page_is_for_a_visitor_at_a_signed_in_page() {
    let app = app(false);
    let page = get(&app, "/sign-in?next=/my/agents", None).await;
    assert_eq!(page.status, StatusCode::OK);
    for text in [
        "<h1 class=\"h1\">Sign in to continue</h1>",
        "<p>You need to sign in to see this page.</p>",
        "<button class=\"btn btn-p\" type=\"button\" data-sign-in data-next=\"/my/agents\">Sign in</button>",
        "<a class=\"btn\" href=\"/\">Back to the homepage</a>",
    ] {
        assert!(page.body.contains(text), "the sign-in page lacks {text:?}: {}", page.body);
    }
    assert!(!page.body.contains("type=\"email\"") && !page.body.contains("No password") && !page.body.contains("did not finish"));
    // A `next` that leaves the site is dropped.
    for next in ["https://elsewhere.example/", "//elsewhere.example", "/sign-in"] {
        let page = get(&app, &format!("/sign-in?next={next}"), None).await;
        assert!(page.body.contains("data-next=\"/overview\""), "{next}");
    }
}

/// A sign-in that did not finish lands on the sign-in page, which says so in
/// words of its own (never the link's) and offers to try again.
#[tokio::test]
async fn a_sign_in_that_did_not_finish_says_so() {
    let app = app(false);
    for (code, why) in [
        ("closed", "The sign-in window was closed before it was done."),
        ("refused", "The sign-in could not be verified."),
        ("unloaded", "The sign-in window could not be opened."),
        ("%3Cb%3Ehello", "The sign-in could not be completed."),
    ] {
        let page = get(&app, &format!("/sign-in?failed={code}&next=/payments"), None).await;
        assert_eq!(page.status, StatusCode::OK, "{code}");
        for text in [
            "<h1 class=\"h1\">The sign-in did not finish</h1>".to_string(),
            format!("<p>{why}</p>"),
            "<button class=\"btn btn-p\" type=\"button\" data-sign-in data-next=\"/payments\">Try again</button>".to_string(),
            "<a class=\"btn\" href=\"/\">Back to the homepage</a>".to_string(),
        ] {
            assert!(page.body.contains(&text), "{code} lacks {text:?}: {}", page.body);
        }
        assert!(!page.body.contains("hello") && !page.body.contains("Sign in to continue"), "{code}");
    }
}

#[tokio::test]
async fn signing_in_creates_an_account_and_a_session() {
    let app = app(false);
    let reply = present(&app, &presentation("Ada@Example.com", ORIGIN)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = reply.json();
    assert_eq!(body["email"], ADA);
    assert!(body["handle"].is_null());
    let csrf = body["csrf"].as_str().unwrap().to_string();

    // The cookie: HttpOnly, 30 days, Secure, SameSite=Lax, and this host's alone.
    let set = reply.header(header::SET_COOKIE).to_string();
    assert!(set.starts_with("__Host-dulybound_session="), "{set}");
    for attribute in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/", "Max-Age=2592000"] {
        assert!(set.contains(attribute), "{set} lacks {attribute}");
    }
    assert!(!set.contains("Domain"), "{set}");

    // The session is the account's, with that CSRF value and the issuer that confirmed the address.
    let browser = Browser { cookie: session_cookie(&reply).unwrap(), csrf: csrf.clone() };
    let session = app.state.store.session(session_id(&browser)).unwrap().unwrap();
    assert_eq!((session.account.address.as_str(), session.csrf, session.issuer.as_str()), (ADA, csrf, "example.com"));
    assert!(session.account.created_at > 0);
    let who = get(&app, "/whoami", Some(&browser)).await.json();
    assert_eq!((who["authenticated"].as_bool(), who["handle"].is_null()), (Some(true), true));

    // Signing in again finds the same account.
    let again = sign_in(&app, ADA).await;
    let second = app.state.store.session(session_id(&again)).unwrap().unwrap();
    assert_eq!(second.account.id, session.account.id);
    assert_ne!(session_id(&again), session_id(&browser));
}

#[tokio::test]
async fn in_dev_mode_the_cookie_is_not_marked_secure() {
    let app = app(true);
    let reply = present(&app, &presentation(ADA, ORIGIN)).await;
    let set = reply.header(header::SET_COOKIE);
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax") && !set.contains("Secure"), "{set}");
}

#[tokio::test]
async fn a_bad_presentation_is_refused() {
    let app = app(false);
    for bad in [
        "garbage".to_string(),
        String::new(),
        // Made for another site.
        presentation(ADA, "https://elsewhere.example"),
        // Made for the handle domain's origin, but presented on the site's host.
        presentation(ADA, &format!("https://{HANDLE_DOMAIN}")),
    ] {
        let reply = present(&app, &bad).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(reply.json()["error"], "The sign-in could not be verified.");
        assert!(reply.headers.get(header::SET_COOKIE).is_none(), "{bad}");
    }
    // Not JSON at all.
    let reply = post_form(&app, "/session/from-presentation", None, "presentation=x").await;
    assert!(reply.status.is_client_error());
    assert!(reply.headers.get(header::SET_COOKIE).is_none());
}

#[tokio::test]
async fn an_address_at_the_handle_domain_cannot_sign_in() {
    let app = app(false);
    let reply = present(&app, &presentation(&format!("ada@{HANDLE_DOMAIN}"), ORIGIN)).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(reply.json()["error"].as_str().unwrap().contains("Sign in with your own email address"));
    assert!(reply.headers.get(header::SET_COOKIE).is_none());
}

/// The handle domain's host is the identity provider's: it opens no session,
/// and the site's pages are not there.
#[tokio::test]
async fn the_handle_domains_host_has_the_identity_provider_and_nothing_else() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let on = |method: &str, path: &str| {
        axum::http::Request::builder().method(method).uri(path).header(header::HOST, HANDLE_DOMAIN).header(header::COOKIE, &browser.cookie)
    };
    let proof = presentation(ADA, &format!("https://{HANDLE_DOMAIN}"));
    let body = json!({ "presentation": proof }).to_string();
    let post = |path: &str| on("POST", path).header(header::CONTENT_TYPE, "application/json").body(axum::body::Body::from(body.clone())).unwrap();
    let refused = send(&app, post("/session/from-presentation")).await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);
    assert!(refused.headers.get(header::SET_COOKIE).is_none());

    // The proof the sign-in window passes along is worth a ticket there, and no session.
    let ticket = send(&app, post("/device-authorize/ticket")).await;
    assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
    assert_eq!(ticket.json()["identity"], format!("ada@{HANDLE_DOMAIN}"));
    assert!(ticket.headers.get(header::SET_COOKIE).is_none());

    for path in ["/my/agents?x=1", "/oauth/authorize?a=b", "/whoami", "/"] {
        let away = send(&app, on("GET", path).body(axum::body::Body::empty()).unwrap()).await;
        assert_eq!((away.status, away.location()), (StatusCode::SEE_OTHER, format!("{ORIGIN}{path}").as_str()));
    }
    for path in ["/device-authorize", "/.well-known/browserid", "/static/device-authorize.js", "/healthz"] {
        let there = send(&app, on("GET", path).body(axum::body::Body::empty()).unwrap()).await;
        assert_eq!(there.status, StatusCode::OK, "{path}");
    }
}

// --------------------------------------------------------------------------
// The gate
// --------------------------------------------------------------------------

#[tokio::test]
async fn signed_in_pages_send_a_visitor_to_sign_in() {
    let app = app(false);
    let gated: Vec<_> = SCREENS.iter().filter(|s| s.needs_sign_in()).collect();
    assert_eq!(gated.len(), 8);
    for screen in &gated {
        let reply = get(&app, screen.example, None).await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", screen.example);
        let next = screen.example.replace('/', "%2F");
        assert_eq!(reply.location(), format!("/sign-in?next={next}"), "{}", screen.example);
    }
    // The query is carried along.
    let reply = get(&app, "/my/deals?page=2", None).await;
    assert_eq!(reply.location(), "/sign-in?next=%2Fmy%2Fdeals%3Fpage%3D2");
    // A cookie that names no session is no session.
    let stranger = Browser { cookie: "__Host-dulybound_session=not-a-session".into(), csrf: String::new() };
    assert_eq!(get(&app, "/overview", Some(&stranger)).await.location(), "/sign-in?next=%2Foverview");
    // Public pages and the design boards stay open.
    for open in SCREENS.iter().filter(|s| !s.needs_sign_in()) {
        assert_eq!(get(&app, open.example, None).await.status, StatusCode::OK, "{}", open.example);
    }
}

#[tokio::test]
async fn without_a_handle_every_signed_in_page_leads_to_choosing_one() {
    let app = app(false);
    let browser = sign_in(&app, ADA).await;
    for screen in SCREENS.iter().filter(|s| s.needs_sign_in()) {
        let reply = get(&app, screen.example, Some(&browser)).await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", screen.example);
        assert!(reply.location().starts_with("/welcome/handle?next=%2F"), "{}: {}", screen.example, reply.location());
    }
    // And so does the sign-in page, for someone already signed in.
    let reply = get(&app, "/sign-in?next=/payments", Some(&browser)).await;
    assert_eq!(reply.location(), "/welcome/handle?next=%2Fpayments");
}

#[tokio::test]
async fn an_expired_session_is_signed_out() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    assert_eq!(get(&app, "/overview", Some(&browser)).await.status, StatusCode::OK);
    app.state.store.age_session(session_id(&browser), SESSION_TTL_SECS + 1).unwrap();
    assert_eq!(get(&app, "/overview", Some(&browser)).await.location(), "/sign-in?next=%2Foverview");
}

// --------------------------------------------------------------------------
// Handles
// --------------------------------------------------------------------------

#[tokio::test]
async fn choosing_a_handle() {
    let app = app(false);
    // A visitor is sent to sign in first, and back.
    let reply = get(&app, "/welcome/handle?next=/payments", None).await;
    assert_eq!(reply.location(), "/sign-in?next=%2Fwelcome%2Fhandle%3Fnext%3D%252Fpayments");

    let browser = sign_in(&app, ADA).await;
    let page = get(&app, "/welcome/handle?next=/payments", Some(&browser)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("<title>Choose your handle · Dulybound</title>"));
    assert!(page.body.contains(&format!("name=\"csrf\" value=\"{}\"", browser.csrf)));
    assert!(page.body.contains("name=\"next\" value=\"/payments\""));
    assert!(page.body.contains("Show <span class=\"b\">example.com, verified</span> next to my handle"));
    assert!(page.body.contains("name=\"show_domain\" value=\"1\" checked"));
    // No lines of explanation (bean 7rkb): the page says only what it needs.
    assert!(!page.body.contains("cannot be changed") && !page.body.contains("sm mut"));
    assert!(page.body.contains("<script src=\"/static/handle.js\" defer></script>"));

    let choose = |handle: &'static str| {
        let (app, browser) = (&app, browser.clone());
        async move {
            let body = format!("csrf={}&next=/payments&show_domain=1&handle={handle}", browser.csrf);
            post_form(app, "/welcome/handle", Some(&browser), &body).await
        }
    };

    // Malformed.
    for (handle, reason) in [
        ("", "A handle has 1 to 31 characters."),
        ("%40", "A handle has 1 to 31 characters."),
        ("abcdefghijklmnopqrstuvwxyzabcdef", "A handle has 1 to 31 characters."),
        (".ada", "A handle starts with a letter or a digit."),
        ("ada+lovelace", "A handle uses only letters, digits, dots, hyphens and underscores."),
        ("ada%21", "A handle uses only letters, digits, dots, hyphens and underscores."),
    ] {
        let reply = choose(handle).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{handle}");
        assert!(reply.body.contains(&format!("aria-live=\"polite\">{reason}</span>")), "{handle}: {}", reply.body);
    }
    // What was typed is still in the field, escaped.
    let reply = choose("%22%3E%3Cb%3E").await;
    assert!(reply.body.contains("value=\"&quot;&gt;&lt;b&gt;\""), "{}", reply.body);

    // Reserved.
    for handle in ["admin", "Root", "sys", "sys-checkpointer", "manager", "%40paymaster"] {
        let reply = choose(handle).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{handle}");
        assert!(reply.body.contains(" is reserved.</span>"), "{handle}");
    }
    assert_eq!(handle_of(&app, ADA), None);

    // Taken (by someone else, in whatever case it is typed).
    sign_in_with_handle(&app, BOB, "lovelace").await;
    let reply = choose("%40Lovelace").await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert!(reply.body.contains(">@lovelace is taken.</span>"));
    assert_eq!(handle_of(&app, ADA), None);

    // Free: saved, normalised, and on to the last step, which can be skipped:
    // letting Dulybound manage agents, then where they were going.
    let reply = choose("%40Ada.L-1_x").await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, "/settings/allow?next=%2Fpayments"));
    let last = get(&app, "/settings/allow?next=%2Fpayments", Some(&browser)).await;
    for text in ["Let Dulybound manage your agents", ">Continue</button>", "<a class=\"btn\" href=\"/payments\">Not now</a>"] {
        assert!(last.body.contains(text), "the last step lacks {text:?}");
    }
    assert!(!last.body.contains("identity provider"));
    let account = app.state.store.find_or_create_account(ADA).unwrap();
    assert_eq!((account.handle.as_deref(), account.show_domain), (Some("ada.l-1_x"), true));

    // The nav bar now shows it, on their own pages and on public ones.
    for path in ["/overview", "/payments", "/directory", "/"] {
        let page = get(&app, path, Some(&browser)).await;
        assert!(page.body.contains(">@ada.l-1_x</a>"), "{path}");
        assert!(!page.body.contains(">@codewright</a>") && !page.body.contains(">Sign in</a>"), "{path}");
    }

    // A handle is chosen once: the page is skipped, and a second choice changes nothing.
    assert_eq!(get(&app, "/welcome/handle?next=/payments", Some(&browser)).await.location(), "/payments");
    let reply = choose("another").await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, "/payments"));
    assert_eq!(handle_of(&app, ADA).as_deref(), Some("ada.l-1_x"));
    assert!(!app.state.store.handle_taken("another", ADA).unwrap());
}

#[tokio::test]
async fn a_handle_can_be_chosen_without_showing_the_domain() {
    let app = app(false);
    let browser = sign_in(&app, ADA).await;
    let body = format!("csrf={}&handle=ada", browser.csrf);
    let reply = post_form(&app, "/welcome/handle", Some(&browser), &body).await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, "/settings/allow?next=%2Foverview"));
    let account = app.state.store.find_or_create_account(ADA).unwrap();
    assert_eq!((account.handle.as_deref(), account.show_domain), (Some("ada"), false));
}

#[tokio::test]
async fn the_check_route_says_whether_a_handle_is_free() {
    let app = app(false);
    // Only for someone signed in.
    let reply = get(&app, "/api/handles/check?handle=ada", None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json()["error"], "Not signed in");

    sign_in_with_handle(&app, BOB, "lovelace").await;
    let browser = sign_in(&app, ADA).await;
    let check = |query: &'static str| {
        let (app, browser) = (&app, browser.clone());
        async move {
            let reply = get(app, &format!("/api/handles/check?handle={query}"), Some(&browser)).await;
            assert_eq!(reply.status, StatusCode::OK, "{query}");
            reply.json()
        }
    };
    assert_eq!(check("%40Ada").await, json!({ "ok": true, "reason": null, "handle": "ada" }));
    assert_eq!(check("LOVELACE").await, json!({ "ok": false, "reason": "@lovelace is taken.", "handle": "lovelace" }));
    assert_eq!(check("admin").await, json!({ "ok": false, "reason": "@admin is reserved.", "handle": null }));
    assert_eq!(check("sys-x").await["reason"], "@sys-x is reserved.");
    assert_eq!(check("").await["reason"], "A handle has 1 to 31 characters.");
    assert_eq!(check("-ada").await["reason"], "A handle starts with a letter or a digit.");
    assert_eq!(check("a%20da").await["reason"], "A handle uses only letters, digits, dots, hyphens and underscores.");
    // Checking takes nothing.
    assert_eq!(check("ada").await["ok"], true);
    assert_eq!(handle_of(&app, ADA), None);
}

#[tokio::test]
async fn the_check_route_is_rate_limited_per_session() {
    let app = app(false);
    let ada = sign_in(&app, ADA).await;
    let bob = sign_in(&app, BOB).await;
    for i in 0..HANDLE_CHECKS_PER_MINUTE {
        let reply = get(&app, "/api/handles/check?handle=ada", Some(&ada)).await;
        assert_eq!(reply.status, StatusCode::OK, "check {i}");
    }
    let reply = get(&app, "/api/handles/check?handle=ada", Some(&ada)).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(reply.json()["ok"], false);
    assert!(reply.json()["reason"].as_str().unwrap().starts_with("Too many checks."));
    // Another session has its own count.
    assert_eq!(get(&app, "/api/handles/check?handle=ada", Some(&bob)).await.status, StatusCode::OK);
}

// --------------------------------------------------------------------------
// Settings, the new account's overview
// --------------------------------------------------------------------------

#[tokio::test]
async fn settings_show_how_you_appear_and_save_the_switch() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let page = get(&app, "/settings", Some(&browser)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("id=\"handle\" type=\"text\" value=\"@ada\" readonly"));
    assert!(page.body.contains("<span class=\"sm mut\">Public.</span>") && !page.body.contains("cannot be changed"));
    assert!(page.body.contains("name=\"show_domain\" value=\"1\" checked"));
    assert!(page.body.contains("run by <span class=\"b\">@ada</span> <span class=\"stamp\">example.com, verified</span>"));
    // Sign-in: the private address and the identity provider that confirmed it.
    assert!(page.body.contains("<span class=\"sm\">Email</span><span>ada@example.com</span>"));
    assert!(page.body.contains("<span class=\"sm\">Identity provider</span><span>example.com</span>"));
    assert!(page.body.contains("href=\"https://example.com\">Open example.com</a>"));
    assert!(page.body.contains("action=\"/logout\""));
    assert!(page.body.contains(&format!("name=\"csrf\" value=\"{}\"", browser.csrf)));
    // The sample person is gone from these two sections (the later ones are still sample content).
    assert!(!page.body.contains("value=\"@codewright\"") && !page.body.contains("<span>dana@codewright.dev</span>"));

    // Switch it off.
    let reply = post_form(&app, "/settings/appearance", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, "/settings"));
    assert!(!app.state.store.find_or_create_account(ADA).unwrap().show_domain);
    let page = get(&app, "/settings", Some(&browser)).await;
    assert!(page.body.contains("name=\"show_domain\" value=\"1\"><span>"));
    assert!(page.body.contains("run by <span class=\"b\">@ada</span></p>"));

    // And on again.
    let body = format!("csrf={}&show_domain=1", browser.csrf);
    assert_eq!(post_form(&app, "/settings/appearance", Some(&browser), &body).await.status, StatusCode::SEE_OTHER);
    assert!(app.state.store.find_or_create_account(ADA).unwrap().show_domain);

    // Signed out, it goes nowhere.
    let reply = post_form(&app, "/settings/appearance", None, "show_domain=1").await;
    assert_eq!(reply.location(), "/sign-in?next=%2Fsettings");
}

#[tokio::test]
async fn a_new_accounts_overview_is_the_empty_one() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let page = get(&app, "/overview", Some(&browser)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("<title>Overview · Dulybound</title>"));
    assert!(page.body.contains("Nothing here yet") && !page.body.contains("A clean record"));
    assert!(page.body.contains("Nothing has happened yet."));
    assert!(page.body.contains(">@ada</a>"));
    // Not the sample person's deals.
    assert!(!page.body.contains("href=\"/my/deals/0"));
}

#[tokio::test]
async fn with_a_personal_mail_address_the_handle_is_shown_alone() {
    // Rendered directly: the pages for an address at a personal mail provider.
    let app = app(false);
    let views = &app.state.views;
    let mut vars = serde_json::Map::new();
    for (key, value) in [
        ("csrf", json!("c")),
        ("next", json!("/overview")),
        ("value", json!("")),
        ("line", json!("")),
        ("domain", json!("gmail.com")),
        ("personal", json!(true)),
        ("show_domain", json!(false)),
        ("handle", json!("ada")),
        ("address", json!("the address")),
        ("issuer", json!("broker.example")),
        (
            "allowed",
            json!({
                "idp": "broker.example", "idp_href": "https://broker.example", 
                "agents": { "state": "none", "since": "", "when": "" },
            }),
        ),
        ("pay", json!({ "name": "Paymaster", "identity": "paymaster@pay.test", "fee": "$1.00", "pages": "https://pay.test", "test": true, "hold": null })),
        ("browsers", json!([])),
        ("other_sessions", json!(false)),
        ("updated", json!(false)),
        ("share_deals", json!(true)),
        ("removing", json!(false)),
        ("remove_error", json!("")),
    ] {
        vars.insert(key.into(), value);
    }
    let page = views
        .page("pages/welcome-handle.html", "Choose your handle", serde_json::Value::Null, ORIGIN, vars.clone())
        .unwrap();
    assert!(!page.contains("personal mail address"));
    assert!(!page.contains("name=\"show_domain\"") && !page.contains("verified"));
    let page = views
        .screen(dulybound::screens::by_route("/settings"), serde_json::Value::Null, ORIGIN, vars)
        .unwrap();
    assert!(!page.contains("personal mail address"));
    assert!(!page.contains("name=\"show_domain\"") && !page.contains("gmail.com"));
    assert!(page.contains("run by <span class=\"b\">@ada</span></p>"));
}

// --------------------------------------------------------------------------
// CSRF, sign-out
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_post_without_the_sessions_csrf_value_is_refused() {
    let app = app(false);
    let ada = sign_in(&app, ADA).await;
    let bob = sign_in_with_handle(&app, BOB, "bob").await;

    // Choosing a handle: none, a wrong one, another session's.
    for body in ["handle=ada".to_string(), "csrf=wrong&handle=ada".to_string(), format!("csrf={}&handle=ada", bob.csrf)] {
        let reply = post_form(&app, "/welcome/handle", Some(&ada), &body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{body}");
    }
    assert_eq!(handle_of(&app, ADA), None);

    // The show-domain switch.
    assert!(app.state.store.find_or_create_account(BOB).unwrap().show_domain);
    for body in [String::new(), "csrf=wrong".to_string(), format!("csrf={}", ada.csrf)] {
        let reply = post_form(&app, "/settings/appearance", Some(&bob), &body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{body}");
    }
    assert!(app.state.store.find_or_create_account(BOB).unwrap().show_domain);

    // Signing out.
    for body in [String::new(), "csrf=wrong".to_string(), format!("csrf={}", ada.csrf)] {
        let reply = post_form(&app, "/logout", Some(&bob), &body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{body}");
        assert!(reply.headers.get(header::SET_COOKIE).is_none());
    }
    assert_eq!(get(&app, "/overview", Some(&bob)).await.status, StatusCode::OK);

    // Issuing certs: a session is not enough, whatever it sends. It takes a ticket.
    let keys = json!({ "device_pubkey": "x", "config_pubkey": "y" });
    for csrf in [None, Some("wrong"), Some(bob.csrf.as_str())] {
        let reply = post_json(&app, "/device_cert", Some(&bob), csrf, keys.clone()).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{csrf:?}");
    }
}

#[tokio::test]
async fn signing_out_ends_the_session() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let other = sign_in(&app, ADA).await;
    assert_eq!(get(&app, "/overview", Some(&browser)).await.status, StatusCode::OK);

    let reply = post_form(&app, "/logout", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, "/"));
    let set = reply.header(header::SET_COOKIE);
    assert!(set.starts_with("__Host-dulybound_session=;") && set.contains("Max-Age=0"), "{set}");

    // The old cookie no longer opens anything.
    assert!(app.state.store.session(session_id(&browser)).unwrap().is_none());
    assert_eq!(get(&app, "/overview", Some(&browser)).await.location(), "/sign-in?next=%2Foverview");
    assert_eq!(get(&app, "/whoami", Some(&browser)).await.json()["authenticated"], false);
    assert!(get(&app, "/", Some(&browser)).await.body.contains(">Sign in</a>"));
    // The same person's other browser is still signed in.
    assert_eq!(get(&app, "/overview", Some(&other)).await.status, StatusCode::OK);

    // The header carries the value as well as the form field does.
    let reply = send(
        &app,
        axum::http::Request::post("/logout")
            .header(header::COOKIE, &other.cookie)
            .header("x-csrf-token", &other.csrf)
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert!(app.state.store.session(session_id(&other)).unwrap().is_none());

    // Signing out when signed out is harmless.
    assert_eq!(post_form(&app, "/logout", None, "").await.status, StatusCode::SEE_OTHER);
    // And the account and its handle are still there to sign back in to.
    let back = sign_in(&app, ADA).await;
    assert_eq!(get(&app, "/overview", Some(&back)).await.status, StatusCode::OK);
}
