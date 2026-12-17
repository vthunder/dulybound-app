//! The Paymaster section of Settings and its page, changing the ceiling,
//! adding test credit, and the money on My agents and on a connect request.
//!
//! The paymaster holds the person's money and pays for their deals when the
//! work is done (agreement-v2). What it says of the account (`POST
//! /api/accounts/status` under the grant Dulybound holds: the balance and
//! what needs the person) is shown on the Money page and in the banner at
//! the top of every signed-in page. The ceiling is Dulybound's own: lowered
//! here at once, raised past the grant's cap by a trip to the wallet.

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
use crate::paymaster::{Need, PayError};
use crate::record;
use crate::requests::pct;
use crate::routes::{check_csrf, encode_query_value, html, nav_for, person, redirect, AppState, Shared};
use crate::store::{Agent, Session, AGENT_CONNECTED};

const PAGE: &str = "/settings/paymaster";
const MONEY: &str = "/money";

/// The paymaster's card, one line: who holds the person's money. `state` is
/// `known` (the paymaster answered), `no_ceiling` (Dulybound holds nothing
/// usable there), `not_accepted` (the paymaster would not take what
/// Dulybound holds), `retired` (Dulybound holds an escrow grant, which must
/// be allowed again) or `unreachable`.
pub(crate) async fn card_vars(st: &AppState, session: &Session) -> Result<Value, AppError> {
    let standing = Standing::load(st, session.account.id)?;
    let listing = st.paymaster.listing().await.ok();
    let name = match &listing {
        Some(listing) => listing.name().to_string(),
        None => crate::config::host_of_origin(&st.config.paymaster),
    };
    let state = match money::pay_account(st, session.account.id, &standing).await {
        PayAccount::NoCeiling if standing.money_retired() => "retired",
        PayAccount::NoCeiling => "no_ceiling",
        PayAccount::NotAccepted(_) => "not_accepted",
        PayAccount::Unreachable(_) => "unreachable",
        PayAccount::Known(_) => "known",
    };
    Ok(json!({
        "name": name,
        "identity": listing.as_ref().map(|l| l.identity.clone()).unwrap_or_default(),
        "fee": listing.as_ref().and_then(|l| l.fee).map(limits::dollars),
        "state": state,
        "tried": record::day_time(Some(st.now())).to_uppercase(),
        "since": standing.paymaster.as_ref().map(|g| record::day_year(Some(g.allowed_at))).unwrap_or_default(),
    }))
}

/// One thing that needs the person, in words: the paymaster's own detail
/// (shown escaped), else a plain line for its kind, with the amount and the
/// date when it gives them.
pub(crate) fn need_words(n: &Need) -> String {
    let mut words = match n.detail.trim() {
        "" => match n.kind.as_str() {
            "add_funds" => "Add funds: a payment did not go through.".to_string(),
            "debt" => "You have an unpaid debt.".to_string(),
            "verify" => "Verify your account before a payout.".to_string(),
            _ => "Your paymaster needs you.".to_string(),
        },
        detail => detail.to_string(),
    };
    if let Some(amount) = n.amount {
        words.push_str(&format!(" {}.", limits::dollars(amount)));
    }
    if let Some(by) = n.deadline {
        words.push_str(&format!(" By {}.", record::day_time(Some(by))));
    }
    words
}

async fn render(st: &AppState, session: &Session, mut vars: Map<String, Value>) -> Response {
    let build = async {
        vars.insert("csrf".into(), json!(session.csrf));
        vars.insert("pay".into(), card_vars(st, session).await?);
        vars.insert("allowed".into(), crate::my_agents::allowed_vars(st, session).await?);
        vars.insert("ceiling".into(), ceiling_vars(st, session.account.id).await?);
        vars.entry("updated".to_string()).or_insert(json!(false));
        st.views.page("pages/paymaster.html", crate::screens::by_route(PAGE).title, nav_for(st, "settings", Some(session)), &st.config.origin, vars)
    };
    html(build.await)
}

// --------------------------------------------------------------------------
// GET /settings/paymaster
// Who holds the money, and the ceiling.
// --------------------------------------------------------------------------
pub async fn paymaster_page(State(st): State<Shared>, cookies: Cookies, Query(_q): Query<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, PAGE) {
        Ok(s) => s,
        Err(away) => return away,
    };
    render(&st, &session, Map::new()).await
}

/// The ceiling as the pages draw it, or null when Dulybound may not pay
/// (or the record cannot be read to count it).
pub(crate) async fn ceiling_vars(st: &AppState, account_id: i64) -> Result<Value, AppError> {
    let standing = Standing::load(st, account_id)?;
    Ok(match money::ceiling_now(st, account_id, &standing).await {
        Ok(Some(c)) => json!({
            "amount": limits::dollars(c.amount),
            "granted": limits::dollars(c.granted),
            "lowered": c.amount < c.granted,
            "used": limits::dollars(c.used()),
            "promised": limits::dollars(c.promised),
            "paid": limits::dollars(c.paid),
            "left": limits::dollars(c.left()),
            "used_pct": pct(c.used(), c.amount),
            "resets": record::day_long(Some(c.resets_at)),
        }),
        Ok(None) => Value::Null,
        Err(e) => {
            tracing::warn!("the ceiling could not be counted: {e:?}");
            Value::Null
        }
    })
}

