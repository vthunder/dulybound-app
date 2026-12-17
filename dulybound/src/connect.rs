//! Connecting an agent, and the two things a person allows Dulybound.
//!
//! For agents (JSON, no session; the agent proves itself with its own key):
//!
//!   * `POST /api/connect`: ask to be connected → a link and a short code.
//!   * `POST /api/connect/poll`: what became of the link → the credentials.
//!   * `POST /api/agents/credentials`: fresh 24-hour agent records.
//!
//! For the person, at `/connect/:code`: sign in, choose a handle if they
//! have none, allow Dulybound (the lead-in and the trip to the wallet) if
//! they have not, then the request: check the code, set the limits, allow.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::{Form, Json};
use browserid_core::PublicKey;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::{ApiError, AppError};
use crate::idp::agent_device_cert;
use crate::limits;
use crate::manager::{self, Polled, Refused, Standing, DEFAULT_CEILING_CENTS};
use crate::record;
use crate::routes::{
    check_csrf, csrf_header, current_session, html, nav_for, person, redirect, safe_next, with_next,
    AppState, Shared,
};
use crate::store::{Agent, ConnectLink, NewAgent, Session, AGENT_CONNECTED, AGENT_CUT_OFF, AGENT_REMOVED};

/// A link to connect an agent works for this long, and once.
pub const LINK_TTL_SECS: i64 = 15 * 60;
/// How often an agent should ask what became of its link, in seconds.
const POLL_INTERVAL_SECS: i64 = 3;

/// Calls a minute, per caller.
const CONNECTS_PER_MINUTE: u32 = 10;
const POLLS_PER_MINUTE: u32 = 120;
const CREDENTIALS_PER_MINUTE: u32 = 60;

const TITLE: &str = "Connect an agent";

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

// --------------------------------------------------------------------------
// Names and codes
// --------------------------------------------------------------------------

/// The name inside an agent's identity, from the name as written: lowercase,
/// spaces as hyphens, then the rule of a handle (`a-z 0-9 . _ -`, 1 to 31,
/// starting with a letter or digit).
pub fn agent_name(display: &str) -> Result<String, String> {
    let name: String = display.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join("-");
    let ok = (1..=crate::handles::MAX_HANDLE_LEN).contains(&name.len())
        && name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    match ok {
        true => Ok(name),
        false => Err("A name has 1 to 31 letters, digits, dots, hyphens and underscores, and starts with a letter or a digit.".into()),
    }
}

/// `7Q4-M2K`: six characters without the ones that are easy to misread.
fn new_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let random = uuid::Uuid::new_v4();
    let s: Vec<char> = random.as_bytes()[..6].iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect();
    format!("{}-{}", s[..3].iter().collect::<String>(), s[3..].iter().collect::<String>())
}

/// A code as typed or linked: upper case.
fn normal_code(code: &str) -> String {
    code.trim().to_uppercase()
}

/// Who is calling the agent API: the first address the proxy in front of
/// this server reports. Without one (a direct call) all callers share a count.
fn caller(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|ip| ip.trim().to_string())
        .filter(|ip| !ip.is_empty())
        .unwrap_or_else(|| "direct".to_string())
}

pub(crate) fn limited(st: &AppState, headers: &HeaderMap, call: &str, per_minute: u32) -> Result<(), ApiError> {
    match st.allow_api_call(&format!("{call}:{}", caller(headers)), per_minute) {
        true => Ok(()),
        false => Err(AppError::TooManyRequests.into()),
    }
}

fn poll_url(st: &AppState) -> String {
    format!("{}/api/connect/poll", st.config.origin)
}

fn credentials_url(st: &AppState) -> String {
    format!("{}/api/agents/credentials", st.config.origin)
}

// --------------------------------------------------------------------------
// POST /api/connect  { name, kind, wants, public_key, label? }
//   -> { link, code, expires_at, expires_in, poll, interval }
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct ConnectReq {
    /// The name the agent would like on Dulybound ("Scout"). The person may change it.
    pub name: String,
    /// `hiring` or `selling`.
    pub kind: String,
    /// The limits it asks for (`limits.rs`).
    #[serde(default)]
    pub wants: Value,
    /// The agent's own key, typed (`<algorithm>:<base64url>`). Its identity
    /// is issued to this key, and its later calls are signed with it.
    pub public_key: String,
    /// Who is asking, in the agent's words ("Claude Code on Dan's MacBook").
    #[serde(default)]
    pub label: Option<String>,
}

