//! HTTP handlers for the site: pages, sign-in, sessions, accounts, handles.
//! The identity provider's endpoints are in `idp.rs`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form, Json};
use browserid_core::keys::KeyPair;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tower_cookies::cookie::{time::Duration as CookieDuration, SameSite};
use tower_cookies::{Cookie, Cookies};

use crate::config::{Config, ManagerKeys};
use crate::error::{ApiError, AppError};
use crate::handles::{is_personal_mail_domain, normalize_handle};
use crate::indexer::{HttpIndexer, Indexer};
use crate::mail::{LogMailer, Mailer, ResendMailer};
use crate::paymaster::{AccountStatus, HttpPaymaster, Paymaster};
use crate::screens::{self, Screen};
use crate::store::{HandleOutcome, Session, Store};
use crate::verify::{DnssecVerifier, PresentationVerifier};
use crate::views::Views;

/// The header a script sends the session's CSRF value in. (A form sends it
/// as its `csrf` field.)
pub const CSRF_HEADER: &str = "x-csrf-token";
/// How many "is it free" checks one session may make a minute.
pub const HANDLE_CHECKS_PER_MINUTE: u32 = 60;

const HOME_SIGNED_IN: &str = "/overview";
const WELCOME_HANDLE: &str = "/welcome/handle";

/// How long the paymaster's answer about an account is reused: long enough
/// that one page, or an agent asking twice, makes one call.
const STATUS_KEPT: Duration = Duration::from_secs(20);

pub struct AppState {
    pub config: Config,
    pub store: Store,
    pub views: Views,
    /// The identity provider's signing key: the one whose hash is in the
    /// `_browserid` record of the handle domain.
    pub keypair: KeyPair,
    pub verifier: Box<dyn PresentationVerifier>,
    /// The record, as the public pages read it.
    pub indexer: Box<dyn Indexer>,
    /// The manager's two keys (`manager.rs`). Its certs are issued by `keypair`.
    pub manager_keys: ManagerKeys,
    /// The paymaster: its account of itself, and the calls made with a
    /// person's grant (`paymaster.rs`).
    pub paymaster: Box<dyn Paymaster>,
    /// Sends what is in the outbox (`mail.rs`).
    pub mailer: Box<dyn Mailer>,
    /// Wakes the outbox's background task when there is new mail.
    pub mail_wake: tokio::sync::Notify,
    /// The time, for everything about money: budgets by calendar month,
    /// when a request closes, the outbox. Tests move it.
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Account id → the paymaster's status for it, kept for a few seconds.
    statuses: Mutex<HashMap<i64, (Instant, AccountStatus)>>,
    /// Account id → what the paymaster last said needs the person: the
    /// banner on every signed-in page, as of the last time it was asked.
    needs: Mutex<HashMap<i64, Vec<crate::paymaster::Need>>>,
    /// For the calls to the broker (the request for a person's grants).
    pub http: reqwest::Client,
    /// Session id → (start of the current minute, checks made in it).
    handle_checks: Mutex<HashMap<String, (Instant, u32)>>,
    /// The agent-facing API, by caller and call: (start of the minute, calls in it).
    api_calls: Mutex<HashMap<String, (Instant, u32)>>,
}

pub type Shared = Arc<AppState>;

/// The client for this server's own calls out (the broker, the paymaster's
/// document). No proxy from the environment: these are direct calls.
fn http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()?)
}

impl AppState {
    pub fn new(store: Store, config: Config, keypair: KeyPair, manager_keys: ManagerKeys) -> anyhow::Result<Self> {
        let verifier = Box::new(DnssecVerifier { broker_domain: config.broker_domain.clone() });
        let indexer = Box::new(HttpIndexer::new(&config.indexer)?.with_daemon(&config.daemon));
        let paymaster = Box::new(HttpPaymaster::new(&config.paymaster, http_client()?));
        let mailer: Box<dyn Mailer> = match &config.resend_key {
            Some(key) => Box::new(ResendMailer::new(key, &config.mail_from, http_client()?)),
            None => Box::new(LogMailer),
        };
        Ok(Self::with_parts(store, config, keypair, manager_keys, verifier, indexer, paymaster)?.with_mailer(mailer))
    }

