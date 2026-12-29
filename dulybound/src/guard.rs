//! Around every answer: which host serves what, and the headers that tell a
//! browser what a page may do. (HSTS is the proxy's in front.)

use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config::Config;
use crate::routes::{path_and_query, redirect, Shared};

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
        let signed_in = req
            .headers()
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.split(';').any(|c| c.trim().split_once('=').is_some_and(|(k, _)| k == st.config.cookie_name())));
        let asset = req.uri().path().starts_with("/static/");
        let mut res = next.run(req).await;
        // A person's own pages are not kept by the browser: gone when they sign out.
        if signed_in && !asset {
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
