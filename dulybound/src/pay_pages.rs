//! The Paymaster section of Settings, the page it opens, and the money on
//! My agents and on a connect request.
//!
//! All of it is what the paymaster says of the person's account
//! (`POST /api/accounts/status`, under the grant Dulybound holds), beside
//! Dulybound's own ledger for each agent's budget. Dulybound shows the
//! paymaster's own page for payment and payout details and never sees what
//! is typed into it. The ceiling is changed only by a trip to the wallet.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Form;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::limits;
use crate::manager::{self, Standing};
use crate::money::{self, PayAccount};
use crate::paymaster::{AccountStatus, PayError};
use crate::record;
use crate::requests::pct;
use crate::routes::{check_csrf, html, nav_for, person, AppState, Shared};
use crate::store::{Agent, Session, AGENT_CONNECTED};

const PAGE: &str = "/settings/paymaster";

/// The stamp on the paymaster's card: what the account can do.
fn stamp(status: &AccountStatus) -> &'static str {
    match (status.can_pay, status.can_be_paid) {
        (true, true) => "Ready",
        (true, false) => "Ready to pay",
        (false, true) => "Ready to be paid",
        (false, false) => "Not set up",
    }
}

/// The paymaster's card: `state` is `known` (the paymaster answered),
/// `no_ceiling` (Dulybound holds nothing usable there), `not_accepted` (the
/// paymaster would not take what Dulybound holds) or `unreachable`.
pub(crate) async fn card_vars(st: &AppState, session: &Session) -> Result<Value, AppError> {
    let standing = Standing::load(st, session.account.id)?;
    let listing = st.paymaster.listing().await.ok();
    let name = match &listing {
        Some(listing) => listing.name().to_string(),
        None => crate::config::host_of_origin(&st.config.paymaster),
    };
    let mut card = json!({
        "name": name,
        "identity": listing.as_ref().map(|l| l.identity.clone()).unwrap_or_default(),
        "fee": listing.as_ref().and_then(|l| l.fee).map(limits::dollars),
        "state": "unreachable",
        "tried": record::day_time(Some(st.now())).to_uppercase(),
        "since": standing.paymaster.as_ref().map(|g| record::day_year(Some(g.allowed_at))).unwrap_or_default(),
        "stamp": "", "ready": false, "can_pay": false, "can_be_paid": false, "setup": "Set up",
        "ceiling": null, "used": "", "left": "", "used_pct": 0, "resets": "",
        "withdrawn": standing.paymaster.as_ref().is_some_and(|g| g.withdrawn_at.is_some()),
    });
    match money::pay_account(st, session.account.id, &standing).await {
        PayAccount::NoCeiling => card["state"] = json!("no_ceiling"),
        PayAccount::NotAccepted(_) => card["state"] = json!("not_accepted"),
        PayAccount::Unreachable(_) => {}
        PayAccount::Known(status) => {
            card["state"] = json!("known");
            card["stamp"] = json!(stamp(&status));
            card["ready"] = json!(status.can_pay || status.can_be_paid);
            card["can_pay"] = json!(status.can_pay);
            card["can_be_paid"] = json!(status.can_be_paid);
            card["setup"] = json!(match (status.can_pay, status.can_be_paid) {
                (false, false) => "Set up",
                (false, true) => "Add a payment method",
                (true, false) => "Set up payouts",
                (true, true) => "Change payment or payout details",
            });
            if let Some(c) = &status.ceiling {
                card["ceiling"] = json!(limits::dollars(c.amount));
                card["used"] = json!(limits::dollars(c.used));
                card["left"] = json!(limits::dollars(c.left()));
                card["used_pct"] = json!(pct(c.used, c.amount));
                card["resets"] = json!(c.resets_at.map(|t| record::day_long(Some(t))).unwrap_or_default());
            }
        }
    }
    Ok(card)
}

async fn render(st: &AppState, session: &Session, mut vars: Map<String, Value>) -> Response {
    let build = async {
        vars.insert("csrf".into(), json!(session.csrf));
        vars.insert("pay".into(), card_vars(st, session).await?);
        vars.insert("allowed".into(), crate::my_agents::allowed_vars(st, session).await?);
        for (key, default) in [("view", json!("card")), ("setup_url", json!("")), ("minutes", json!(10)), ("updated", json!(false)), ("error", json!(""))] {
            vars.entry(key.to_string()).or_insert(default);
        }
        st.views.page("pages/paymaster.html", crate::screens::by_route(PAGE).title, nav_for("settings", Some(session)), &st.config.origin, vars)
    };
    html(build.await)
}