pub async fn api_connect(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<ConnectReq>,
) -> Result<Json<Value>, ApiError> {
    limited(&st, &headers, "connect", CONNECTS_PER_MINUTE)?;
    let bad = |m: String| ApiError(AppError::BadRequest(m));
    if !limits::kind_ok(&req.kind) {
        return Err(bad("kind is hiring or selling".into()));
    }
    PublicKey::parse(&req.public_key).map_err(|e| bad(format!("public_key: {e}")))?;
    let name = req.name.trim();
    agent_name(name).map_err(bad)?;
    let label = req.label.as_deref().map(str::trim).filter(|l| !l.is_empty()).unwrap_or(name);
    if label.chars().count() > 80 || label.chars().any(char::is_control) {
        return Err(bad("label has at most 80 characters".into()));
    }
    let wants = limits::from_wants(&req.kind, &req.wants).map_err(bad)?;

    for _ in 0..8 {
        let code = new_code();
        if st.store.create_connect_link(&code, label, name, &req.kind, &wants, &req.public_key, LINK_TTL_SECS)? {
            return Ok(Json(json!({
                "link": format!("{}/connect/{code}", st.config.origin),
                "code": code,
                "expires_at": now() + LINK_TTL_SECS,
                "expires_in": LINK_TTL_SECS,
                "poll": poll_url(&st),
                "interval": POLL_INTERVAL_SECS,
            })));
        }
    }
    Err(AppError::Internal("no free connect code".into()).into())
}

// --------------------------------------------------------------------------
// POST /api/connect/poll  { code, proof }
//   -> { status: pending | declined | expired }
//    | { status: done, …credentials }
// `proof`: a request proof (proof.rs) by the agent's key for this address,
// covering the code.
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct PollReq {
    pub code: String,
    pub proof: String,
}

pub async fn api_poll(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<PollReq>) -> Result<Response, ApiError> {
    limited(&st, &headers, "poll", POLLS_PER_MINUTE)?;
    let link = st.store.connect_link(&normal_code(&req.code))?.ok_or(AppError::NotFound)?;
    let key = PublicKey::parse(&link.public_key).map_err(|e| AppError::Internal(format!("stored key: {e}")))?;
    if let Err(detail) = crate::proof::verify(&req.proof, &key, "POST", &poll_url(&st), &req.code) {
        tracing::info!("connect poll refused: {detail}");
        return Err(AppError::Forbidden.into());
    }
    let status = |s: &str| Ok(Json(json!({ "status": s })).into_response());
    match link.state.as_str() {
        "open" if link.expired(now()) => status("expired"),
        "open" => status("pending"),
        "used" => {
            let agent = link.agent_id.map(|id| st.store.agent(id)).transpose()?.flatten();
            let agent = agent.ok_or_else(|| AppError::Internal("a used link without its agent".into()))?;
            match credentials(&st, &agent).await? {
                Ok(mut body) => {
                    body["status"] = json!("done");
                    Ok(Json(body).into_response())
                }
                Err(refusal) => Ok(refusal.into_response()),
            }
        }
        // The person declined, or said the codes differ.
        _ => status("declined"),
    }
}

// --------------------------------------------------------------------------
// POST /api/agents/credentials  { identity }   with a `Proof` header
//   -> { identity, owner, manager, idp, access_mint, device_cert, holder,
//        grants: [{ audience, bundle, expires_at }],
//        sign_in: { audience, grant, expires_at }, limits, paused, refresh }
// `sign_in` is the agent's own sign-in here (`manager::sign_in_grant`), for
// the calls about money.
// Fresh agent records, for an agent whose 24-hour ones are running out.
// The proof is by the agent's key, for this address, covering the body.
// --------------------------------------------------------------------------
pub async fn api_credentials(State(st): State<Shared>, headers: HeaderMap, body: String) -> Result<Response, ApiError> {
    limited(&st, &headers, "credentials", CREDENTIALS_PER_MINUTE)?;
    let req: Value = serde_json::from_str(&body).map_err(|_| AppError::BadRequest("the body is JSON: { identity }".into()))?;
    let identity = req["identity"].as_str().ok_or_else(|| AppError::BadRequest("identity is missing".into()))?;
    let agent = st.store.agent_by_identity(identity)?.ok_or(AppError::NotFound)?;
    let key = PublicKey::parse(&agent.public_key).map_err(|e| AppError::Internal(format!("stored key: {e}")))?;
    let proof = headers.get("proof").and_then(|v| v.to_str().ok()).unwrap_or_default();
    if let Err(detail) = crate::proof::verify(proof, &key, "POST", &credentials_url(&st), &body) {
        tracing::info!(agent = %agent.identity, "credentials refused: {detail}");
        return Err(AppError::Forbidden.into());
    }
    Ok(match credentials(&st, &agent).await? {
        Ok(body) => Json(body).into_response(),
        Err(refusal) => refusal.into_response(),
    })
}

