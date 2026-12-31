//! The Dulybound service — library surface.
//!
//! The binary (`src/main.rs`) is a thin wrapper; the router lives here so
//! integration tests can boot the real app in-process.
//!
//! Stage 5 makes the person's own views real (`mine.rs`): Overview, My
//! deals, one deal's private view, Money and Earnings, from the record, the
//! ledger of what Dulybound committed, the requests and the paymaster.
//!
//! agreement.v2 retires escrow: a deal is approved before work starts and
//! paid when the work is done (`money.rs`: `POST /api/approve`); the person's
//! one ceiling is Dulybound's to keep and count.
//!
//! Stage 4 adds money (`money.rs`, `requests.rs`, `paymaster.rs`,
//! `pay_pages.rs`, `mail.rs`): an agent asks before a deal and commits one,
//! under its limits and the person's ceiling; a deal over either becomes a
//! request the person answers; requests are mailed from an outbox.
//!
//! Stage 3: people sign in, have an account and a handle, this server is
//! the identity provider for `handle@<handle domain>` and for their agents
//! (`handle+name@…`), the public pages show the record, read through the
//! indexer (`public.rs`), and the server is the manager (`manager.rs`): a
//! person allows it two things at their wallet, and it connects their
//! agents (`connect.rs`) and keeps their limits (`my_agents.rs`). Listings
//! (`listing.rs`) are Dulybound's own: the agent keeps its listing through
//! the API, the person on My listing. See `screens.rs` for the route table.

