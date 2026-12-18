//! The Paymaster section of Settings and its page, and the budget on My
//! agents.
//!
//! The paymaster holds the person's money, keeps their ceiling and pays for
//! their deals when the work is done. Dulybound shows who it is and where its
//! own pages are, and nothing of the account: the person sees that there.

use axum::extract::State;
use axum::response::Response;
use serde_json::{json, Map, Value};
use tower_cookies::Cookies;

use crate::error::AppError;
use crate::limits;
use crate::money;
use crate::paymaster;
use crate::record;
use crate::requests::pct;
use crate::routes::{html, nav_for, person, AppState, Shared};
use crate::store::{Agent, AGENT_CONNECTED};

const PAGE: &str = "/settings/paymaster";

/// The paymaster, as every page that names it draws it: who it is, its fee,
/// where the person's account is, and whether it moves real money.
pub(crate) async fn card_vars(st: &AppState) -> Value {
    let p = paymaster::listing(st).await;
    json!({
        "name": p.name(),
        "identity": p.identity,
        "fee": p.fee_words(),
        "pages": p.pages,
        "test": p.test,
        "hold": p.hold_secs.map(record::span),
    })
}

// --------------------------------------------------------------------------
// GET /settings/paymaster
// --------------------------------------------------------------------------
pub async fn paymaster_page(State(st): State<Shared>, cookies: Cookies) -> Response {
    let session = match person(&st, &cookies, PAGE) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let mut vars = Map::new();
    vars.insert("pay".into(), card_vars(&st).await);
    html(st.views.page("pages/paymaster.html", crate::screens::by_route(PAGE).title, nav_for(&st, "settings", Some(&session)), &st.config.origin, vars))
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