/// Why an agent gets no credentials. `reason` is for the agent's code,
/// `error` for whoever reads its log.
pub struct NoCredentials {
    reason: &'static str,
    error: &'static str,
}

impl IntoResponse for NoCredentials {
    fn into_response(self) -> Response {
        (StatusCode::FORBIDDEN, Json(json!({ "error": self.error, "reason": self.reason }))).into_response()
    }
}

const PAUSED: NoCredentials = NoCredentials { reason: "paused", error: "This agent is paused by its owner." };
const CUT_OFF: NoCredentials = NoCredentials { reason: "cut_off", error: "This agent has been cut off. It cannot be resumed." };
const REMOVED: NoCredentials = NoCredentials { reason: "removed", error: "This agent has been removed by its owner." };
const NOT_ALLOWED: NoCredentials =
    NoCredentials { reason: "not_allowed", error: "The owner has not allowed Dulybound to manage agents, or has withdrawn it." };

/// An agent's credentials: its device cert, and per audience the five
/// objects it passes to `add_managed_grant`. Refused for an agent that is
/// paused, cut off or removed, and when Dulybound may not manage agents for
/// its owner. Before signing, the registration is asked for again at the
/// owner's registry: that is where Dulybound learns that the owner cut the
/// agent off, or withdrew the grant, at their identity provider.
pub(crate) async fn credentials(st: &AppState, agent: &Agent) -> Result<Result<Value, NoCredentials>, AppError> {
    match agent.state.as_str() {
        AGENT_CUT_OFF => return Ok(Err(CUT_OFF)),
        AGENT_REMOVED => return Ok(Err(REMOVED)),
        _ if agent.paused => return Ok(Err(PAUSED)),
        _ => {}
    }
    let account = st.store.get_account(agent.account_id)?.ok_or_else(|| AppError::Internal("an agent without an owner".into()))?;
    let handle = account.handle.clone().ok_or_else(|| AppError::Internal("an owner without a handle".into()))?;
    let owner = format!("{handle}@{}", st.config.handle_domain);
    let standing = Standing::load(st, account.id)?;
    if !standing.manages() {
        return Ok(Err(NOT_ALLOWED));
    }
    let mut agent = agent.clone();
    match manager::register(st, &standing, &owner, &agent.identity).await {
        Ok(registration) => {
            if registration.encoded() != agent.registration {
                st.store.set_agent_registration(agent.id, registration.encoded())?;
                agent.registration = registration.encoded().to_string();
            }
        }
        Err(Refused::GrantNotLive) => {
            seen_withdrawn(st, account.id)?;
            return Ok(Err(NOT_ALLOWED));
        }
        Err(Refused::CutOff) => {
            if st.store.set_agent_state(agent.id, AGENT_CUT_OFF)? {
                st.store.add_history(account.id, Some(agent.id), "Cut off", "At your identity provider.", "")?;
            }
            return Ok(Err(CUT_OFF));
        }
        // No answer from the registry is not a refusal: the registration
        // held is still the one verifiers check.
        Err(Refused::Other(detail)) => tracing::warn!(agent = %agent.identity, "the registry could not be asked: {detail}"),
    }
    let (device_cert, holder) = agent_device_cert(
        st,
        &agent.identity,
        &PublicKey::parse(&agent.public_key).map_err(|e| AppError::Internal(format!("stored key: {e}")))?,
    )?;
    let grants: Vec<Value> = manager::bundles(st, &standing, &agent)?
        .into_iter()
        .map(|b| json!({ "audience": b.audience, "bundle": b.bundle, "expires_at": b.expires_at }))
        .collect();
    let (sign_in, sign_in_expires) = manager::sign_in_grant(st, &agent)?;
    let idp = st.config.handle_origin();
    Ok(Ok(json!({
        "identity": agent.identity,
        "owner": owner,
        "manager": st.config.manager_identity,
        "idp": idp,
        "access_mint": format!("{idp}/access/mint"),
        "device_cert": device_cert,
        "holder": holder,
        "grants": grants,
        "sign_in": { "audience": st.config.origin, "grant": sign_in, "expires_at": sign_in_expires },
        "kind": agent.kind,
        "limits": limit_strings(&agent.kind, &agent.limits),
        // Whether the owner lets this agent send Dulybound what the record
        // does not show about its deals (sharing.rs). Ask `share` to be sure.
        "share_deals": account.share_deals,
        "share": format!("{}/api/deals/share", st.config.origin),
        "listing": format!("{}/api/listing/set", st.config.origin),
        "refresh": credentials_url(st),
    })))
}

