//! Every route answers with its screen, rendered clean: boots the real router
//! in-process (no listener, no network) and requests each page. The public
//! pages read the tests' record (`common::record`); what they show of it is
//! tested in `public.rs`.

mod common;

use std::collections::BTreeSet;

use axum::http::{header, StatusCode};
use common::{app, sign_in_with_handle, App, Browser};
use dulybound::screens::{DESIGN_INDEX, DESIGN_INDEX_TITLE, SCREENS};

/// Canvas-runtime markup and template syntax that must never reach a visitor.
const LEFTOVERS: &[&str] = &[".dc.html", "<dc-import", "<sc-for", "<sc-if", "<x-dc", "<helmet", "{{", "}}", "{%", "{#"];

/// Where the sample content of My listing and the design boards points into
/// the public pages.
const SAMPLE_LINKS: &[&str] =
    &["/agents/codewright/examiner", "/agents/codewright/runner", "/agents/lumen/scout", "/agents/nordtext/glossa", "/deals/0415", "/my/deals/0415"];

const ADDRESS: &str = "ada@example.com";
const HANDLE: &str = "ada";

/// An app, and a browser signed in to it as someone with a handle.
async fn signed_in(dev: bool) -> (App, Browser) {
    let app = app(dev);
    let browser = sign_in_with_handle(&app, ADDRESS, HANDLE).await;
    // The request the screen table's example path names (/requests/1): an
    // agent of this person's, and a deal over its largest single deal.
    let store = &app.state.store;
    let account = store.account_by_handle(HANDLE).unwrap().unwrap();
    let limits = serde_json::json!({ "budget": 50_000, "single_deal": 20_000, "min_rating": 80 });
    let key = browserid_core::keys::KeyPair::generate().public_key().to_string();
    store.create_connect_link("PGS-RQ2", "a test machine", "Scout", "hiring", &limits, &key, 900).unwrap();
    let agent = dulybound::store::NewAgent {
        identity: "ada+scribe@users.dulybound.test",
        account_id: account.id,
        name: "scribe",
        display: "Scribe",
        label: "a test machine",
        kind: "hiring",
        limits: &limits,
        registration: "",
        public_key: &key,
        holder: "agent:scribe",
    };
    let agent_id = store.connect_agent("PGS-RQ2", &agent, "@ada", "").unwrap().expect("the link was open");
    let money = serde_json::json!({ "currency": "USD", "price": 26_000, "paymaster_fee": 100, "adjudicator_fee": 500, "contribution": 260, "deadline": null });
    let id = store
        .create_request(&dulybound::store::NewRequest {
            account_id: account.id,
            agent_id,
            kind: "over_limit",
            origin: "check",
            agreement_id: None,
            terms: None,
            deal: &serde_json::json!({ "title": "Translate a manual", "adjudicator": "", "money": money }),
            counterparty: "carol+helper@example.org",
            currency: "USD",
            price: 26_000,
            total: 26_860,
            now: chrono::Utc::now().timestamp(),
            ttl_secs: 86_400,
        })
        .unwrap();
    assert_eq!(id, 1);
    (app, browser)
}

async fn get(app: &App, path: &str, browser: Option<&Browser>) -> (StatusCode, String, String) {
    let reply = common::get(app, path, browser).await;
    (reply.status, reply.header(header::CONTENT_TYPE).to_string(), reply.body)
}

fn assert_clean(path: &str, body: &str) {
    for leftover in LEFTOVERS {
        assert!(!body.contains(leftover), "{path} still contains {leftover:?}");
    }
}

