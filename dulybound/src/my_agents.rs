//! My agents (limits, pause, cut off, remove, history) and the Settings
//! section "What Dulybound may do for you".
//!
//! Everything here is Dulybound's own account state. A limit or a pause
//! takes effect at once and goes nowhere else; only cutting an agent off (or
//! removing one that is connected) reaches the person's registry, where the
//! agent's registration is retired for good.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::Form;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::connect::withdrawn_vars;
use crate::error::AppError;
use crate::limits;
use crate::manager::{self, Standing};
use crate::record;
use crate::routes::{check_csrf, nav_for, person, redirect, session_cookie, settings_page, AppState, Shared};
use crate::screens;
use crate::store::{Agent, Grant, HistoryRow, Session, AGENT_CONNECTED, AGENT_CUT_OFF, AGENT_REMOVED};

const MY_AGENTS: &str = "/my/agents";

fn when(t: i64) -> String {
    record::day_time(Some(t)).to_uppercase()
}

// --------------------------------------------------------------------------
// GET /my/agents?edit=<id>&cut=<id>
// --------------------------------------------------------------------------

/// What is open in place on one agent's card.
#[derive(Default)]
pub(crate) struct Open<'a> {
    agent_id: Option<i64>,
    /// `edit`: the limits form. `confirm`: the step before a raise. `cut`:
    /// the step before cutting off.
    what: &'a str,
    /// The limits form's values, as typed.
    typed: Option<&'a HashMap<String, String>>,
    error: &'a str,
    /// For `confirm`: what is about to happen, and whether lowered limits
    /// were already applied on the way here.
    sentence: String,
    lowered: bool,
    /// The limits the confirming question names.
    was: Vec<&'static str>,
}

fn agent_card(st: &AppState, session: &Session, agent: &Agent, history: &[HistoryRow], open: &Open<'_>) -> Result<Value, AppError> {
    let handle = session.account.handle.as_deref().unwrap_or_default();
    let cut_off = agent.state == AGENT_CUT_OFF;
    let mine: Vec<&HistoryRow> = history.iter().filter(|h| h.agent_id == Some(agent.id)).collect();
    // When it was paused or cut off: the newest such line of its history.
    let since = |what: &str| mine.iter().find(|h| h.what == what).map(|h| when(h.at)).unwrap_or_else(|| when(agent.updated_at));
    let shown = limits::shown_all(limits::AGENT, &agent.limits);
    let opened = if open.agent_id == Some(agent.id) { open.what } else { "" };
    let mut values = shown.clone();
    if let (true, Some(typed)) = (!opened.is_empty(), open.typed) {
        for field in limits::fields(limits::AGENT) {
            if let Some(v) = typed.get(field.key) {
                values[field.key] = json!(v);
            }
        }
    }
    Ok(json!({
        "id": agent.id,
        "budget": crate::pay_pages::budget_vars(st, agent)?,
        "display": agent.display,
        "label": agent.label,
        "paused": agent.paused && !cut_off,
        "sandbox": agent.test,
        "address": agent.identity,
        "cut_off": cut_off,
        "cut_off_there": cut_off && mine.iter().any(|h| h.what == "Cut off" && h.by.is_empty()),
        "since": if cut_off { since("Cut off") } else { since("Paused") },
        "href": format!("/agents/{handle}/{}", agent.name),
        "limits": shown,
        "values": values,
        "open": opened,
        "error": if opened.is_empty() { "" } else { open.error },
        "was": open.was.iter().map(|k| json!({ "key": k, "value": agent.limits[*k].to_string() })).collect::<Vec<_>>(),
        "sentence": if opened == "confirm" { open.sentence.as_str() } else { "" },
        "lowered": opened == "confirm" && open.lowered,
        "history": mine.iter().map(|h| json!({
            "what": h.what,
            "detail": match (h.by.is_empty(), h.detail.is_empty()) {
                (true, _) => h.detail.clone(),
                (false, true) => format!("By {}", h.by),
                (false, false) => format!("By {}. {}", h.by, h.detail),
            },
            "when": when(h.at),
        })).collect::<Vec<_>>(),
    }))
}