/// Limits as the API writes amounts: decimal strings, as `wants` took them.
fn limit_strings(kind: &str, stored: &Value) -> Value {
    Value::Object(
        limits::fields(kind)
            .iter()
            .map(|f| {
                let v = limits::get(stored, f.key);
                (f.key.to_string(), if f.money() { json!(limits::decimal(v)) } else { json!(v) })
            })
            .collect(),
    )
}

/// The registry said the manager grant is not live: mark both manager
/// grants withdrawn there, once.
pub(crate) fn seen_withdrawn(st: &AppState, account_id: i64) -> Result<(), AppError> {
    let audiences = [st.config.record_audience.as_str(), st.config.relay_audience.as_str()];
    if st.store.withdraw_grants(account_id, &audiences, "registry")? > 0 {
        st.store.add_history(
            account_id,
            None,
            "Managing agents and deals withdrawn",
            "Seen withdrawn at your identity provider.",
            "",
        )?;
    }
    Ok(())
}

// --------------------------------------------------------------------------
// The lead-in: what Dulybound asks to be allowed, and the ceiling
// --------------------------------------------------------------------------

/// What the lead-in is shown on the way to.
struct LeadIn<'a> {
    /// Where to go once allowed.
    next: &'a str,
    /// The link that brought the person here, when one did.
    link: Option<&'a ConnectLink>,
    /// The request the ceiling is being raised for, when one sent the person
    /// here: the agent's name, and the least the ceiling must be for its deal.
    needs: Option<(String, u64)>,
    /// The ceiling the person typed on the Money page, above the grant's cap.
    wanted: Option<u64>,
}

async fn lead_in(st: &AppState, session: &Session, standing: &Standing, lead: LeadIn<'_>) -> Response {
    let paymaster = match st.paymaster.listing().await {
        Ok(p) => p,
        Err(detail) => {
            tracing::warn!("the paymaster could not be read: {detail}");
            return AppError::Unavailable("The paymaster could not be read just now. Try again in a moment.".into()).into_response();
        }
    };
    let asked_budget = lead.link.filter(|l| l.kind == limits::HIRING).map(|l| limits::get(&l.wants, "budget"));
    // On the way from a request, the field starts at what its deal needs.
    let ceiling = lead.wanted.unwrap_or_else(|| standing.ceiling().unwrap_or(DEFAULT_CEILING_CENTS)).max(lead.needs.as_ref().map(|n| n.1).unwrap_or(0));
    let mut vars = Map::new();
    vars.insert("needs".into(), json!(lead.needs.as_ref().map(|(agent, least)| json!({ "agent": agent, "least": limits::dollars(*least) }))));
    vars.insert("csrf".into(), json!(session.csrf));
    vars.insert("broker".into(), json!(st.config.broker_origin()));
    vars.insert("next".into(), json!(lead.next));
    vars.insert("handle".into(), json!(session.account.handle));
    vars.insert("paymaster".into(), json!(paymaster.name()));
    // Both things are asked for, or (the manager grants being held) only a ceiling.
    vars.insert("both".into(), json!(!standing.manages()));
    vars.insert("had_ceiling".into(), json!(standing.ceiling().map(limits::dollars)));
    vars.insert("ceiling".into(), json!(limits::dollars(ceiling)));
    vars.insert("default_ceiling".into(), json!(limits::dollars(DEFAULT_CEILING_CENTS)));
    vars.insert("asked_budget".into(), json!(asked_budget.map(limits::dollars)));
    vars.insert("asked_more".into(), json!(asked_budget.is_some_and(|b| b > DEFAULT_CEILING_CENTS)));
    vars.insert("link_until".into(), json!(lead.link.map(|l| record::day_time(Some(l.expires_at)).to_uppercase())));
    vars.insert("withdrawn".into(), withdrawn_vars(st, session, standing));
    let nav = nav_for(st, if lead.link.is_some() { "agents" } else { "settings" }, Some(session));
    let title = if lead.link.is_some() { TITLE } else { "Allow Dulybound" };
    html(st.views.page("pages/allow.html", title, nav, &st.config.origin, vars))
}

/// The canvas's "Withdrawn at the identity provider: the next visit": when
/// the manager grants were seen withdrawn there, when, and who has stopped.
pub(crate) fn withdrawn_vars(st: &AppState, session: &Session, standing: &Standing) -> Value {
    match standing.manager_withdrawn() {
        Some(("registry", at)) if !standing.manages() => {
            let stopped: Vec<String> = st
                .store
                .agents(session.account.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|a| a.state == AGENT_CONNECTED)
                .map(|a| a.display)
                .collect();
            json!({ "at": record::day_time(Some(at)).to_uppercase(), "stopped": stopped })
        }
        _ => Value::Null,
    }
}