// --------------------------------------------------------------------------
// GET /settings/paymaster?done=1
// The account as the paymaster reports it, and the way to change the
// ceiling. `done`: back from the paymaster's page, so it is asked afresh.
// --------------------------------------------------------------------------
pub async fn paymaster_page(State(st): State<Shared>, cookies: Cookies, Query(q): Query<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, PAGE) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let mut vars = Map::new();
    if q.contains_key("done") {
        st.forget_status(session.account.id);
        vars.insert("updated".into(), json!(true));
    }
    render(&st, &session, vars).await
}

// --------------------------------------------------------------------------
// POST /settings/paymaster/setup   (form: csrf)
// Asks the paymaster for the person's one-time setup link and shows its page
// in a frame (with a link to open it in a new tab, for a paymaster that does
// not let itself be framed here). The link is never stored.
// --------------------------------------------------------------------------
pub async fn setup(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, PAGE) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let standing = match Standing::load(&st, session.account.id) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let mut vars = Map::new();
    let name = crate::my_agents::paymaster_name(&st).await;
    let failed = |why: String| {
        let mut vars = Map::new();
        vars.insert("error".into(), json!(why));
        vars
    };
    match standing.money() {
        None => vars = failed(format!("Dulybound may not use your account at {name}. Allow a ceiling first.")),
        Some(grant) => {
            let presentation = match manager::paymaster_presentation(&st, grant) {
                Ok(p) => p,
                Err(e) => return e.into_response(),
            };
            match st.paymaster.setup(&presentation).await {
                Ok(setup) => {
                    // Whatever the person does there changes the account.
                    st.forget_status(session.account.id);
                    vars.insert("view".into(), json!("frame"));
                    vars.insert("setup_url".into(), json!(setup.setup_url));
                    vars.insert("minutes".into(), json!((setup.expires_in / 60).max(1)));
                }
                Err(PayError::Refused { error, detail, .. }) => {
                    tracing::warn!("the paymaster refused a setup link: {error}: {detail}");
                    st.forget_status(session.account.id);
                    vars = failed(format!("{name} did not give a setup page for your account. Allow a ceiling again, then try once more."));
                }
                Err(PayError::Unreachable(detail)) => {
                    tracing::warn!("the paymaster could not be asked for a setup link: {detail}");
                    vars = failed(format!("{name} is not answering. Nothing changed. Try again in a moment."));
                }
            }
        }
    }
    render(&st, &session, vars).await
}

// --------------------------------------------------------------------------
// Money on My agents and on a connect request
// --------------------------------------------------------------------------

/// "Budget used this month" for a hiring agent that is still connected.
pub(crate) fn budget_vars(st: &AppState, agent: &Agent) -> Result<Value, AppError> {
    if agent.kind != limits::HIRING || agent.state != AGENT_CONNECTED {
        return Ok(Value::Null);
    }
    let budget = limits::get(&agent.limits, "budget");
    let (used, month_ends) = money::budget_used(st, agent, st.now())?;
    Ok(json!({
        "used": limits::dollars(used),
        "of": limits::dollars(budget),
        "pct": pct(used, budget),
        "left": limits::dollars(budget.saturating_sub(used)),
        "until": record::day_long(Some(month_ends)),
    }))
}

/// The ceiling's use, for all agents together, when the paymaster can be read.
pub(crate) async fn ceiling_use_vars(st: &AppState, account_id: i64, standing: &Standing) -> Value {
    match money::pay_account(st, account_id, standing).await {
        PayAccount::Known(AccountStatus { ceiling: Some(c), .. }) => json!({
            "used": limits::dollars(c.used),
            "amount": limits::dollars(c.amount),
            "resets": c.resets_at.map(|t| record::day_long(Some(t))).unwrap_or_default(),
        }),
        _ => Value::Null,
    }
}

/// The stamp beside "Paid through" on a connect request: "Ready" when the
/// person's account can do what this kind of agent needs, else what is
/// missing. Empty when the paymaster cannot be read.
pub(crate) async fn paid_through_stamp(st: &AppState, account_id: i64, standing: &Standing, selling: bool) -> &'static str {
    match money::pay_account(st, account_id, standing).await {
        PayAccount::Known(status) => match (selling, status.can_pay, status.can_be_paid) {
            (true, _, true) | (false, true, _) => "Ready",
            (true, _, false) => "Set up payouts",
            (false, false, _) => "Add a payment method",
        },
        _ => "",
    }
}