/// The list: one row for each agent.
async fn page(st: &AppState, session: &Session, status: StatusCode) -> Response {
    let build = async {
        let account = &session.account;
        let standing = Standing::load(st, account.id)?;
        // The agents of the world the switch shows.
        let agents: Vec<Agent> = st.store.agents(account.id)?.into_iter().filter(|a| a.test == account.sandbox).collect();
        let earned = crate::mine::earned_this_month(st, session).await;
        let mut rows = Vec::new();
        for a in &agents {
            let cut_off = a.state == AGENT_CUT_OFF;
            rows.push(json!({
                "id": a.id,
                "display": a.display,
                "summary": st.store.listing(a.id)?.map(|l| l.summary).unwrap_or_default(),
                "paused": a.paused && !cut_off,
                "cut_off": cut_off,
                "sandbox": a.test,
                "budget": crate::pay_pages::budget_vars(st, a)?,
                "earned": limits::dollars(earned.get(&a.identity.to_lowercase()).copied().unwrap_or(0)),
            }));
        }
        let mut vars = Map::new();
        vars.insert("csrf".into(), json!(session.csrf));
        vars.insert("agents".into(), json!(rows));
        vars.insert("any_running".into(), json!(agents.iter().any(|a| a.state == AGENT_CONNECTED && !a.paused)));
        vars.insert("apps".into(), json!(st.store.account_apps(session.account.id, st.now())?.join(", ")));
        // Why Dulybound cannot manage agents now, when it cannot.
        let gate = match (standing.manages(), standing.manager_withdrawn()) {
            (true, _) => "",
            (false, Some(("registry", _))) => "withdrawn",
            (false, Some(_)) => "withdrawn_here",
            (false, None) if standing.record.is_some() => "run_out",
            (false, None) => "not_yet",
        };
        vars.insert("gate".into(), json!(gate));
        vars.insert("withdrawn".into(), withdrawn_vars(st, session, &standing));
        // Where an agent's app is pointed to connect: the hosted MCP server.
        vars.insert("mcp_url".into(), json!(format!("{}/mcp", st.config.mcp_origin)));
        let screen = screens::by_route(MY_AGENTS);
        st.views.page(screen.template, screen.title, nav_for(st, "agents", Some(session)), &st.config.origin, vars)
    };
    match build.await {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => AppError::into_response(e),
    }
}

pub async fn my_agents(State(st): State<Shared>, cookies: Cookies) -> Response {
    let session = match person(&st, &cookies, MY_AGENTS) {
        Ok(s) => s,
        Err(away) => return away,
    };
    page(&st, &session, StatusCode::OK).await
}

// --------------------------------------------------------------------------
// GET /my/agents/:id?edit=limits|listing&cut=1
// One agent: its listing, its limits, its history, what it spent and was
// paid this month, and its connection.
// --------------------------------------------------------------------------
fn agent_href(id: i64) -> String {
    format!("{MY_AGENTS}/{id}")
}

/// The person's own agent, in the world the switch shows; never one
/// already removed.
fn own_agent(st: &AppState, session: &Session, id: i64) -> Result<Agent, AppError> {
    match st.store.agent(id)? {
        Some(agent) if agent.account_id == session.account.id && agent.state != AGENT_REMOVED && agent.test == session.account.sandbox => Ok(agent),
        _ => Err(AppError::NotFound),
    }
}