// --------------------------------------------------------------------------
// GET /settings/allow?next=
// The lead-in on its own: allowing Dulybound from My agents or Settings, and
// changing the ceiling (the same trip, with a new cap).
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct NextQuery {
    pub next: Option<String>,
    /// The request this trip is for (`/requests/:id`, "Raise the ceiling").
    #[serde(rename = "for")]
    pub for_request: Option<i64>,
    /// The ceiling to start the field at (from the Money page).
    pub ceiling: Option<String>,
}

/// What the person's own open request needs of the ceiling: everything used
/// under it so far, and its deal.
async fn needs_of(st: &AppState, session: &Session, standing: &Standing, id: i64) -> Option<(String, u64)> {
    let request = st.store.request(id, st.now()).ok().flatten().filter(|r| r.account_id == session.account.id && r.state == "open")?;
    let agent = st.store.agent(request.agent_id).ok().flatten()?;
    let used = match crate::money::ceiling_now(st, session.account.id, standing).await {
        Ok(Some(c)) => c.used(),
        _ => 0,
    };
    Some((agent.display, used + request.total))
}

pub async fn allow_page(State(st): State<Shared>, cookies: Cookies, Query(q): Query<NextQuery>) -> Response {
    let next = match q.next.as_deref() {
        Some(n) => safe_next(Some(n)),
        None => "/settings".to_string(),
    };
    let session = match person(&st, &cookies, &with_next("/settings/allow", &next)) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let standing = match Standing::load(&st, session.account.id) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let needs = match q.for_request {
        Some(id) => needs_of(&st, &session, &standing, id).await,
        None => None,
    };
    let wanted = q.ceiling.as_deref().and_then(limits::parse_money).filter(|c| *c > 0);
    lead_in(&st, &session, &standing, LeadIn { next: &next, link: None, needs, wanted }).await
}

// --------------------------------------------------------------------------
// POST /api/grants/request  { ceiling }   (session, CSRF header)
//   -> { code, identity, verification_uri }
// Files ONE request at the broker for everything Dulybound lacks, with the
// ceiling the person typed. The page then opens the wallet with
// navigator.id.request("provision", { code, identity }).
// --------------------------------------------------------------------------
#[derive(Deserialize)]
pub struct GrantsReq {
    pub ceiling: String,
}

pub async fn api_grants_request(
    State(st): State<Shared>,
    cookies: Cookies,
    headers: HeaderMap,
    Json(req): Json<GrantsReq>,
) -> Result<Json<Value>, ApiError> {
    let session = current_session(&st, &cookies)?.ok_or(AppError::NotAuthenticated)?;
    check_csrf(&session, csrf_header(&headers))?;
    let handle = session.account.handle.clone().ok_or_else(|| AppError::BadRequest("Choose a handle first.".into()))?;
    let identity = format!("{handle}@{}", st.config.handle_domain);
    let ceiling = limits::parse_money(&req.ceiling)
        .filter(|c| *c > 0)
        .ok_or_else(|| AppError::BadRequest("The ceiling is an amount in dollars, like $100.00.".into()))?;
    // The paymaster must be the one configured, and answering.
    let listing = st.paymaster.listing().await.map_err(|detail| {
        tracing::warn!("the paymaster could not be read: {detail}");
        AppError::Unavailable("The paymaster could not be read just now. Try again in a moment.".into())
    })?;
    let standing = Standing::load(&st, session.account.id)?;
    let grants = manager::grants_to_ask(&st, &standing, ceiling, listing.may_fund());

    // A request still open for the same things is used again, so a page
    // opened twice does not leave two cards at the wallet.
    if let Some(open) = st.store.grant_request(session.account.id)? {
        if open.asked["grants"] == json!(grants) && open.expires_at > now() + 60 {
            return Ok(Json(json!({ "code": open.code, "identity": identity, "verification_uri": open.uri })));
        }
    }
    let filed = manager::file_request(&st, &identity, grants, &manager::ask_message(listing.name(), ceiling)).await?;
    st.store.put_grant_request(session.account.id, &filed)?;
    Ok(Json(json!({ "code": filed.code, "identity": identity, "verification_uri": filed.uri })))
}

