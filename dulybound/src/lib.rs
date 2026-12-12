//! The Dulybound service — library surface.
//!
//! The binary (`src/main.rs`) is a thin wrapper; the router lives here so
//! integration tests can boot the real app in-process.
//!
//! Stage 0: every screen of the design canvas is a server-rendered template
//! showing the canvas's sample content. See `screens.rs` for the route table.

pub mod config;
pub mod error;
pub mod routes;
pub mod screens;
pub mod store;
pub mod views;

use axum::extract::State;
use axum::http::{header, HeaderValue};
use axum::routing::get;
use axum::Router;
use tower_http::set_header::SetResponseHeaderLayer;

pub use routes::{AppState, Shared};

/// Build the full application router.
pub fn build_router(state: Shared) -> Router {
    let mut router = Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/static/*path", get(routes::static_file))
        .route(screens::DESIGN_INDEX, get(routes::design_index));
    for screen in screens::SCREENS {
        router = router.route(
            screen.route,
            get(move |State(state): State<Shared>| routes::screen(state, screen)),
        );
    }
    router
        .fallback(routes::not_found)
        // Always revalidate. Pages and assets change per deploy; `no-cache`
        // still allows a conditional request, never a blindly fresh copy.
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .with_state(state)
}