pub(crate) async fn agent_page(st: &AppState, session: &Session, id: i64, open: Open<'_>, listing: crate::listing::Shown<'_>, status: StatusCode) -> Response {
    let build = async {
        let agent = own_agent(st, session, id)?;
        let history = st.store.history(session.account.id)?;
        let mut vars = crate::listing::section_vars(st, session, &agent, &listing).await?;
        vars.insert("csrf".into(), json!(session.csrf));
        vars.insert("a".into(), agent_card(st, session, &agent, &history, &open)?);
        vars.insert("pay".into(), crate::pay_pages::card_vars(st, session.account.sandbox).await);
        let earned = crate::mine::earned_this_month(st, session).await;
        vars.insert("earned".into(), json!(limits::dollars(earned.get(&agent.identity.to_lowercase()).copied().unwrap_or(0))));
        let screen = screens::by_route("/my/agents/:id");
        st.views.page(screen.template, screen.title, nav_for(st, "agents", Some(session)), &st.config.origin, vars)
    };
    match build.await {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => AppError::into_response(e),
    }
}

#[derive(Deserialize)]
pub struct OpenQuery {
    /// `limits` or `listing`: the form open in place.
    pub edit: Option<String>,
    pub cut: Option<String>,
}

pub async fn my_agent(State(st): State<Shared>, cookies: Cookies, uri: axum::http::Uri, Path(id): Path<i64>, Query(q): Query<OpenQuery>) -> Response {
    let session = match person(&st, &cookies, uri.path()) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let open = match (q.edit.as_deref(), q.cut.is_some()) {
        (Some("limits"), _) => Open { agent_id: Some(id), what: "edit", ..Open::default() },
        (_, true) => Open { agent_id: Some(id), what: "cut", ..Open::default() },
        _ => Open::default(),
    };
    let listing = crate::listing::Shown { editing: q.edit.as_deref() == Some("listing"), ..Default::default() };
    agent_page(&st, &session, id, open, listing, StatusCode::OK).await
}

// --------------------------------------------------------------------------
// POST /my/agents/disconnect-apps   (form: csrf)
// Every app connected to the account loses its token: dulybound-mcp stops
// answering it within a minute. The agents stay.
// --------------------------------------------------------------------------
pub async fn disconnect_apps(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, MY_AGENTS) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let done = (|| -> Result<(), AppError> {
        if st.store.revoke_account_tokens(session.account.id, st.now())? > 0 {
            st.store.add_history(session.account.id, None, "Apps disconnected", "Every app connected to your agents must connect again.", &by(&session))?;
        }
        Ok(())
    })();
    match done {
        Ok(()) => redirect(MY_AGENTS),
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /my/agents/pause-all   (form: csrf)
// --------------------------------------------------------------------------
pub async fn pause_all(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, MY_AGENTS) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let by = by(&session);
    let done = (|| -> Result<(), AppError> {
        for agent in st.store.agents(session.account.id)? {
            if st.store.set_agent_paused(agent.id, true)? {
                st.store.add_history(session.account.id, Some(agent.id), "Paused", "With every other agent.", &by)?;
            }
        }
        Ok(())
    })();
    match done {
        Ok(()) => redirect(MY_AGENTS),
        Err(e) => e.into_response(),
    }
}

fn by(session: &Session) -> String {
    format!("@{}", session.account.handle.as_deref().unwrap_or_default())
}