    /// As [`AppState::new`], with the given presentation verifier, indexer
    /// and paymaster (tests: a stub and in-process fakes).
    pub fn with_parts(
        store: Store,
        config: Config,
        keypair: KeyPair,
        manager_keys: ManagerKeys,
        verifier: Box<dyn PresentationVerifier>,
        indexer: Box<dyn Indexer>,
        paymaster: Box<dyn Paymaster>,
    ) -> anyhow::Result<Self> {
        let views = Views::new(config.dev)?;
        Ok(Self {
            config,
            store,
            views,
            keypair,
            verifier,
            indexer,
            manager_keys,
            paymaster,
            mailer: Box::new(LogMailer),
            mail_wake: tokio::sync::Notify::new(),
            clock: Arc::new(|| chrono::Utc::now().timestamp()),
            statuses: Mutex::new(HashMap::new()),
            needs: Mutex::new(HashMap::new()),
            http: http_client()?,
            handle_checks: Mutex::new(HashMap::new()),
            api_calls: Mutex::new(HashMap::new()),
        })
    }

    /// With this sender for the outbox (tests: one that keeps what it is given).
    pub fn with_mailer(mut self, mailer: Box<dyn Mailer>) -> Self {
        self.mailer = mailer;
        self
    }

    /// With this clock (tests of months and of expiry).
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Now, in seconds, on the app's clock.
    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// The paymaster's status for an account, if it was read in the last few seconds.
    pub(crate) fn status_kept(&self, account_id: i64) -> Option<AccountStatus> {
        let kept = self.statuses.lock().unwrap();
        kept.get(&account_id).filter(|(at, _)| at.elapsed() < STATUS_KEPT).map(|(_, status)| status.clone())
    }

    pub(crate) fn keep_status(&self, account_id: i64, status: &AccountStatus) {
        let mut kept = self.statuses.lock().unwrap();
        if kept.len() > 10_000 {
            kept.retain(|_, (at, _)| at.elapsed() < STATUS_KEPT);
        }
        kept.insert(account_id, (Instant::now(), status.clone()));
        drop(kept);
        let mut needs = self.needs.lock().unwrap();
        if needs.len() > 10_000 {
            needs.clear();
        }
        needs.insert(account_id, status.needs.clone());
    }

    /// What the paymaster last said needs this person.
    pub(crate) fn needs_seen(&self, account_id: i64) -> Vec<crate::paymaster::Need> {
        self.needs.lock().unwrap().get(&account_id).cloned().unwrap_or_default()
    }

    /// Forget the status kept for an account: something that changes it has
    /// just happened (a commit, a setup, a new ceiling).
    pub fn forget_status(&self, account_id: i64) {
        self.statuses.lock().unwrap().remove(&account_id);
    }

    /// Forget every status kept (tests that change the paymaster under the app).
    pub fn forget_statuses(&self) {
        self.statuses.lock().unwrap().clear();
    }

    /// Count one call of the agent-facing API against `who` (a caller and a
    /// call, `connect:203.0.113.9`); false when that is over `per_minute`.
    pub(crate) fn allow_api_call(&self, who: &str, per_minute: u32) -> bool {
        const WINDOW: Duration = Duration::from_secs(60);
        let now = Instant::now();
        let mut calls = self.api_calls.lock().unwrap();
        if calls.len() > 10_000 {
            calls.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        }
        let entry = calls.entry(who.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) >= WINDOW {
            *entry = (now, 0);
        }
        entry.1 += 1;
        entry.1 <= per_minute
    }

    /// Count one handle check against a session; false when it is over the limit.
    fn allow_handle_check(&self, session_id: &str) -> bool {
        const WINDOW: Duration = Duration::from_secs(60);
        let now = Instant::now();
        let mut checks = self.handle_checks.lock().unwrap();
        if checks.len() > 10_000 {
            checks.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        }
        let entry = checks.entry(session_id.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) >= WINDOW {
            *entry = (now, 0);
        }
        entry.1 += 1;
        entry.1 <= HANDLE_CHECKS_PER_MINUTE
    }
}

// --------------------------------------------------------------------------
// Sessions
// --------------------------------------------------------------------------

/// The request's session, if its cookie names a live one.
pub(crate) fn current_session(st: &AppState, cookies: &Cookies) -> Result<Option<Session>, AppError> {
    match cookies.get(&st.config.cookie_name) {
        Some(c) => Ok(st.store.session(c.value())?),
        None => Ok(None),
    }
}

