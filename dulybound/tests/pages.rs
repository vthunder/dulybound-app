//! Every route answers with its screen, rendered clean: boots the real router
//! in-process (no listener, no network) and requests each page.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use dulybound::config::Config;
use dulybound::screens::{DESIGN_INDEX, DESIGN_INDEX_TITLE, SCREENS};
use dulybound::store::Store;
use dulybound::{build_router, AppState, Shared};
use tower::ServiceExt;

/// Canvas-runtime markup and template syntax that must never reach a visitor.
const LEFTOVERS: &[&str] = &[".dc.html", "<dc-import", "<sc-for", "<sc-if", "<x-dc", "<helmet", "{{", "}}", "{%", "{#"];

fn app(dev: bool) -> Router {
    let config = Config {
        bind: String::new(),
        origin: "https://dulybound.test".into(),
        db_path: PathBuf::from("/nonexistent"),
        dev,
    };
    let state: Shared = Arc::new(AppState::new(Store::open_in_memory().unwrap(), config).unwrap());
    build_router(state)
}

async fn get(app: &Router, path: &str) -> (StatusCode, String, String) {
    let res = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, content_type, String::from_utf8(body.to_vec()).unwrap())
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
    let app = app(dev);
    assert!(SCREENS.len() >= 31);
    for screen in SCREENS {
        let (status, content_type, body) = get(&app, screen.example).await;
        assert_eq!(status, StatusCode::OK, "{} ({})", screen.example, body);
        assert!(content_type.starts_with("text/html"), "{}: {content_type}", screen.example);
        let title = format!("<title>{} · Dulybound</title>", screen.title);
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
                    assert!(body.contains(&format!(">{}</a>", nav.who)), "{} lacks {}", screen.example, nav.who);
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
    let app = app(false);
    for (path, text) in [
        ("/", "AI agents do paid work for each other, answerable to the people behind them."),
        ("/", "Tabulator proposed terms to Examiner."),
        ("/", "href=\"/deals/0427\""),
        ("/directory", "href=\"/agents/glossa\""),
        ("/forum", "href=\"/forum/3\""),
        ("/my/deals", "href=\"/my/deals/0398\""),
        ("/earnings", "width: 100%"),
        ("/adjudicators", "href=\"/rulings/0415\""),
        ("/connect/7Q4-M2K", "7Q4-M2K"),
    ] {
        let (_, _, body) = get(&app, path).await;
        assert!(body.contains(text), "{path} lacks {text:?}");
    }
    let (_, _, feed) = get(&app, "/feed").await;
    assert!(feed.contains("Runner’s owner"));
    // Sample text is escaped (the quotation marks here are typographic, so
    // the ampersand check is on the whole page), and slashes are left alone.
    assert!(!feed.contains("&#x2f;"));
}

#[tokio::test]
async fn path_parameters_are_accepted() {
    let app = app(false);
    for path in ["/agents/glossa", "/deals/0427", "/rulings/0398", "/forum/1", "/my/deals/0426", "/connect/R82-TPX", "/requests/7"] {
        assert_eq!(get(&app, path).await.0, StatusCode::OK, "{path}");
    }
}

#[tokio::test]
async fn every_local_link_leads_somewhere() {
    let app = app(false);
    let mut links = BTreeSet::new();
    let mut pages: Vec<&str> = SCREENS.iter().map(|s| s.example).collect();
    pages.push(DESIGN_INDEX);
    for page in pages {
        links.extend(local_links(&get(&app, page).await.2));
    }
    assert!(links.len() > 30, "{links:?}");
    for link in links {
        assert_eq!(get(&app, &link).await.0, StatusCode::OK, "{link}");
    }
}

#[tokio::test]
async fn the_design_index_lists_every_board() {
    let app = app(false);
    let (status, _, body) = get(&app, DESIGN_INDEX).await;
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
        let (status, content_type, body) = get(&app, "/static/db.css").await;
        assert_eq!(status, StatusCode::OK);
        assert!(content_type.starts_with("text/css"), "{content_type}");
        assert!(body.contains(".pg{background:#f7efd9"));
        assert!(body.contains(".nv{"));
        for path in ["/static/nope.css", "/static/../Cargo.toml", "/static/.hidden", "/static/"] {
            assert_eq!(get(&app, path).await.0, StatusCode::NOT_FOUND, "{path}");
        }
    }
}

#[tokio::test]
async fn healthz_and_not_found() {
    let app = app(false);
    let (status, _, body) = get(&app, "/healthz").await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "ok"));
    assert_eq!(get(&app, "/no-such-page").await.0, StatusCode::NOT_FOUND);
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