// --------------------------------------------------------------------------
// POST /api/grants/poll   (session, CSRF header)
//   -> { status: none | pending | allowed | declined | expired | failed }
// Asks the broker what became of the open request. When the person allowed
// it, checks and keeps each `warrant~config_cert`.
// --------------------------------------------------------------------------
pub async fn api_grants_poll(State(st): State<Shared>, cookies: Cookies, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let session = current_session(&st, &cookies)?.ok_or(AppError::NotAuthenticated)?;
    check_csrf(&session, csrf_header(&headers))?;
    let account = &session.account;
    let status = |s: &str| Ok(Json(json!({ "status": s })));
    let Some(open) = st.store.grant_request(account.id)? else {
        return status("none");
    };
    if open.expires_at <= now() {
        st.store.clear_grant_request(account.id)?;
        return status("expired");
    }
    let handle = account.handle.clone().ok_or_else(|| AppError::BadRequest("Choose a handle first.".into()))?;
    let identity = format!("{handle}@{}", st.config.handle_domain);
    match manager::poll_request(&st, &open.code).await? {
        Polled::Pending => status("pending"),
        Polled::Declined => {
            st.store.clear_grant_request(account.id)?;
            status("declined")
        }
        Polled::Expired => {
            st.store.clear_grant_request(account.id)?;
            status("expired")
        }
        Polled::Failed(reason) => {
            tracing::warn!(account = account.id, "the request for grants failed at the broker: {reason}");
            st.store.clear_grant_request(account.id)?;
            status("failed")
        }
        Polled::Completed(delivered) => {
            st.store.clear_grant_request(account.id)?;
            let before = Standing::load(&st, account.id)?;
            if let Err(detail) = manager::accept_grants(&st, account.id, &identity, &open, &delivered) {
                tracing::warn!(account = account.id, "the grants delivered were not kept: {detail}");
                return status("failed");
            }
            let after = Standing::load(&st, account.id)?;
            let by = format!("@{handle}");
            if !before.manages() && after.manages() {
                st.store.add_history(account.id, None, "Allowed Dulybound to manage agents and deals", "", &by)?;
            }
            if let Some(ceiling) = after.ceiling() {
                let paymaster = st.config.paymaster.split("://").last().unwrap_or_default();
                let detail = match before.ceiling() {
                    Some(was) if was != ceiling => format!("At {paymaster}. Was {} a month.", limits::dollars(was)),
                    _ => format!("At {paymaster}."),
                };
                st.store.add_history(account.id, None, &format!("Ceiling set to {} a month", limits::dollars(ceiling)), &detail, &by)?;
            }
            // A new ceiling: it is the new grant's cap (any lower one set
            // here gives way), what the paymaster said of the account is
            // stale, and a request that waited on this trip may go ahead now.
            st.store.clear_ceiling(account.id)?;
            st.forget_status(account.id);
            crate::requests::after_ceiling_for_account(&st, account.id).await?;
            status("allowed")
        }
    }
}

// --------------------------------------------------------------------------
// GET /connect/:code
// --------------------------------------------------------------------------
fn connect_page(st: &AppState, session: Option<&Session>, status: StatusCode, mut vars: Map<String, Value>) -> Response {
    // Every view names every variable, so a template never meets one undefined.
    for (key, default) in [
        ("view", json!("")),
        ("broker", json!("")),
        ("next", json!("")),
        ("csrf", json!("")),
        ("code", json!("")),
        ("label", json!("")),
        ("when", json!("")),
        ("selling", json!(false)),
        ("display", json!("")),
        ("name", json!("")),
        ("values", json!({})),
        ("asked", json!({})),
        ("ceiling", Value::Null),
        ("paymaster", json!({ "name": "", "identity": "" })),
        ("paid", json!("")),
        ("error", json!("")),
        ("minutes", json!(LINK_TTL_SECS / 60)),
        ("agent_href", json!("")),
        ("agents", json!([])),
    ] {
        vars.entry(key.to_string()).or_insert(default);
    }
    let nav = match session.and_then(|s| s.account.handle.as_ref()) {
        Some(_) => nav_for(st, "agents", session),
        None => nav_for(st, "signin", None),
    };
    match st.views.page("pages/connect.html", TITLE, nav, &st.config.origin, vars) {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => e.into_response(),
    }
}

fn view(name: &str) -> Map<String, Value> {
    let mut vars = Map::new();
    vars.insert("view".into(), json!(name));
    vars
}

/// The variables of a link's closed states: expired, used, declined, mismatch.
fn closed_view(st: &AppState, session: Option<&Session>, link: &ConnectLink) -> Option<Map<String, Value>> {
    let when = |t: Option<i64>| json!(record::day_time(t).to_uppercase());
    if link.expired(now()) {
        let mut vars = view("expired");
        vars.insert("when".into(), when(Some(link.expires_at)));
        return Some(vars);
    }
    let mine = session.is_some_and(|s| Some(s.account.id) == link.account_id);
    match link.state.as_str() {
        "open" => None,
        // The person who used it sees what they connected; anyone else, that it is spent.
        "used" if mine => {
            let agent = link.agent_id.and_then(|id| st.store.agent(id).ok().flatten())?;
            let mut vars = view("done");
            vars.insert("display".into(), json!(agent.display));
            vars.insert("selling".into(), json!(agent.kind == limits::SELLING));
            vars.insert("values".into(), limits::shown_all(&agent.kind, &agent.limits));
            Some(vars)
        }
        state => {
            let mut vars = view(if state == "used" { "used" } else if state == "mismatch" { "mismatch" } else { "declined" });
            vars.insert("when".into(), when(link.closed_at));
            Some(vars)
        }
    }
}