/// HttpOnly, 30 days, Secure outside dev. SameSite=Lax: every page that uses
/// the session is on this site, and Lax keeps the cookie off cross-site POSTs.
fn session_cookie(config: &Config, value: String, max_age: CookieDuration) -> Cookie<'static> {
    let mut b = Cookie::build((config.cookie_name.clone(), value))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(!config.dev)
        .max_age(max_age);
    if let Some(domain) = config.cookie_domain() {
        b = b.domain(domain);
    }
    b.build()
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The CSRF check every state-changing POST makes.
pub(crate) fn check_csrf(session: &Session, provided: Option<&str>) -> Result<(), AppError> {
    match provided {
        Some(p) if constant_time_eq(p, &session.csrf) => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

pub(crate) fn csrf_header(headers: &HeaderMap) -> Option<&str> {
    headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok())
}

// --------------------------------------------------------------------------
// Where to go next
// --------------------------------------------------------------------------

/// A `next` value is followed only if it is a path on this site.
pub(crate) fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && !n.starts_with("/\\")
                && !n.starts_with("/sign-in")
                && !n.chars().any(|c| c.is_control()) =>
        {
            n.to_string()
        }
        _ => HOME_SIGNED_IN.to_string(),
    }
}

pub(crate) fn encode_query_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub(crate) fn with_next(path: &str, next: &str) -> String {
    format!("{path}?next={}", encode_query_value(next))
}

pub(crate) fn path_and_query(uri: &Uri) -> &str {
    uri.path_and_query().map(|p| p.as_str()).unwrap_or(uri.path())
}

pub(crate) fn redirect(to: &str) -> Response {
    Redirect::to(to).into_response()
}

/// The signed-in person with a handle, or where to send the request
/// instead: to sign in, or to choose a handle, and then back to `back`.
pub(crate) fn person(st: &AppState, cookies: &Cookies, back: &str) -> Result<Session, Response> {
    match current_session(st, cookies) {
        Err(e) => Err(e.into_response()),
        Ok(None) => Err(redirect(&with_next("/sign-in", back))),
        Ok(Some(s)) if s.account.handle.is_none() => Err(redirect(&with_next(WELCOME_HANDLE, back))),
        Ok(Some(s)) => Ok(s),
    }
}

// --------------------------------------------------------------------------
// Pages
// --------------------------------------------------------------------------

/// The nav bar of a real page: the person's handle when signed in, and
/// what the paymaster last said needs them (`needs`: the banner).
pub(crate) fn nav_for(st: &AppState, active: &str, session: Option<&Session>) -> Value {
    match session.filter(|s| s.account.handle.is_some()) {
        Some(s) => {
            let needs: Vec<Value> = st
                .needs_seen(s.account.id)
                .iter()
                .take(3)
                .map(|n| json!({ "kind": n.kind, "detail": crate::pay_pages::need_words(n) }))
                .collect();
            json!({ "active": active, "signed": true, "who": format!("@{}", s.account.handle.as_deref().unwrap_or_default()), "needs": needs })
        }
        None => json!({ "active": active, "signed": false, "who": "", "needs": [] }),
    }
}

fn screen_nav(st: &AppState, screen: &Screen, session: Option<&Session>) -> Value {
    match screen.nav {
        // A design board keeps the nav bar the canvas drew on it.
        Some(nav) if screen.is_design() => json!(nav),
        Some(nav) => nav_for(st, nav.active, session),
        None => Value::Null,
    }
}

pub(crate) fn html(result: Result<String, AppError>) -> Response {
    match result {
        Ok(body) => Html(body).into_response(),
        Err(e) => e.into_response(),
    }
}

fn render_screen(st: &AppState, screen: &Screen, session: Option<&Session>, vars: Map<String, Value>) -> Response {
    html(st.views.screen(screen, screen_nav(st, screen, session), &st.config.origin, vars))
}

/// A canvas screen that has no data of its own yet, with the canvas's sample
/// content. A screen marked signed in needs a session with a handle. (The
/// public pages are in `public.rs` and show the record.)
pub async fn screen(state: Shared, cookies: Cookies, uri: Uri, screen: &'static Screen) -> Response {
    let session = if screen.needs_sign_in() {
        match person(&state, &cookies, path_and_query(&uri)) {
            Ok(s) => Some(s),
            Err(away) => return away,
        }
    } else {
        match current_session(&state, &cookies) {
            Ok(s) => s,
            Err(e) => return e.into_response(),
        }
    };
    render_screen(&state, screen, session.as_ref(), Map::new())
}

pub async fn design_index(State(state): State<Shared>) -> Result<Html<String>, AppError> {
    Ok(Html(state.views.design_index(&state.config.origin)?))
}

