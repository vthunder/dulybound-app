//! What is private about a deal goes some time after it is over: 30 days if
//! nothing was charged, 130 if something was (dulybound-core `docs/data.md`).
//! The record deletes its own, and says which deals are gone; what is kept of
//! them here goes with it ([`run`]). Two weeks before, the person is told by
//! mail, and can download it until then.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tower_cookies::Cookies;

use crate::config::days;
use crate::error::AppError;
use crate::indexer::IndexError;
use crate::lookups::{self, Which};
use crate::mail::simple_html;
use crate::public;
use crate::record;
use crate::routes::{person, AppState, Shared};

/// How long before it goes the person is told.
pub const TOLD_DAYS: u64 = 14;
/// As long as the record keeps a deal that was charged. Only for one whose
/// agent has not said until when: the record's word is what deletes.
const CHARGED_DAYS: u64 = 130;
/// The record keeps every deal at least this long after it is over.
const LEAST_DAYS: u64 = 30;
/// The most the record answers for at once.
const AT_ONCE: usize = 200;

/// What an hour brings: learns when deals go, tells people, and lets go.
pub async fn run(st: &AppState) {
    if let Err(e) = learn(st).await {
        tracing::error!("when deals are deleted: {e}");
    }
    match tell(st) {
        Ok(0) => {}
        Ok(n) => tracing::info!("{n} people told that a deal's details are to be deleted"),
        Err(e) => tracing::error!("telling people of a deal's end: {e}"),
    }
    match let_go(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("the private data of {n} deals deleted, as at the record"),
        Err(e) => tracing::error!("letting go of deals that are over: {e}"),
    }
}

/// An agent says when a deal goes once it has seen it end. One nobody has
/// used since has not: then the index says when it was paid.
async fn learn(st: &AppState) -> Result<(), AppError> {
    let now = st.now();
    let ids = st.store.shares_without_end(now - days(1), lookups::MOST_A_PASS)?;
    let rows = lookups::deals(st, ids.iter().map(String::as_str), Which::Due).await;
    for (id, row) in &rows {
        let row = match row {
            Ok(row) => row,
            // Not approved yet, or never: asked again in a day.
            Err(IndexError::NotFound) => &Value::Null,
            Err(_) => continue,
        };
        let ended = match record::text(row, "state") {
            "paid" => record::time(row, "paid_time"),
            "settled" => record::time(row, "settled_time"),
            _ => None,
        };
        st.store.share_ends(id, ended.map(|at| at + days(CHARGED_DAYS)), now)?;
    }
    Ok(())
}

fn tell(st: &AppState) -> Result<usize, AppError> {
    let now = st.now();
    let due = st.store.shares_ending(now, now + days(TOLD_DAYS))?;
    for d in &due {
        let Some(account) = st.store.get_account(d.account_id)? else { continue };
        let name = st.store.agent(d.agent_id)?.map(|a| a.display).unwrap_or_else(|| "your agent".into());
        let n = record::deal_number(st.store.deal_numbers(&[d.deal.as_str()])?[0]);
        let on = record::day_long(Some(d.kept_until));
        // Nothing the other side wrote goes into a mail of Dulybound's.
        let subject = format!("The details of deal {n} are deleted on {on}");
        let paragraphs = vec![
            format!("Deal {n}, which {name} made for you, is over. On {on} its details are deleted, for both sides: the terms, the work, the notes and the messages in it."),
            "If you want to keep them, download them before then. What is public about the deal stays, and so does its effect on anyone\u{2019}s rating.".to_string(),
        ];
        let link = format!("{}/my/deals/{n}", st.config.origin);
        let text = format!("{}\n\nSee the deal: {link}\n", paragraphs.join("\n\n"));
        let html = simple_html(&paragraphs, ("See the deal", &link), &[]);
        st.store.tell_of_end(d, &account.address, &subject, &text, &html, now)?;
    }
    if !due.is_empty() {
        st.mail_wake.notify_one();
    }
    Ok(due.len())
}

/// Asks the record which of the deals kept here are gone.
async fn let_go(st: &AppState) -> Result<usize, AppError> {
    let now = st.now();
    let (mut after, mut n) = (String::new(), 0);
    loop {
        let ids = st.store.deals_kept(&after, now - days(LEAST_DAYS), AT_ONCE)?;
        let Some(last) = ids.last() else { break };
        after.clone_from(last);
        let asked = st.http.post(format!("{}/v1/gone", st.config.record_url)).timeout(Duration::from_secs(20)).json(&json!({ "deals": ids })).send().await;
        let said: Value = match asked.and_then(reqwest::Response::error_for_status) {
            Ok(said) => said.json().await.map_err(|e| AppError::Internal(format!("the record's answer: {e}")))?,
            Err(e) => {
                tracing::warn!("the record does not say which deals are gone: {}", e.without_url());
                break;
            }
        };
        // Only what was asked about.
        for id in said["gone"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|id| ids.iter().any(|i| i == id)) {
            st.store.let_go_of_deal(id, now)?;
            n += 1;
        }
    }
    Ok(n)
}

/// What the deal's page says about it.
pub fn words(st: &AppState, account_id: i64, deal: &str, n: &str, any: bool) -> Result<Value, AppError> {
    let gone = st.store.deal_gone(deal)?;
    let until = st.store.share_kept_until(account_id, deal)?;
    Ok(json!({
        "gone": gone.map(|t| record::day_long(Some(t))),
        "until": until.map(|t| record::day_long(Some(t))),
        "download": any.then(|| format!("/my/deals/{n}/download")),
    }))
}

// GET /my/deals/:n/download
/// All that is kept here of a deal of the person's, as one file.
pub async fn download(State(st): State<Shared>, cookies: Cookies, Path(n): Path<String>) -> Response {
    let session = match person(&st, &cookies, &format!("/my/deals/{n}")) {
        Ok(s) => s,
        Err(away) => return away,
    };
    let found = (|| {
        let (number, id) = public::agreement_of(&st, &n).ok()?;
        // Only what this person's own agents sent.
        let opened = crate::sharing::open(&st, session.account.id, &id).ok()?;
        opened.any().then_some((number, id, opened))
    })();
    let Some((number, id, opened)) = found else { return AppError::NotFound.into_response() };
    // What is public of it, if the index answers.
    let mut rows: HashMap<String, _> = lookups::deals(&st, [id.as_str()], Which::Now).await;
    let public = rows.remove(&id).and_then(Result::ok);
    let shown = record::deal_number(number);
    let file = json!({ "deal": id, "number": shown, "terms": opened.terms, "entries": opened.entries, "public": public });
    let headers = [
        (header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"dulybound-deal-{number}.json\"")),
        (header::CACHE_CONTROL, "no-store".to_string()),
    ];
    (headers, serde_json::to_string_pretty(&file).unwrap_or_default()).into_response()
}