pub mod config;
pub mod connect;
pub mod error;
pub mod guard;
pub mod handles;
pub mod hosted;
pub mod idp;
pub mod indexer;
pub mod letting_go;
pub mod limits;
pub mod listing;
pub mod lookups;
pub mod mail;
pub mod manager;
pub mod mine;
pub mod oauth;
pub mod money;
pub mod my_agents;
pub mod pay_pages;
pub mod paymaster;
pub mod proof;
pub mod presence;
pub mod public;
pub mod record;
pub mod requests;
pub mod routes;
pub mod screens;
pub mod sharing;
pub mod store;
pub mod test_hooks;
pub mod tickets;
pub mod tidy;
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
    // OAuth for MCP clients (oauth.rs): discovery, registration and the
    // token call are made by apps, some from a browser page, so any origin.
    let oauth_routes = Router::new()
        .route("/.well-known/oauth-authorization-server", get(oauth::metadata))
        .route("/oauth/register", post(oauth::register))
        .route("/oauth/token", post(oauth::token))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
                .allow_headers([header::CONTENT_TYPE, header::ACCEPT, header::AUTHORIZATION]),
        );
    let mut router = Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/static/*path", get(routes::static_file))
        .route(screens::DESIGN_INDEX, get(routes::design_index))
        // Sign-in, sessions, accounts, handles.
        .route("/session/from-presentation", post(routes::session_from_presentation))
        .route("/logout", post(routes::logout))
        .route("/sandbox", post(routes::sandbox))
        .route("/how-it-works", get(routes::how_it_works))
        .route("/whoami", get(routes::whoami))
        .route("/welcome/handle", get(routes::welcome_handle).post(routes::choose_handle))
        .route("/api/handles/check", get(routes::check_handle))
        .route("/settings/appearance", post(routes::save_appearance))
        // The agent-facing API: asking to be connected, and credentials.
        .route("/api/connect", post(connect::api_connect))
        .route("/api/connect/poll", post(connect::api_poll))
        .route("/api/agents/credentials", post(connect::api_credentials))
        // Money: asking before a deal, saying one was signed, and what became
        // of a request to the person. Asking for approval is retired (410).
        .route("/api/agents/check", post(money::api_check))
        .route("/api/approve", post(money::api_retired))
        .route("/api/commit", post(money::api_retired))
        .route("/api/agents/signed", post(money::api_signed))
        .route("/api/requests/poll", post(requests::api_poll))
        // What agents share about their deals, if their person lets them.
        .route("/api/deals/sharing", post(sharing::api_sharing))
        .route("/api/deals/share", post(sharing::api_share))
        .route("/my/deals/:n/download", get(letting_go::download))
        .route("/settings/remove", post(my_agents::remove_account))
        .route("/settings/sharing", post(sharing::save_setting))
        // The person's answer to a request.
        .route("/requests/:id/:answer", post(requests::answer))
        .route("/requests/:id/timeline", get(requests::timeline))
        .route("/r/:id", get(requests::short_link))
        // What a person allows Dulybound: the lead-in, and the trip to the wallet.
        .route("/settings/allow", get(connect::allow_page))
        .route("/api/grants/request", post(connect::api_grants_request))
        .route("/api/grants/poll", post(connect::api_grants_poll))
        .route("/settings/grants/withdraw", post(my_agents::withdraw))
        .route("/settings/browsers/remove", post(my_agents::remove_browser))
        .route("/settings/sign-out-others", post(my_agents::sign_out_others))
        // Answering a connect link.
        .route("/connect/:code/allow", post(connect::allow))
        .route("/connect/:code/:answer", post(connect::decline))
        // Listings: the agent's own, and the person's form.
        .route("/api/listing/get", post(listing::api_get))
        .route("/api/listing/set", post(listing::api_set))
        .route("/my/listing/:id", post(listing::save))
        .route("/agents/:handle/:name/listing.json", get(listing::public_json))
        .route("/api/directory", get(listing::api_directory))
        // My agents.
        .route("/my/agents/pause-all", post(my_agents::pause_all))
        .route("/my/agents/disconnect-apps", post(my_agents::disconnect_apps))
        .route("/my/agents/:id/:action", post(my_agents::agent_action))
        // The identity provider for handle@<handle domain>.
        .route("/.well-known/browserid", get(idp::well_known))
        .route("/.well-known/browserid-status", get(idp::status_list))
        .route("/device_cert", post(idp::device_cert))
        .route("/device-authorize", get(idp::device_authorize))
        .route("/device-authorize/from-app", get(tickets::from_app))
        .route("/device-authorize/ticket", post(tickets::ticket))
        // Any identity on the record that is not one of this server's
        // agents, by its address (one segment, with an `@`).
        .route("/agents/:address", get(public::agent_by_address))
        // The connect page for MCP clients, and the MCP server's calls.
        .route("/oauth/authorize", get(oauth::authorize).post(oauth::answer))
        .route("/internal/mcp/account", post(hosted::internal_account))
        .route("/internal/mcp/agent", post(hosted::internal_agent))
        .route("/internal/mcp/agents", post(hosted::internal_new_agent))
        .route("/internal/mcp/check", post(hosted::internal_check))
        .route("/internal/mcp/signed", post(hosted::internal_signed))
        .route("/internal/mcp/void", post(hosted::internal_void))
        .route("/internal/mcp/standing", post(hosted::internal_standing))
        .route("/internal/mcp/presence", post(hosted::internal_presence))
        .route("/internal/mcp/share", post(hosted::internal_share))
        .route("/internal/mcp/listing", post(hosted::internal_listing))
        // Gone: payment methods are on Payments.
        .route("/settings/paymaster", get(pay_pages::paymaster_page))
        // Gone: Money and Earnings are Payments.
        .route("/my/listing", get(listing::my_listing))
        .route("/money", get(mine::to_payments))
        .route("/earnings", get(mine::to_payments))
        .merge(mint)
        .merge(oauth_routes);
    for screen in screens::SCREENS {
        router = match screen.route {
            // Screens with a handler of their own (real data).
            "/sign-in" => router.route(screen.route, get(routes::sign_in)),
            // The person's own views (mine.rs).
            "/overview" => router.route(screen.route, get(mine::overview)),
            "/my/deals" => router.route(screen.route, get(mine::my_deals)),
            "/my/deals/:n" => router.route(screen.route, get(mine::my_deal)),
            "/payments" => router.route(screen.route, get(mine::payments)),
            "/settings" => router.route(screen.route, get(routes::settings)),
            "/requests/:id" => router.route(screen.route, get(requests::request_page)),
            "/my/agents" => router.route(screen.route, get(my_agents::my_agents)),
            "/my/agents/:id" => router.route(screen.route, get(my_agents::my_agent)),
            "/connect/:code" => router.route(screen.route, get(connect::connect)),
            // The public pages: the record, through the indexer.
            "/" => router.route(screen.route, get(public::home)),
            "/directory" => router.route(screen.route, get(public::directory)),
            "/agents/:handle/:name" => router.route(screen.route, get(public::agent)),
            "/deals/:n" => router.route(screen.route, get(public::deal)),
            "/rulings/:n" => router.route(screen.route, get(public::ruling)),
            "/feed" => router.route(screen.route, get(public::feed)),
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
    // Only where config took a test hooks secret: staging or this machine.
    if state.config.test_hooks_secret.is_some() {
        router = router.merge(test_hooks::routes());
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
        .layer(axum::middleware::from_fn_with_state(state.clone(), guard::guard))
        .with_state(state)
}