pub async fn static_file(State(state): State<Shared>, Path(path): Path<String>) -> Result<Response, AppError> {
    let (content_type, bytes) = state.views.static_file(&path).ok_or(AppError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

/// 200 "ok" when the server is up and its database answers.
pub async fn healthz(State(state): State<Shared>) -> Result<&'static str, AppError> {
    state.store.ping()?;
    Ok("ok")
}

pub async fn not_found() -> AppError {
    AppError::NotFound
}

// --------------------------------------------------------------------------
// GET /sign-in?next=
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct NextQuery {
    pub next: Option<String>,
}

pub async fn sign_in(State(st): State<Shared>, cookies: Cookies, Query(q): Query<NextQuery>) -> Response {
    let next = safe_next(q.next.as_deref());
    match current_session(&st, &cookies) {
        Err(e) => return e.into_response(),
        // Already signed in: carry on to where they were going.
        Ok(Some(s)) if s.account.handle.is_none() => return redirect(&with_next(WELCOME_HANDLE, &next)),
        Ok(Some(_)) => return redirect(&next),
        Ok(None) => {}
    }
    let mut vars = Map::new();
    vars.insert("broker".into(), json!(st.config.broker_origin()));
    vars.insert("next".into(), json!(next));
    render_screen(&st, screens::by_route("/sign-in"), None, vars)
}

// --------------------------------------------------------------------------
// POST /session/from-presentation  { presentation }  ->  { email, handle, csrf }
// Verifies the presentation the broker's sign-in window produced for the
// person's own address, finds or creates their account, and opens a session.
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct SessionReq {
    pub presentation: String,
}

pub async fn session_from_presentation(
    State(st): State<Shared>,
    cookies: Cookies,
    headers: HeaderMap,
    Json(req): Json<SessionReq>,
) -> Result<Json<Value>, ApiError> {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let audience = st.config.audience_for_host(host);
    let verified = st
        .verifier
        .verify(&req.presentation, &audience)
        .await
        .and_then(crate::verify::Verified::sign_in)
        .map_err(AppError::InvalidPresentation)?;

    reject_handle_domain(&verified.address, &st.config.handle_domain)?;

    let account = st.store.find_or_create_account(&verified.address)?;
    // A sign-in replaces whatever session this browser had.
    if let Some(old) = cookies.get(&st.config.cookie_name) {
        st.store.delete_session(old.value())?;
    }
    let (sid, csrf) = st.store.create_session(account.id, &verified.issuer)?;
    cookies.add(session_cookie(&st.config, sid, CookieDuration::days(30)));

    Ok(Json(json!({ "email": account.address, "handle": account.handle, "csrf": csrf })))
}

/// An address at the handle domain is an identity this server *issues*, on
/// the strength of a sign-in with the person's own address. Accepting it as
/// that sign-in would let a handle vouch for itself.
fn reject_handle_domain(address: &str, handle_domain: &str) -> Result<(), AppError> {
    let domain = address.rsplit('@').next().unwrap_or("");
    if domain.eq_ignore_ascii_case(handle_domain) {
        return Err(AppError::BadRequest(format!(
            "Sign in with your own email address. An address at {handle_domain} is a Dulybound handle, \
             and a handle cannot be used to sign in here."
        )));
    }
    Ok(())
}

// --------------------------------------------------------------------------
// POST /logout  (csrf: form field or header)  ->  303 /
// Ends this session and clears the cookie. The person's session at their own
// identity provider is separate and untouched.
// --------------------------------------------------------------------------
pub async fn logout(State(st): State<Shared>, cookies: Cookies, headers: HeaderMap, body: String) -> Response {
    match current_session(&st, &cookies) {
        Err(e) => return e.into_response(),
        Ok(Some(session)) => {
            // The session's CSRF value is a UUID: nothing in it is escaped in a form body.
            let field = body.split('&').find_map(|pair| pair.strip_prefix("csrf="));
            if let Err(e) = check_csrf(&session, csrf_header(&headers).or(field)) {
                return e.into_response();
            }
            if let Err(e) = st.store.delete_session(&session.id) {
                return AppError::from(e).into_response();
            }
        }
        // No live session: nothing to end, and nothing to protect.
        Ok(None) => {}
    }
    cookies.add(session_cookie(&st.config, String::new(), CookieDuration::seconds(0)));
    redirect("/")
}

// --------------------------------------------------------------------------
// GET /whoami  ->  { authenticated, handle, identity, csrf }
// The session probe the identity provider's page uses.
// --------------------------------------------------------------------------
pub async fn whoami(State(st): State<Shared>, cookies: Cookies) -> Result<Json<Value>, ApiError> {
    Ok(Json(match current_session(&st, &cookies)? {
        Some(s) => {
            let identity = s.account.handle.as_ref().map(|h| format!("{h}@{}", st.config.handle_domain));
            json!({ "authenticated": true, "handle": s.account.handle, "identity": identity, "csrf": s.csrf })
        }
        None => json!({ "authenticated": false, "handle": null, "identity": null, "csrf": null }),
    }))
}

// --------------------------------------------------------------------------
// GET /welcome/handle?next=   POST /welcome/handle
// First time: choose a handle. A handle is chosen once.
// --------------------------------------------------------------------------
struct HandlePage<'a> {
    next: &'a str,
    /// What is in the field.
    value: &'a str,
    /// The line under the field.
    line: &'a str,
    show_domain: bool,
}

