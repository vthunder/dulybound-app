//! Around every answer: which host serves what, and the headers that tell a
//! browser what a page may do. (HSTS is the proxy's in front.)

use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config::Config;
use crate::error::{ApiError, AppError};
use crate::routes::{path_and_query, redirect, AppState, Shared};

/// What the handle domain's host serves: the identity provider, and what its
/// one page loads. The site's pages, and anything a session does, are the
/// site's.
fn on_handle_host(path: &str) -> bool {
    matches!(path, "/.well-known/browserid" | "/.well-known/browserid-status" | "/device_cert" | "/access/mint" | "/device-authorize" | "/device-authorize/ticket" | "/healthz")
        || path.starts_with("/static/")
}

/// Scripts are this server's files and the broker's include.js; nothing else
/// runs, and no page is shown inside another. (No `form-action`: Allow on the
/// connect page is answered with a redirect to the app that asked, which it
/// would stop.) The templates have inline styles.
fn policy(config: &Config) -> String {
    let broker = config.broker_origin();
    format!(
        "default-src 'none'; script-src 'self' {broker}; connect-src 'self' {broker}; frame-src {broker}; \
         style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; \
         img-src 'self' data:; base-uri 'none'; object-src 'none'; frame-ancestors 'none'"
    )
}

/// The calls that cost this server a look at the index, or a presentation to
/// verify, before it knows who calls: how often each address may make them.
/// Nobody else's calls count against a person who is signed in. (`/internal/`
/// has its secret; the calls not named here have limits of their own.)
fn within_limits(st: &AppState, req: &Request, session: Option<&str>) -> bool {
    let caps = &st.config.caps;
    let path = req.uri().path();
    let (call, most) = match path {
        "/api/directory" => ("directory", caps.directory_per_minute),
        _ if path.starts_with("/agents/") && path.ends_with("/listing.json") => ("directory", caps.directory_per_minute),
        "/session/from-presentation" | "/device-authorize/ticket" => ("sign-in", caps.sign_ins_per_minute),
        "/api/listing/get" | "/api/listing/set" | "/api/deals/share" | "/api/deals/sharing" => ("agent-call", caps.agent_calls_per_minute),
        "/" | "/directory" | "/feed" | "/adjudicators" => ("page", caps.pages_per_minute),
        _ if ["/agents/", "/deals/", "/rulings/"].iter().any(|p| path.starts_with(p)) => ("page", caps.pages_per_minute),
        _ => return true,
    };
    // A session there is, not a cookie anybody can make up.
    if call == "page" && session.is_some_and(|id| matches!(st.store.session(id), Ok(Some(_)))) {
        return true;
    }
    crate::connect::limited(st, req.headers(), call, u32::try_from(most).unwrap_or(u32::MAX)).is_ok()
}

pub async fn guard(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default().to_lowercase();
    let handles = &st.config.handle_domain;
    let apart = st.config.handle_origin() != st.config.origin;
    let mut res = if apart && host == *handles && !on_handle_host(req.uri().path()) {
        match *req.method() {
            Method::GET | Method::HEAD => redirect(&format!("{}{}", st.config.origin, path_and_query(req.uri()))),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    } else {
        let session = req
            .headers()
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|v| v.split(';').find_map(|c| c.trim().split_once('=').filter(|(k, _)| *k == st.config.cookie_name())))
            .map(|(_, v)| v.to_string());
        let asset = req.uri().path().starts_with("/static/");
        let mut res = if within_limits(&st, &req, session.as_deref()) {
            next.run(req).await
        } else if ["/api/", "/session/", "/device-authorize/"].iter().any(|p| req.uri().path().starts_with(p)) {
            ApiError(AppError::TooManyRequests).into_response()
        } else {
            AppError::TooManyRequests.into_response()
        };
        // A person's own pages are not kept by the browser: gone when they sign out.
        if session.is_some() && !asset {
            res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        res
    };
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&policy(&st.config)) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // `same-origin`: the sandbox switch goes back to the page it was on.
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    res
}
