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
use crate::routes::{check_csrf, nav_for, person, redirect, AppState, Shared};
use crate::screens;
use crate::store::{Agent, Grant, HistoryRow, Session, AGENT_CONNECTED, AGENT_CUT_OFF, AGENT_REMOVED};

const MY_AGENTS: &str = "/my/agents";

fn when(t: i64) -> String {
    record::day_time(Some(t)).to_uppercase()
}

/// What the pages call the paymaster: the name from its own document, or,
/// when that cannot be read, the host it is configured at.
pub(crate) async fn paymaster_name(st: &AppState) -> String {
    match st.paymaster.listing().await {
        Ok(p) => p.name().to_string(),
        Err(_) => crate::config::host_of_origin(&st.config.paymaster),
    }
}

// --------------------------------------------------------------------------
// GET /my/agents?edit=<id>&cut=<id>
// --------------------------------------------------------------------------

/// What is open in place on one agent's card.
#[derive(Default)]
struct Open<'a> {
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
}

fn agent_card(st: &AppState, session: &Session, agent: &Agent, history: &[HistoryRow], open: &Open<'_>) -> Result<Value, AppError> {
    let handle = session.account.handle.as_deref().unwrap_or_default();
    let selling = agent.kind == limits::SELLING;
    let cut_off = agent.state == AGENT_CUT_OFF;
    let mine: Vec<&HistoryRow> = history.iter().filter(|h| h.agent_id == Some(agent.id)).collect();
    // When it was paused or cut off: the newest such line of its history.
    let since = |what: &str| mine.iter().find(|h| h.what == what).map(|h| when(h.at)).unwrap_or_else(|| when(agent.updated_at));
    let shown = limits::shown_all(&agent.kind, &agent.limits);
    let opened = if open.agent_id == Some(agent.id) { open.what } else { "" };
    let mut values = shown.clone();
    if let (true, Some(typed)) = (!opened.is_empty(), open.typed) {
        for field in limits::fields(&agent.kind) {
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
        "selling": selling,
        "paused": agent.paused && !cut_off,
        "cut_off": cut_off,
        "cut_off_there": cut_off && mine.iter().any(|h| h.what == "Cut off" && h.by.is_empty()),
        "since": if cut_off { since("Cut off") } else { since("Paused") },
        "href": format!("/agents/{handle}/{}", agent.name),
        "limits": shown,
        "values": values,
        "open": opened,
        "error": if opened.is_empty() { "" } else { open.error },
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

async fn page(st: &AppState, session: &Session, open: Open<'_>, status: StatusCode) -> Response {
    let build = async {
        let account = &session.account;
        let standing = Standing::load(st, account.id)?;
        let agents = st.store.agents(account.id)?;
        let history = st.store.history(account.id)?;
        let cards: Vec<Value> = agents.iter().map(|a| agent_card(st, session, a, &history, &open)).collect::<Result<_, _>>()?;
        let mut vars = Map::new();
        vars.insert("csrf".into(), json!(session.csrf));
        vars.insert("agents".into(), json!(cards));
        vars.insert("any_running".into(), json!(agents.iter().any(|a| a.state == AGENT_CONNECTED && !a.paused)));
        vars.insert("apps".into(), json!(st.store.account_apps(session.account.id, st.now())?.join(", ")));
        vars.insert("ceiling".into(), json!(standing.ceiling().map(limits::dollars)));
        vars.insert("default_ceiling".into(), json!(limits::dollars(manager::DEFAULT_CEILING_CENTS)));
        vars.insert("paymaster".into(), json!(paymaster_name(st).await));
        vars.insert("ceiling_use".into(), crate::pay_pages::ceiling_use_vars(st, account.id).await);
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
        vars.insert("connect_origin".into(), json!(st.config.origin));
        let screen = screens::by_route(MY_AGENTS);
        st.views.page(screen.template, screen.title, nav_for(st, "agents", Some(session)), &st.config.origin, vars)
    };
    match build.await {
        Ok(body) => (status, Html(body)).into_response(),
        Err(e) => AppError::into_response(e),
    }
}

#[derive(Deserialize)]
pub struct OpenQuery {
    pub edit: Option<i64>,
    pub cut: Option<i64>,
}

pub async fn my_agents(State(st): State<Shared>, cookies: Cookies, Query(q): Query<OpenQuery>) -> Response {
    let session = match person(&st, &cookies, MY_AGENTS) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let open = match (q.edit, q.cut) {
        (Some(id), _) => Open { agent_id: Some(id), what: "edit", ..Open::default() },
        (None, Some(id)) => Open { agent_id: Some(id), what: "cut", ..Open::default() },
        _ => Open::default(),
    };
    page(&st, &session, open, StatusCode::OK).await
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
    // Only the person's own agent, and never one already removed.
    let agent = match st.store.agent(id) {
        Ok(Some(agent)) if agent.account_id == session.account.id && agent.state != AGENT_REMOVED => agent,
        Ok(_) => return AppError::NotFound.into_response(),
        Err(e) => return AppError::from(e).into_response(),
    };
    let result = match action.as_str() {
        "limits" => return change_limits(&st, &session, &agent, &form).await,
        "pause" => set_paused(&st, &session, &agent, true),
        "resume" => set_paused(&st, &session, &agent, false),
        "cut-off" => match form.get("sure").map(String::as_str) {
            Some("1") => return cut_off(&st, &session, &agent).await,
            // Cutting off is final, so it is asked once more, in the page.
            _ => return redirect(&format!("{MY_AGENTS}?cut={id}")),
        },
        "remove" => return remove(&st, &session, &agent).await,
        _ => Err(AppError::NotFound),
    };
    match result {
        Ok(()) => redirect(MY_AGENTS),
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
        return redirect(MY_AGENTS);
    }
    let new = match limits::from_form(&agent.kind, form) {
        Ok(new) => new,
        Err(reason) => {
            let open = Open { agent_id: Some(agent.id), what: "edit", typed: Some(form), error: &reason, ..Open::default() };
            return page(st, session, open, StatusCode::UNPROCESSABLE_ENTITY).await;
        }
    };
    let changes = limits::changes(&agent.kind, &agent.limits, &new);
    let confirmed = form.get("confirmed").map(String::as_str) == Some("1");
    let (raises, lowers): (Vec<&limits::Change>, Vec<&limits::Change>) = changes.iter().partition(|c| c.raises);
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
        return redirect(MY_AGENTS);
    }
    let open = Open {
        agent_id: Some(agent.id),
        what: "confirm",
        typed: Some(form),
        sentence: limits::sentence(&agent.display, &raises),
        lowered: !lowers.is_empty(),
        ..Open::default()
    };
    // Drawn from the store again, so the lowered limits show as applied.
    page(st, session, open, StatusCode::OK).await
}

const REGISTRY_DOWN: &str = "Your identity provider could not be reached. Nothing changed. Try again in a moment.";

/// Cut an agent off: its registration is retired at the person's registry,
/// which stops it at every audience. Final: it cannot be resumed, and its
/// name cannot be connected again.
async fn cut_off(st: &AppState, session: &Session, agent: &Agent) -> Response {
    if agent.state != AGENT_CONNECTED {
        return redirect(MY_AGENTS);
    }
    if let Err(detail) = manager::retire(st, &owner(st, session), agent).await {
        tracing::warn!(agent = %agent.identity, "retiring failed: {detail}");
        let open = Open { agent_id: Some(agent.id), what: "cut", error: REGISTRY_DOWN, ..Open::default() };
        return page(st, session, open, StatusCode::BAD_GATEWAY).await;
    }
    let done = (|| -> Result<(), AppError> {
        if st.store.set_agent_state(agent.id, AGENT_CUT_OFF)? {
            st.store.add_history(session.account.id, Some(agent.id), "Cut off", "", &by(session))?;
        }
        Ok(())
    })();
    match done {
        Ok(()) => redirect(MY_AGENTS),
        Err(e) => e.into_response(),
    }
}

/// Remove an agent from the list. One still connected is retired at the
/// registry first, so nothing is left there that could act.
async fn remove(st: &AppState, session: &Session, agent: &Agent) -> Response {
    match remove_agent(st, &owner(st, session), agent, &by(session)).await {
        Ok(true) => redirect(MY_AGENTS),
        Ok(false) => {
            let open = Open { agent_id: Some(agent.id), what: "error", error: REGISTRY_DOWN, ..Open::default() };
            page(st, session, open, StatusCode::BAD_GATEWAY).await
        }
        Err(e) => e.into_response(),
    }
}

/// Retire an agent at the registry if it is still connected, then mark it
/// removed (`owner`: the person's identity). `false` when the registry could
/// not be reached: nothing changed. Also the e2e harness's hook (`test_hooks.rs`).
pub(crate) async fn remove_agent(st: &AppState, owner: &str, agent: &Agent, by: &str) -> Result<bool, AppError> {
    if agent.state == AGENT_CONNECTED {
        if let Err(detail) = manager::retire(st, owner, agent).await {
            tracing::warn!(agent = %agent.identity, "retiring failed: {detail}");
            return Ok(false);
        }
    }
    if st.store.set_agent_state(agent.id, AGENT_REMOVED)? {
        st.store.add_history(agent.account_id, Some(agent.id), "Removed", "", by)?;
    }
    Ok(true)
}

fn owner(st: &AppState, session: &Session) -> String {
    format!("{}@{}", session.account.handle.as_deref().unwrap_or_default(), st.config.handle_domain)
}

// --------------------------------------------------------------------------
// Settings: "What Dulybound may do for you"
// --------------------------------------------------------------------------

/// One of the two things, as the section shows it. `state`: `none` (never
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
pub(crate) async fn allowed_vars(st: &AppState, session: &Session) -> Result<Value, AppError> {
    let standing = Standing::load(st, session.account.id)?;
    let registry = [&standing.record, &standing.relay, &standing.paymaster].into_iter().flatten().find_map(manager::registry_of);
    let (idp, idp_href) = match &registry {
        Some(origin) => (crate::config::host_of_origin(origin), manager::account_page(origin)),
        None => (session.issuer.clone(), format!("https://{}", session.issuer)),
    };
    // The ceiling is shown as it was allowed, even once withdrawn.
    let ceiling = standing
        .paymaster
        .as_ref()
        .and_then(|g| g.cap.as_ref())
        .and_then(|c| c["amount"].as_str())
        .and_then(limits::parse_money)
        .map(limits::dollars);
    Ok(json!({
        "idp": idp,
        "idp_href": idp_href,
        "paymaster": paymaster_name(st).await,
        "agents": thing(standing.record.as_ref()),
        "money": thing(standing.paymaster.as_ref()),
        "ceiling": ceiling,
    }))
}

// --------------------------------------------------------------------------
// POST /settings/grants/withdraw   (form: csrf, which = agents | money)
// Marks it withdrawn here: Dulybound stops using it at once. The grant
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
    let (audiences, what): (Vec<&str>, &str) = match form.get("which").map(String::as_str) {
        Some("agents") => (
            vec![st.config.record_audience.as_str(), st.config.relay_audience.as_str()],
            "Managing agents and deals withdrawn",
        ),
        Some("money") => (vec![st.config.paymaster.as_str()], "Paying for deals withdrawn"),
        _ => return AppError::BadRequest("which is agents or money".into()).into_response(),
    };
    let done = (|| -> Result<(), AppError> {
        st.forget_status(session.account.id);
        if st.store.withdraw_grants(session.account.id, &audiences, "here")? > 0 {
            st.store.add_history(session.account.id, None, what, "Here, in Settings.", &by(&session))?;
        }
        Ok(())
    })();
    match done {
        Ok(()) => redirect("/settings"),
        Err(e) => e.into_response(),
    }
}
