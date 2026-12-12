//! The Dulybound service — library surface.
//!
//! The binary (`src/main.rs`) is a thin wrapper; the router lives here so
//! integration tests can boot the real app in-process.
//!
//! Stage 2: people sign in, have an account and a handle, this server is
//! the identity provider for `handle@<handle domain>`, and the public pages
//! show the record, read through the indexer (`public.rs`). The signed-in
//! screens of the design canvas are still server-rendered templates showing
//! the canvas's sample content. See `screens.rs` for the route table.

pub mod config;
pub mod error;
pub mod handles;
pub mod idp;
pub mod indexer;
pub mod public;
pub mod record;
pub mod routes;
pub mod screens;
pub mod store;
pub mod verify;
pub mod views;

use axum::extract::State;
use axum::http::{header, HeaderValue, Method, Uri};
use axum::routing::{get, post};
use axum::Router;
use tower_cookies::{CookieManagerLayer, Cookies};
use tower_http::cors::{Any, CorsLayer};
use tower_http::set_header::SetResponseHeaderLayer;

pub use routes::{AppState, Shared};

/// Build the full application router.
pub fn build_router(state: Shared) -> Router {
    // The headless access-cert mint is called cross-origin (by the broker's
    // sign-in window, without credentials), so it gets permissive CORS.
    let mint = Router::new().route("/access/mint", post(idp::access_mint)).layer(
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods([Method::POST, Method::OPTIONS])
            .allow_headers([header::CONTENT_TYPE, header::ACCEPT]),
    );
    let mut router = Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/static/*path", get(routes::static_file))
        .route(screens::DESIGN_INDEX, get(routes::design_index))
        // Sign-in, sessions, accounts, handles.
        .route("/session/from-presentation", post(routes::session_from_presentation))
        .route("/logout", post(routes::logout))
        .route("/whoami", get(routes::whoami))
        .route("/welcome/handle", get(routes::welcome_handle).post(routes::choose_handle))
        .route("/api/handles/check", get(routes::check_handle))
        .route("/settings/appearance", post(routes::save_appearance))
        // The identity provider for handle@<handle domain>.
        .route("/.well-known/browserid", get(idp::well_known))
        .route("/device_cert", post(idp::device_cert))
        .route("/device-authorize", get(idp::device_authorize))
        // Any identity on the record that is not one of this server's
        // agents, by its address (one segment, with an `@`).
        .route("/agents/:address", get(public::agent_by_address))
        .merge(mint);
    for screen in screens::SCREENS {
        router = match screen.route {
            // Screens with a handler of their own (real data).
            "/sign-in" => router.route(screen.route, get(routes::sign_in)),
            "/overview" => router.route(screen.route, get(routes::overview)),
            "/settings" => router.route(screen.route, get(routes::settings)),
            // The public pages: the record, through the indexer.
            "/" => router.route(screen.route, get(public::home)),
            "/directory" => router.route(screen.route, get(public::directory)),
            "/agents/:handle/:name" => router.route(screen.route, get(public::agent)),
            "/deals/:n" => router.route(screen.route, get(public::deal)),
            "/rulings/:n" => router.route(screen.route, get(public::ruling)),
            "/feed" => router.route(screen.route, get(public::feed)),
            "/forum" => router.route(screen.route, get(public::forum)),
            "/forum/:id" => router.route(screen.route, get(public::thread)),
            "/adjudicators" => router.route(screen.route, get(public::adjudicators)),
            // The rest: the canvas's sample content.
            _ => router.route(
                screen.route,
                get(move |State(state): State<Shared>, cookies: Cookies, uri: Uri| {
                    routes::screen(state, cookies, uri, screen)
                }),
            ),
        };
    }
    router
        .fallback(routes::not_found)
        // Always revalidate. Pages and assets change per deploy; `no-cache`
        // still allows a conditional request, never a blindly fresh copy.
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .layer(CookieManagerLayer::new())
        .with_state(state)
}