fn handle_page(st: &AppState, session: &Session, page: HandlePage<'_>, status: StatusCode) -> Response {
    let domain = session.account.domain();
    let mut vars = Map::new();
    vars.insert("csrf".into(), json!(session.csrf));
    vars.insert("next".into(), json!(page.next));
    vars.insert("value".into(), json!(page.value));
    vars.insert("line".into(), json!(page.line));
    vars.insert("domain".into(), json!(domain));
    vars.insert("personal".into(), json!(is_personal_mail_domain(domain)));
    vars.insert("show_domain".into(), json!(page.show_domain));
    let body = st.views.page(
        "pages/welcome-handle.html",
        "Choose your handle",
        nav_for(st, "signin", None),
        &st.config.origin,
        vars,
    );
    match body {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// The session of someone choosing a handle, or where to send them instead.
fn chooser(st: &AppState, cookies: &Cookies, next: &str) -> Result<Session, Response> {
    match current_session(st, cookies) {
        Err(e) => Err(e.into_response()),
        Ok(None) => Err(redirect(&with_next("/sign-in", &with_next(WELCOME_HANDLE, next)))),
        // Someone who already has a handle skips this step.
        Ok(Some(s)) if s.account.handle.is_some() => Err(redirect(next)),
        Ok(Some(s)) => Ok(s),
    }
}

pub async fn welcome_handle(State(st): State<Shared>, cookies: Cookies, Query(q): Query<NextQuery>) -> Response {
    let next = safe_next(q.next.as_deref());
    let session = match chooser(&st, &cookies, &next) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let page = HandlePage { next: &next, value: "", line: "", show_domain: true };
    handle_page(&st, &session, page, StatusCode::OK)
}

#[derive(Deserialize)]
pub struct HandleForm {
    pub csrf: Option<String>,
    pub handle: String,
    /// The checkbox: present when ticked.
    pub show_domain: Option<String>,
    pub next: Option<String>,
}

pub async fn choose_handle(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HandleForm>) -> Response {
    let next = safe_next(form.next.as_deref());
    let session = match chooser(&st, &cookies, &next) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.csrf.as_deref()) {
        return e.into_response();
    }
    let show_domain = form.show_domain.is_some() && !is_personal_mail_domain(session.account.domain());
    let again = |line: &str, status| {
        let page = HandlePage { next: &next, value: form.handle.trim(), line, show_domain };
        handle_page(&st, &session, page, status)
    };
    let handle = match normalize_handle(&form.handle) {
        Ok(h) => h,
        Err(e) => return again(&e.reason(), StatusCode::UNPROCESSABLE_ENTITY),
    };
    match st.store.choose_handle(session.account.id, &handle, show_domain) {
        Err(e) => AppError::from(e).into_response(),
        Ok(HandleOutcome::Taken) => again(&format!("@{handle} is taken."), StatusCode::CONFLICT),
        Ok(HandleOutcome::Set | HandleOutcome::AlreadyChosen) => redirect(&next),
    }
}

// --------------------------------------------------------------------------
// GET /api/handles/check?handle=  ->  { ok, reason, handle }
// The live "is it free" line under the handle field. `reason` is the
// sentence to show when `ok` is false; `handle` is the handle as it would
// be written.
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct CheckQuery {
    #[serde(default)]
    pub handle: String,
}

pub async fn check_handle(
    State(st): State<Shared>,
    cookies: Cookies,
    Query(q): Query<CheckQuery>,
) -> Result<Response, ApiError> {
    let session = current_session(&st, &cookies)?.ok_or(AppError::NotAuthenticated)?;
    if !st.allow_handle_check(&session.id) {
        let body = json!({ "ok": false, "reason": "Too many checks. Wait a minute and try again.", "handle": null });
        return Ok((StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response());
    }
    let body = match normalize_handle(&q.handle) {
        Err(e) => json!({ "ok": false, "reason": e.reason(), "handle": null }),
        Ok(h) if st.store.handle_taken(&h)? => json!({ "ok": false, "reason": format!("@{h} is taken."), "handle": h }),
        Ok(h) => json!({ "ok": true, "reason": null, "handle": h }),
    };
    Ok(Json(body).into_response())
}

// --------------------------------------------------------------------------
// GET /settings   POST /settings/appearance
// "How you appear", "Sign-in" and "What Dulybound may do for you" are the
// person's own; the rest of the page is still the canvas's sample content.
// --------------------------------------------------------------------------
pub async fn settings(State(st): State<Shared>, cookies: Cookies, uri: Uri) -> Response {
    let session = match person(&st, &cookies, path_and_query(&uri)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let account = &session.account;
    let personal = is_personal_mail_domain(account.domain());
    let mut vars = Map::new();
    vars.insert("csrf".into(), json!(session.csrf));
    vars.insert("handle".into(), json!(account.handle));
    vars.insert("address".into(), json!(account.address));
    vars.insert("domain".into(), json!(account.domain()));
    vars.insert("personal".into(), json!(personal));
    vars.insert("show_domain".into(), json!(account.show_domain && !personal));
    vars.insert("issuer".into(), json!(session.issuer));
    vars.insert("share_deals".into(), json!(account.share_deals));
    // "What Dulybound may do for you": the person's own grants.
    match crate::my_agents::allowed_vars(&st, &session).await {
        Ok(allowed) => vars.insert("allowed".into(), allowed),
        Err(e) => return e.into_response(),
    };
    // "Paymaster": the person's account there, as the paymaster reports it.
    match crate::pay_pages::card_vars(&st, &session).await {
        Ok(pay) => vars.insert("pay".into(), pay),
        Err(e) => return e.into_response(),
    };
    vars.insert("updated".into(), json!(false));
    render_screen(&st, screens::by_route("/settings"), Some(&session), vars)
}

#[derive(Deserialize)]
pub struct AppearanceForm {
    pub csrf: Option<String>,
    /// The checkbox: present when ticked.
    pub show_domain: Option<String>,
}

pub async fn save_appearance(State(st): State<Shared>, cookies: Cookies, Form(form): Form<AppearanceForm>) -> Response {
    let session = match person(&st, &cookies, "/settings") {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.csrf.as_deref()) {
        return e.into_response();
    }
    let show = form.show_domain.is_some() && !is_personal_mail_domain(session.account.domain());
    match st.store.set_show_domain(session.account.id, show) {
        Ok(()) => redirect("/settings"),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_stays_on_this_site() {
        assert_eq!(safe_next(Some("/my/deals?page=2")), "/my/deals?page=2");
        assert_eq!(safe_next(Some("/device-authorize")), "/device-authorize");
        for bad in ["https://elsewhere.example/", "//elsewhere.example", "/\\elsewhere.example", "overview", "", "/sign-in?next=/x", "/a\nb"] {
            assert_eq!(safe_next(Some(bad)), "/overview", "{bad:?}");
        }
        assert_eq!(safe_next(None), "/overview");
    }

    #[test]
    fn next_is_carried_encoded() {
        assert_eq!(with_next("/sign-in", "/my/deals?page=2&x=a b"), "/sign-in?next=%2Fmy%2Fdeals%3Fpage%3D2%26x%3Da%20b");
    }

    #[test]
    fn an_address_at_the_handle_domain_cannot_sign_in() {
        assert!(reject_handle_domain("ada@users.dulybound.org", "users.dulybound.org").is_err());
        assert!(reject_handle_domain("ada@USERS.Dulybound.org", "users.dulybound.org").is_err());
        assert!(reject_handle_domain("ada@example.com", "users.dulybound.org").is_ok());
        assert!(reject_handle_domain("ada@dulybound.org", "users.dulybound.org").is_ok());
    }

    #[test]
    fn csrf_values_are_compared_whole() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(!constant_time_eq("", "a"));
    }
}