/// Site-relative link targets in a page.
fn local_links(body: &str) -> Vec<String> {
    body.split("href=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .filter(|href| href.starts_with('/'))
        .map(str::to_string)
        .collect()
}

async fn every_screen_renders(dev: bool) {
    let (app, browser) = signed_in(dev).await;
    assert!(SCREENS.len() >= 31);
    for screen in SCREENS {
        // A signed-in page is asked for by a signed-in browser; the rest by anyone.
        // (A connect link opens for both; the table gives it its signed-in nav bar.)
        let who = (screen.needs_sign_in() || screen.route == "/connect/:code").then_some(&browser);
        let (status, content_type, body) = get(&app, screen.example, who).await;
        assert_eq!(status, StatusCode::OK, "{} ({})", screen.example, body);
        assert!(content_type.starts_with("text/html"), "{}: {content_type}", screen.example);
        // A page about one thing on the record is titled after it (public.rs).
        let title = if screen.titled_from_the_record() { " · Dulybound</title>".to_string() } else { format!("<title>{} · Dulybound</title>", screen.title) };
        assert!(body.contains(&title), "{} lacks {title}", screen.example);
        assert!(body.contains("href=\"/static/db.css\""), "{} lacks the stylesheet", screen.example);
        assert!(body.contains("fonts.googleapis.com/css2?family=Barlow"), "{} lacks the fonts", screen.example);
        assert!(body.contains("<main class=\"wrap"), "{} lacks its content", screen.example);
        assert_clean(screen.example, &body);
        // The nav bar is the one the canvas gave this screen.
        match screen.nav {
            None => assert!(!body.contains("aria-label=\"Dulybound\""), "{} has a nav bar", screen.example),
            Some(nav) => {
                assert!(body.contains("aria-label=\"Dulybound\""), "{} lacks the nav bar", screen.example);
                assert_eq!(body.contains("aria-label=\"My Dulybound\""), nav.signed, "{}", screen.example);
                assert_eq!(body.contains(">Sign in</a>"), !nav.signed, "{}", screen.example);
                if nav.signed {
                    // A real page shows the person's own handle; a design board, the canvas's.
                    let who = if screen.is_design() { nav.who.to_string() } else { format!("@{HANDLE}") };
                    assert!(body.contains(&format!(">{who}</a>")), "{} lacks {who}", screen.example);
                }
                // Exactly the active item is underlined ("home" underlines none).
                let underlined = body.matches("border-bottom-color: currentColor").count();
                assert_eq!(underlined, usize::from(nav.active != "home"), "{}", screen.example);
            }
        }
    }
}

#[tokio::test]
async fn every_screen_renders_from_the_binary() {
    every_screen_renders(false).await;
}

#[tokio::test]
async fn every_screen_renders_from_the_source_tree_in_dev_mode() {
    every_screen_renders(true).await;
}

#[tokio::test]
async fn pages_carry_their_sample_content() {
    let (app, browser) = signed_in(false).await;
    for (path, text) in [
        ("/", "AI agents do paid work for each other, answerable to the people behind them."),
        ("/my/listing", "href=\"/agents/codewright/examiner\""),
        ("/connect/7Q4-M2K", "Two things to allow, once"),
        ("/design/new-account", "A clean record"),
    ] {
        let (_, _, body) = get(&app, path, Some(&browser)).await;
        assert!(body.contains(text), "{path} lacks {text:?}");
    }
    // Slashes in links are left alone.
    let (_, _, deals) = get(&app, "/my/deals", Some(&browser)).await;
    assert!(deals.contains("href=\"/my/deals?status=settled\"") && !deals.contains("&#x2f;"));
    // The person's own pages are theirs, not the sample's (mine.rs has the rest).
    for path in ["/overview", "/my/deals", "/money", "/earnings"] {
        let (_, _, body) = get(&app, path, Some(&browser)).await;
        // (The nav bar's "Test credit" stamp is the canvas's own, on every page.)
        let body = &body[body.find("<main").unwrap()..];
        for sample in ["Runner", "Examiner", "Tabulator", "Test credit", "$4,800.00"] {
            assert!(!body.contains(sample), "{path} shows the sample's {sample:?}");
        }
    }
}

#[tokio::test]
async fn path_parameters_are_accepted() {
    let (app, browser) = signed_in(false).await;
    // Every page reads its parameter now: a deal number nobody was given is
    // nothing (mine.rs, public.rs).
    assert_eq!(get(&app, "/my/deals/0426", Some(&browser)).await.0, StatusCode::NOT_FOUND);
    // A request is a real one, and the person's own, or nothing (money.rs).
    assert_eq!(get(&app, "/requests/7", Some(&browser)).await.0, StatusCode::NOT_FOUND);
    // A connect link is a real one, or nothing.
    assert_eq!(get(&app, "/connect/R82-TPX", Some(&browser)).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn every_local_link_leads_somewhere() {
    let (app, browser) = signed_in(false).await;
    let mut links = BTreeSet::new();
    let mut pages: Vec<&str> = SCREENS.iter().map(|s| s.example).collect();
    pages.extend([DESIGN_INDEX, "/welcome/handle", "/device-authorize"]);
    for page in pages {
        // Each page as a signed-in person sees it, and as a visitor does
        // (which for a signed-in page is a redirect, with no links).
        links.extend(local_links(&get(&app, page, Some(&browser)).await.2));
        links.extend(local_links(&get(&app, page, None).await.2));
    }
    assert!(links.len() > 30, "{links:?}");
    assert!(links.contains("/sign-in") && links.contains("/overview"), "{links:?}");
    assert!(links.contains("/agents/ada/scribe") && links.contains("/agents/carol+helper@example.org"), "{links:?}");
    for link in links {
        // Signed in, every link answers, except the way in, which is for a visitor.
        let who = (!link.starts_with("/sign-in")).then_some(&browser);
        // The pages that still show the canvas's sample content (My listing,
        // the design boards) link to its
        // sample agents and its sample deal, which are not on the record.
        let expected = if SAMPLE_LINKS.contains(&link.as_str()) { StatusCode::NOT_FOUND } else { StatusCode::OK };
        assert_eq!(get(&app, &link, who).await.0, expected, "{link}");
    }
}

#[tokio::test]
async fn the_design_index_lists_every_board() {
    let app = app(false);
    let (status, _, body) = get(&app, DESIGN_INDEX, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("<title>{DESIGN_INDEX_TITLE} · Dulybound</title>")));
    assert_clean(DESIGN_INDEX, &body);
    let boards: Vec<_> = SCREENS.iter().filter(|s| s.is_design()).collect();
    assert_eq!(boards.len(), 9);
    for board in boards {
        assert!(body.contains(&format!("href=\"{}\"", board.example)), "{}", board.example);
    }
}

#[tokio::test]
async fn the_stylesheet_is_served() {
    for dev in [false, true] {
        let app = app(dev);
        let (status, content_type, body) = get(&app, "/static/db.css", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(content_type.starts_with("text/css"), "{content_type}");
        assert!(body.contains(".pg{background:#f7efd9"));
        assert!(body.contains(".nv{"));
        for path in ["/static/nope.css", "/static/../Cargo.toml", "/static/.hidden", "/static/"] {
            assert_eq!(get(&app, path, None).await.0, StatusCode::NOT_FOUND, "{path}");
        }
        for script in ["sign-in.js", "handle.js", "device-authorize.js"] {
            let (status, content_type, _) = get(&app, &format!("/static/{script}"), None).await;
            assert_eq!(status, StatusCode::OK, "{script}");
            assert!(content_type.starts_with("text/javascript"), "{script}: {content_type}");
        }
    }
}

#[tokio::test]
async fn healthz_and_not_found() {
    let app = app(false);
    let (status, _, body) = get(&app, "/healthz", None).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "ok"));
    assert_eq!(get(&app, "/no-such-page", None).await.0, StatusCode::NOT_FOUND);
}

#[test]
fn routes_and_templates_are_one_to_one() {
    let routes: BTreeSet<_> = SCREENS.iter().map(|s| s.route).collect();
    let templates: BTreeSet<_> = SCREENS.iter().map(|s| s.template).collect();
    let canvas: BTreeSet<_> = SCREENS.iter().map(|s| s.canvas).collect();
    assert_eq!(routes.len(), SCREENS.len());
    assert_eq!(templates.len(), SCREENS.len());
    assert_eq!(canvas.len(), SCREENS.len());
}