pub async fn connect(State(st): State<Shared>, cookies: Cookies, Path(code): Path<String>) -> Response {
    let code = normal_code(&code);
    let link = match st.store.connect_link(&code) {
        Ok(Some(link)) => link,
        Ok(None) => return AppError::NotFound.into_response(),
        Err(e) => return AppError::from(e).into_response(),
    };
    let session = match current_session(&st, &cookies) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    if let Some(vars) = closed_view(&st, session.as_ref(), &link) {
        return connect_page(&st, session.as_ref(), StatusCode::OK, vars);
    }
    let here = format!("/connect/{code}");
    // 1. Arriving from the link, signed out: who is asking, and the way in.
    let Some(session) = session else {
        let mut vars = view("arrive");
        vars.insert("broker".into(), json!(st.config.broker_origin()));
        vars.insert("next".into(), json!(here));
        vars.insert("label".into(), json!(link.label));
        return connect_page(&st, None, StatusCode::OK, vars);
    };
    // 3. Signed in, without a handle: choose one, and come back.
    if session.account.handle.is_none() {
        return redirect(&with_next("/welcome/handle", &here));
    }
    let standing = match Standing::load(&st, session.account.id) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    // 4. Dulybound may not manage agents for this person (yet, or any more).
    if !standing.manages() {
        return lead_in(&st, &session, &standing, LeadIn { next: &here, link: Some(&link), needs: None, wanted: None }).await;
    }
    // 6. The request.
    request_view(&st, &session, &standing, &link, None, StatusCode::OK).await
}

/// What the person typed on the request screen, to show again beside why it
/// was not taken.
struct Typed<'a> {
    form: &'a HashMap<String, String>,
    error: &'a str,
}

async fn request_view(
    st: &AppState,
    session: &Session,
    standing: &Standing,
    link: &ConnectLink,
    typed: Option<Typed<'_>>,
    status: StatusCode,
) -> Response {
    let mut vars = view("request");
    vars.insert("csrf".into(), json!(session.csrf));
    vars.insert("code".into(), json!(link.code));
    vars.insert("label".into(), json!(link.label));
    vars.insert("when".into(), json!(record::full(Some(link.created_at))));
    vars.insert("selling".into(), json!(link.kind == limits::SELLING));
    let asked = limits::shown_all(&link.kind, &link.wants);
    let (name, values, error) = match &typed {
        Some(t) => {
            let mut values = asked.clone();
            for field in limits::fields(&link.kind) {
                if let Some(v) = t.form.get(field.key) {
                    values[field.key] = json!(v);
                }
            }
            (t.form.get("name").cloned().unwrap_or_default(), values, t.error)
        }
        None => (link.name.clone(), asked.clone(), ""),
    };
    vars.insert("name".into(), json!(name));
    vars.insert("values".into(), values);
    vars.insert("asked".into(), asked);
    vars.insert("error".into(), json!(error));
    vars.insert("ceiling".into(), json!(standing.ceiling().map(limits::dollars)));
    // The paymaster is named when it can be read; the request does not wait on it.
    if let Ok(p) = st.paymaster.listing().await {
        vars.insert("paymaster".into(), json!({ "name": p.name(), "identity": p.identity }));
    }
    // "Ready", or what the person's account at the paymaster still lacks.
    let paid = crate::pay_pages::paid_through_stamp(st, session.account.id, standing, link.kind == limits::SELLING).await;
    vars.insert("paid".into(), json!(paid));
    connect_page(st, Some(session), status, vars)
}

// --------------------------------------------------------------------------
// POST /connect/:code/allow | /decline | /mismatch   (form, csrf)
// --------------------------------------------------------------------------

/// The signed-in person answering an open link, or the response instead.
fn answering(st: &AppState, cookies: &Cookies, code: &str, form: &HashMap<String, String>) -> Result<(Session, ConnectLink), Response> {
    let here = format!("/connect/{code}");
    let session = person(st, cookies, &here)?;
    check_csrf(&session, form.get("csrf").map(String::as_str)).map_err(IntoResponse::into_response)?;
    let link = match st.store.connect_link(code) {
        Ok(Some(link)) => link,
        Ok(None) => return Err(AppError::NotFound.into_response()),
        Err(e) => return Err(AppError::from(e).into_response()),
    };
    // Expired, used or closed since the page was drawn: the page says which.
    if link.state != "open" || link.expired(now()) {
        return Err(redirect(&here));
    }
    Ok((session, link))
}