// --------------------------------------------------------------------------
// POST /money/ceiling   (form: csrf, ceiling)
// Lowering (or setting it back up to the grant's cap) takes effect at once.
// A figure above the cap is a new grant: to the lead-in, with it filled in.
// --------------------------------------------------------------------------
pub async fn set_ceiling(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, MONEY) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let done = (|| -> Result<Response, AppError> {
        let Some(cents) = form.get("ceiling").and_then(|c| limits::parse_money(c)).filter(|c| *c > 0) else {
            return Ok(redirect("/money?ceiling=bad#ceiling"));
        };
        let standing = Standing::load(&st, session.account.id)?;
        let to_wallet = format!("/settings/allow?next={}&ceiling={}", encode_query_value(MONEY), limits::decimal(cents));
        let Some(granted) = standing.ceiling() else {
            return Ok(redirect(&to_wallet));
        };
        if cents > granted {
            return Ok(redirect(&to_wallet));
        }
        let was = st.store.ceiling(session.account.id)?.map_or(granted, |c| c.min(granted));
        if cents == granted {
            st.store.clear_ceiling(session.account.id)?;
        } else {
            st.store.set_ceiling(session.account.id, cents, st.now())?;
        }
        if cents != was {
            let verb = if cents < was { "lowered" } else { "raised" };
            let by = format!("@{}", session.account.handle.as_deref().unwrap_or_default());
            st.store.add_history(session.account.id, None, &format!("Ceiling {verb} to {} a month", limits::dollars(cents)), &format!("Was {} a month.", limits::dollars(was)), &by)?;
        }
        Ok(redirect("/money?ceiling=done#ceiling"))
    })();
    done.unwrap_or_else(IntoResponse::into_response)
}

// --------------------------------------------------------------------------
// POST /money/fund   (form: csrf, amount)
// Test credit, on a paymaster that offers it (`pay:fund`). The paymaster
// allows one a minute and never past its most; it says so if not.
// --------------------------------------------------------------------------
pub async fn fund(State(st): State<Shared>, cookies: Cookies, Form(form): Form<HashMap<String, String>>) -> Response {
    let session = match person(&st, &cookies, MONEY) {
        Ok(s) => s,
        Err(away) => return away,
    };
    if let Err(e) = check_csrf(&session, form.get("csrf").map(String::as_str)) {
        return e.into_response();
    }
    let back = |how: &str| redirect(&format!("/money?fund={how}#fund"));
    let Some(amount) = form.get("amount").and_then(|a| limits::parse_money(a)).filter(|a| *a > 0) else {
        return back("bad");
    };
    let by = format!("@{}", session.account.handle.as_deref().unwrap_or_default());
    match add_test_credit(&st, session.account.id, amount, &by).await {
        Ok(how) => back(how),
        Err(e) => e.into_response(),
    }
}

/// Ask the paymaster for test credit for an account, as `fund` does (and
/// the e2e harness's hook, `test_hooks.rs`): `done`, or why not (`not_allowed`,
/// `wait`, `most`, `refused`, `down`).
pub(crate) async fn add_test_credit(st: &AppState, account_id: i64, amount: u64, by: &str) -> Result<&'static str, AppError> {
    let standing = Standing::load(st, account_id)?;
    let Some(grant) = standing.money().filter(|g| g.carries(manager::PAY_FUND)) else {
        return Ok("not_allowed");
    };
    let presentation = manager::paymaster_presentation(st, grant)?;
    let answer = st.paymaster.fund(&presentation, amount).await;
    st.forget_status(account_id);
    Ok(match answer {
        Ok(_) => {
            let name = crate::my_agents::paymaster_name(st).await;
            st.store.add_history(account_id, None, &format!("Added {} of test credit", limits::dollars(amount)), &format!("At {name}."), by)?;
            "done"
        }
        Err(PayError::Refused { status: 429, .. }) => "wait",
        Err(PayError::Refused { error, detail, .. }) => {
            tracing::info!("the paymaster did not add test credit: {error}: {detail}");
            if error.contains("max") || error.contains("ceiling") || error.contains("limit") { "most" } else { "refused" }
        }
        Err(PayError::Unreachable(detail)) => {
            tracing::warn!("the paymaster could not be asked for test credit: {detail}");
            "down"
        }
    })
}

// --------------------------------------------------------------------------
// Money on My agents and on a connect request
// --------------------------------------------------------------------------

/// "Budget used this month" for a hiring agent that is still connected:
/// what was approved for it this month.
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

/// The ceiling's use, for all agents together.
pub(crate) async fn ceiling_use_vars(st: &AppState, account_id: i64) -> Value {
    ceiling_vars(st, account_id).await.unwrap_or(Value::Null)
}

/// The stamp beside "Paid through" on a connect request: "Ready" when the
/// person's account can do what this kind of agent needs, else what is
/// missing. Every account can be paid. Empty when the paymaster cannot be read.
pub(crate) async fn paid_through_stamp(st: &AppState, account_id: i64, standing: &Standing, selling: bool) -> &'static str {
    match money::pay_account(st, account_id, standing).await {
        PayAccount::Known(status) if selling || status.can_pay => "Ready",
        PayAccount::Known(_) => "Add funds",
        _ => "",
    }
}