// --------------------------------------------------------------------------
// POST /my/agents/:id/:action   (form: csrf, …)
//   limits | pause | resume | cut-off | remove
// --------------------------------------------------------------------------
pub async fn agent_action(
    State(st): State<Shared>,
    cookies: Cookies,
    Path((id, action)): Path<(i64, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let session = match person(&st, &cookies, MY_AGENTS) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let agent = match own_agent(&st, &session, id) {
        Ok(agent) => agent,
        Err(e) => return e.into_response(),
    };
    let result = match action.as_str() {
        "limits" => return change_limits(&st, &session, &agent, &form).await,
        "pause" => set_paused(&st, &session, &agent, true),
        "resume" => set_paused(&st, &session, &agent, false),
        "cut-off" => match form.get("sure").map(String::as_str) {
            Some("1") => return cut_off(&st, &session, &agent),
            // Cutting off is final, so it is asked once more, in the page.
            _ => return redirect(&format!("{}?cut=1", agent_href(id))),
        },
        "remove" => return remove(&st, &session, &agent),
        _ => Err(AppError::NotFound),
    };
    match result {
        Ok(()) => redirect(&agent_href(id)),
        Err(e) => e.into_response(),
    }
}

/// Pausing takes effect at once: a paused agent gets no fresh agent records.
/// Resuming is as immediate. Neither applies to an agent that is cut off.
fn set_paused(st: &AppState, session: &Session, agent: &Agent, paused: bool) -> Result<(), AppError> {
    if st.store.set_agent_paused(agent.id, paused)? {
        let what = if paused { "Paused" } else { "Resumed" };
        st.store.add_history(session.account.id, Some(agent.id), what, "", &by(session))?;
    }
    Ok(())
}

/// Lowering applies at once. Raising (letting the agent do more) is shown
/// back for an in-page confirmation first, and applies when that comes back.
async fn change_limits(st: &AppState, session: &Session, agent: &Agent, form: &HashMap<String, String>) -> Response {
    if agent.state != AGENT_CONNECTED {
        return redirect(&agent_href(agent.id));
    }
    let new = match limits::from_form(limits::AGENT, form) {
        Ok(new) => new,
        Err(reason) => {
            let open = Open { agent_id: Some(agent.id), what: "edit", typed: Some(form), error: &reason, ..Open::default() };
            return agent_page(st, session, agent.id, open, Default::default(), StatusCode::UNPROCESSABLE_ENTITY).await;
        }
    };
    let changes = limits::changes(limits::AGENT, &agent.limits, &new);
    let (raises, lowers): (Vec<&limits::Change>, Vec<&limits::Change>) = changes.iter().partition(|c| c.raises);
    // What is confirmed is each raise the question named, from the figure it
    // named. If a limit moved since, the question is put again.
    let named = |c: &limits::Change| form.get(&format!("was_{}", c.key)).is_some_and(|was| agent.limits[c.key] == serde_json::from_str::<Value>(was).unwrap_or_default());
    let confirmed = form.get("confirmed").map(String::as_str) == Some("1") && raises.iter().all(|c| named(c));
    if confirmed && !raises.is_empty() {
        let sentence = limits::sentence(&agent.display, &raises);
        if let Err(e) = manager::device_confirmation(session.account.id, &sentence) {
            return e.into_response();
        }
    }
    let apply: Vec<&limits::Change> = if confirmed { changes.iter().collect() } else { lowers.clone() };
    let applied = (|| -> Result<(), AppError> {
        if apply.is_empty() {
            return Ok(());
        }
        let mut limits = agent.limits.clone();
        for change in &apply {
            limits[change.key] = json!(change.to);
        }
        st.store.set_agent_limits(agent.id, &limits)?;
        for change in &apply {
            st.store.add_history(session.account.id, Some(agent.id), &change.line, "", &by(session))?;
        }
        Ok(())
    })();
    if let Err(e) = applied {
        return e.into_response();
    }
    if confirmed || raises.is_empty() {
        return redirect(&agent_href(agent.id));
    }
    let open = Open {
        agent_id: Some(agent.id),
        what: "confirm",
        typed: Some(form),
        sentence: limits::sentence(&agent.display, &raises),
        lowered: !lowers.is_empty(),
        was: raises.iter().map(|c| c.key).collect(),
        ..Open::default()
    };
    // Drawn from the store again, so the lowered limits show as applied.
    agent_page(st, session, agent.id, open, Default::default(), StatusCode::OK).await
}

/// Cut an agent off. It is stopped here at once: it is handed nothing, its
/// certificates are on the revocation list, and its registration is retired
/// at the person's registry as soon as that answers (`manager.rs`). Final: it
/// cannot be resumed. Its name is free again once it is removed from the list.
fn cut_off(st: &AppState, session: &Session, agent: &Agent) -> Response {
    match stop_agent(st, &owner(st, session), agent, AGENT_CUT_OFF, "Cut off", &by(session)) {
        Ok(()) => redirect(&agent_href(agent.id)),
        Err(e) => e.into_response(),
    }
}

/// Remove an agent from the list. One still connected is stopped as by a
/// cut-off.
fn remove(st: &AppState, session: &Session, agent: &Agent) -> Response {
    match remove_agent(st, &owner(st, session), agent, &by(session)) {
        Ok(()) => redirect(MY_AGENTS),
        Err(e) => e.into_response(),
    }
}

/// Also the e2e harness's hook (`test_hooks.rs`). `owner`: the person's identity.
pub(crate) fn remove_agent(st: &AppState, owner: &str, agent: &Agent, by: &str) -> Result<(), AppError> {
    stop_agent(st, owner, agent, AGENT_REMOVED, "Removed", by)
}

fn stop_agent(st: &AppState, owner: &str, agent: &Agent, state: &str, what: &str, by: &str) -> Result<(), AppError> {
    if st.store.stop_agent(agent.id, state, owner)? {
        st.retire_wake.notify_one();
        st.store.add_history(agent.account_id, Some(agent.id), what, "", by)?;
    }
    Ok(())
}

fn owner(st: &AppState, session: &Session) -> String {
    format!("{}@{}", session.account.handle.as_deref().unwrap_or_default(), st.config.handle_domain)
}

// --------------------------------------------------------------------------
// Settings: "What Dulybound may do for you"
// --------------------------------------------------------------------------

/// What was allowed, as the section shows it. `state`: `none` (never
/// allowed), `live`, `here` (withdrawn in Settings), `registry` (seen
/// withdrawn at the identity provider), `run_out`.
fn thing(grant: Option<&Grant>) -> Value {
    let now = chrono::Utc::now().timestamp();
    match grant {
        None => json!({ "state": "none", "since": "", "when": "" }),
        Some(g) => json!({
            "state": match (g.withdrawn_where.as_deref(), g.live(now)) {
                (Some("registry"), _) => "registry",
                (Some(_), _) => "here",
                (None, true) => "live",
                (None, false) => "run_out",
            },
            "since": record::day_year(Some(g.allowed_at)),
            "when": g.withdrawn_at.map(when).unwrap_or_default(),
        }),
    }
}

/// The section's variables. The identity provider named is the registry the
/// grants live at (the host of their `status.uri`); before anything was
/// allowed, the one that confirmed this sign-in.
pub(crate) fn allowed_vars(st: &AppState, session: &Session) -> Result<Value, AppError> {
    let standing = Standing::load(st, session.account.id)?;
    let registry = [&standing.record, &standing.relay].into_iter().flatten().find_map(manager::registry_of);
    let (idp, idp_href) = match &registry {
        Some(origin) => (crate::config::host_of_origin(origin), manager::account_page(origin)),
        None => (session.issuer.clone(), format!("https://{}", session.issuer)),
    };
    Ok(json!({
        "idp": idp,
        "idp_href": idp_href,
        "agents": thing(standing.record.as_ref()),
    }))
}

// --------------------------------------------------------------------------
// POST /settings/grants/withdraw   (form: csrf)
// Marks it withdrawn here: Dulybound stops using it at once, and with it the
// certificates of every agent are on the revocation list, which the record
// and the relay follow within five minutes. The grant
// itself still stands at the person's identity provider until they withdraw
// it there; the section says so and links to that page.
// --------------------------------------------------------------------------
pub async fn withdraw(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, "/settings") {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let audiences = [st.config.record_audience.as_str(), st.config.relay_audience.as_str()];
    let done = (|| -> Result<(), AppError> {
        if st.store.withdraw_grants(session.account.id, &audiences, "here")? > 0 {
            st.store.add_history(session.account.id, None, "Managing agents and deals withdrawn", "Here, in Settings.", &by(&session))?;
        }
        Ok(())
    })();
    match done {
        Ok(()) => redirect("/settings"),
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /settings/remove   (form: csrf, handle)
// Removes the account: each agent is stopped, then every row goes, and the
// certificates issued to its browsers are revoked. The person types their handle, since nothing brings it back. The
// record is left as it is.
// --------------------------------------------------------------------------
pub async fn remove_account(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, "/settings") {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let typed = form.get("handle").map(|h| h.trim().trim_start_matches('@').to_lowercase()).unwrap_or_default();
    if session.account.handle.as_deref() != Some(typed.as_str()) {
        return settings_page(&st, &session, true, "That is not your handle. Nothing was removed.", StatusCode::UNPROCESSABLE_ENTITY);
    }
    let agents = match st.store.all_agents(session.account.id) {
        Ok(agents) => agents,
        Err(e) => return AppError::from(e).into_response(),
    };
    for agent in agents.iter().filter(|a| a.state != AGENT_REMOVED) {
        if let Err(e) = remove_agent(&st, &owner(&st, &session), agent, &by(&session)) {
            return e.into_response();
        }
    }
    if let Err(e) = st.store.remove_account(session.account.id) {
        return AppError::from(e).into_response();
    }
    tracing::info!(account = session.account.id, "an account was removed by its person");
    cookies.add(session_cookie(&st.config, String::new(), tower_cookies::cookie::time::Duration::ZERO));
    redirect("/")
}

// --------------------------------------------------------------------------
// Settings: the browsers signed in with the person's handle
// --------------------------------------------------------------------------

/// The config key a grant was signed with.
fn signed_with(grant: &Grant) -> Option<String> {
    let cert = browserid_core::device::DeviceCert::parse(grant.pair.split('~').nth(1)?).ok()?;
    Some(cert.public_key().to_typed())
}

/// Each browser that holds certificates for the handle, for the page.
/// `allowed`: what Dulybound may do was allowed from it.
pub(crate) fn browser_vars(st: &AppState, account_id: i64) -> Result<Value, AppError> {
    let now = chrono::Utc::now().timestamp();
    let standing = Standing::load(st, account_id)?;
    let signers: Vec<String> = standing.manager_grants().into_iter().flatten().filter_map(signed_with).collect();
    let since = now - browserid_core::device::DEVICE_CERT_VALIDITY_DAYS * 86_400;
    let rows = st.store.browsers(account_id, since)?;
    Ok(rows
        .iter()
        .map(|b| {
            json!({
                "holder": b.holder,
                "label": b.label,
                "since": record::day_year(Some(b.since)),
                "used": record::day_year(Some(b.last_used)),
                "allowed": b.config_keys.iter().any(|k| signers.contains(k)),
            })
        })
        .collect())
}

// --------------------------------------------------------------------------
// POST /settings/browsers/remove   (form: csrf, holder)
// None of that browser's certificates is good any more, and every other
// session ends. If what Dulybound may do was allowed from it, that ends too.
// --------------------------------------------------------------------------
pub async fn remove_browser(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, "/settings") {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let holder = form.get("holder").map(String::as_str).unwrap_or_default();
    let done = (|| -> Result<(), AppError> {
        let id = session.account.id;
        let Some(keys) = st.store.remove_browser(id, holder, &session.id)? else { return Ok(()) };
        st.store.add_history(id, None, "A browser removed", "", &by(&session))?;
        let standing = Standing::load(&st, id)?;
        if standing.manager_grants().into_iter().flatten().filter_map(signed_with).any(|k| keys.contains(&k)) {
            let audiences = [st.config.record_audience.as_str(), st.config.relay_audience.as_str()];
            st.store.withdraw_grants(id, &audiences, "here")?;
            st.store.add_history(id, None, "Managing agents and deals withdrawn", "It was allowed from the browser removed.", &by(&session))?;
        }
        Ok(())
    })();
    match done {
        Ok(()) => redirect("/settings#browsers"),
        Err(e) => e.into_response(),
    }
}

// --------------------------------------------------------------------------
// POST /settings/sign-out-others   (form: csrf)
// --------------------------------------------------------------------------
pub async fn sign_out_others(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, "/settings") {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    match st.store.end_other_sessions(session.account.id, &session.id) {
        Ok(_) => redirect("/settings"),
        Err(e) => AppError::from(e).into_response(),
    }
}