pub async fn decline(
    State(st): State<Shared>,
    cookies: Cookies,
    Path((code, answer)): Path<(String, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let code = normal_code(&code);
    let state = match answer.as_str() {
        "decline" => "declined",
        "mismatch" => "mismatch",
        _ => return AppError::NotFound.into_response(),
    };
    let (session, _) = match answering(&st, &cookies, &code, &form) {
        Ok(found) => found,
        Err(away) => return away,
    };
    match st.store.close_connect_link(&code, state, session.account.id) {
        Ok(_) => redirect(&format!("/connect/{code}")),
        Err(e) => AppError::from(e).into_response(),
    }
}

pub async fn allow(
    State(st): State<Shared>,
    cookies: Cookies,
    Path(code): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let code = normal_code(&code);
    let here = format!("/connect/{code}");
    let (session, link) = match answering(&st, &cookies, &code, &form) {
        Ok(found) => found,
        Err(away) => return away,
    };
    let account = &session.account;
    let handle = account.handle.clone().unwrap_or_default();
    let standing = match Standing::load(&st, account.id) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    if !standing.manages() {
        return redirect(&here);
    }
    // Shown again with what was typed, and why it was not taken.
    macro_rules! again {
        ($status:expr, $error:expr) => {
            return request_view(&st, &session, &standing, &link, Some(Typed { form: &form, error: $error }), $status).await
        };
    }
    if form.get("matches").map(String::as_str) != Some("1") {
        again!(StatusCode::UNPROCESSABLE_ENTITY, "Check the code first. Allow stays off until you answer.");
    }
    let display = form.get("name").map(|n| n.trim().to_string()).unwrap_or_default();
    let name = match agent_name(&display) {
        Ok(name) => name,
        Err(reason) => again!(StatusCode::UNPROCESSABLE_ENTITY, &reason),
    };
    let limits = match limits::from_form(&link.kind, &form) {
        Ok(limits) => limits,
        Err(reason) => again!(StatusCode::UNPROCESSABLE_ENTITY, &reason),
    };
    let owner = format!("{handle}@{}", st.config.handle_domain);
    let identity = format!("{handle}+{name}@{}", st.config.handle_domain);
    // An identity is never used twice: a name once cut off or removed stays
    // retired at the registry, which would refuse it.
    match st.store.agent_by_identity(&identity) {
        Err(e) => return AppError::from(e).into_response(),
        Ok(Some(existing)) if existing.state == AGENT_CONNECTED => {
            again!(StatusCode::CONFLICT, &format!("You already have an agent named {}. Choose another name.", existing.display))
        }
        Ok(Some(_)) => again!(StatusCode::CONFLICT, "An agent of yours had that name and was cut off or removed. A name is not used twice. Choose another."),
        Ok(None) => {}
    }
    if let Err(e) = manager::device_confirmation(account.id, "connect an agent") {
        return e.into_response();
    }
    let agent_key = match PublicKey::parse(&link.public_key) {
        Ok(key) => key,
        Err(e) => return AppError::Internal(format!("stored key: {e}")).into_response(),
    };
    let holder = match agent_device_cert(&st, &identity, &agent_key) {
        Ok((_, holder)) => holder,
        Err(e) => return e.into_response(),
    };
    // Register at the person's registry, under their manager grant.
    let registration = match manager::register(&st, &standing, &owner, &identity).await {
        Ok(registration) => registration,
        Err(Refused::GrantNotLive) => {
            // Withdrawn at the identity provider since Dulybound last asked.
            if let Err(e) = seen_withdrawn(&st, account.id) {
                return e.into_response();
            }
            return redirect(&here);
        }
        Err(Refused::CutOff) => again!(StatusCode::CONFLICT, "An agent with that name was cut off at your identity provider. A name is not used twice. Choose another."),
        Err(Refused::Other(detail)) => {
            tracing::warn!(%identity, "registering an agent failed: {detail}");
            again!(StatusCode::BAD_GATEWAY, "Your identity provider could not be reached to connect the agent. Nothing was connected. Try again in a moment.")
        }
    };
    let new = NewAgent {
        identity: &identity,
        account_id: account.id,
        name: &name,
        display: &display,
        label: &link.label,
        kind: &link.kind,
        limits: &limits,
        registration: registration.encoded(),
        public_key: &link.public_key,
        holder: &holder,
    };
    let detail = limits::describe(&link.kind, &limits);
    match st.store.connect_agent(&code, &new, &format!("@{handle}"), &detail) {
        // Connected, or the link was answered in another tab meanwhile:
        // either way the page says what it now is.
        Ok(_) => redirect(&here),
        Err(e) => AppError::from(e).into_response(),
    }
}
