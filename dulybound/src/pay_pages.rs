//! The person's payment methods, and the budget on My agents.
//!
//! A person sees payment methods, on Money; a paymaster is who handles one.
//! Today there is one method, the one this server's paymaster offers. It
//! charges through its processor when the work is done; what a method holds
//! and its ceiling are on the paymaster's own pages, not here.

use axum::response::Response;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::limits;
use crate::money;
use crate::paymaster;
use crate::record;
use crate::requests::pct;
use crate::routes::{redirect, AppState};
use crate::store::{Agent, AGENT_CONNECTED};

/// The payment method, as every page that names it draws it: what a person
/// calls it, the paymaster that handles it and its fee, where it is managed,
/// and whether its card could be read.
/// `sandbox`: the person's switch. `here` says the method belongs on the
/// pages it shows: test money in the sandbox, real money out of it.
pub(crate) async fn card_vars(st: &AppState, sandbox: bool) -> Value {
    let p = paymaster::listing(st).await;
    json!({
        "method": p.method(),
        "known": p.known(),
        "name": p.name(),
        "identity": p.identity,
        "fee": p.fee_words(),
        "pages": p.pages,
        "test": p.test,
        "here": p.test == sandbox,
        "hold": p.hold_secs.map(record::span),
    })
}

// --------------------------------------------------------------------------
// GET /settings/paymaster
// --------------------------------------------------------------------------
/// The paymaster's page is gone: payment methods are on Money.
pub async fn paymaster_page() -> Response {
    redirect("/money")
}

// --------------------------------------------------------------------------
// Money on My agents
// --------------------------------------------------------------------------

/// "Budget used this month" for a hiring agent that is still connected:
/// what it signed for this month.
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
