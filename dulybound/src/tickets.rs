//! How the identity provider's page knows whose certificates to issue.
//!
//! The page (`/device-authorize`) is on the handle domain, and the session is
//! the site's alone: its cookie goes to no other host. So the page gets a
//! ticket, good for one person and ten minutes, held in the page's memory:
//!
//!   * for a presentation of the person's own address, made for the handle
//!     domain, which the sign-in window hands it; or
//!   * for a code from the site. The page goes to `/device-authorize/from-app`
//!     there with a challenge, the site sees who is signed in and comes back
//!     with a code, and the page trades it with the verifier it kept. (As
//!     PKCE: a code in a link somebody else made is worth nothing.)
//!
//! Neither signs the browser in, here or at the site, so a link can sign no
//! one in as somebody else. All of it is in memory: a restart asks again.

use std::collections::HashMap;
use std::sync::Mutex;

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower_cookies::Cookies;

use crate::error::{ApiError, AppError};
use crate::oauth::{hash, new_secret};
use crate::routes::{constant_time_eq, current_session, redirect, reject_handle_domain, AppState, Shared};
use crate::store::Account;

pub const TICKET_HEADER: &str = "x-dulybound-ticket";
const CODE_SECS: i64 = 60;
const TICKET_SECS: i64 = 10 * 60;

#[derive(Default)]
pub struct Tickets {
    /// Code (hashed) → account, challenge, when it runs out.
    codes: Mutex<HashMap<String, (i64, String, i64)>>,
    /// Ticket (hashed) → account, when it runs out.
    tickets: Mutex<HashMap<String, (i64, i64)>>,
}

impl Tickets {
    fn code(&self, account: i64, challenge: &str, now: i64) -> String {
        let code = new_secret();
        let mut codes = self.codes.lock().unwrap();
        codes.retain(|_, c| c.2 > now);
        codes.insert(hash(&code), (account, challenge.to_owned(), now + CODE_SECS));
        code
    }

    /// The account a code is for. It is used up, whatever the verifier.
    fn trade(&self, code: &str, verifier: &str, now: i64) -> Option<i64> {
        let (account, challenge, until) = self.codes.lock().unwrap().remove(&hash(code))?;
        let made = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        (until > now && constant_time_eq(&made, &challenge)).then_some(account)
    }

    fn ticket(&self, account: i64, now: i64) -> String {
        let ticket = new_secret();
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|_, t| t.1 > now);
        tickets.insert(hash(&ticket), (account, now + TICKET_SECS));
        ticket
    }

    fn holder(&self, ticket: &str, now: i64) -> Option<i64> {
        self.tickets.lock().unwrap().get(&hash(ticket)).filter(|t| t.1 > now).map(|t| t.0)
    }
}

/// The account a call's ticket is for.
pub(crate) fn ticket_account(st: &AppState, headers: &HeaderMap) -> Result<Account, AppError> {
    let ticket = headers.get(TICKET_HEADER).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let id = st.tickets.holder(ticket, st.now()).ok_or(AppError::NotAuthenticated)?;
    st.store.get_account(id)?.ok_or(AppError::NotAuthenticated)
}

#[derive(Deserialize)]
pub struct Asked {
    #[serde(default)]
    challenge: String,
}

// GET /device-authorize/from-app?challenge=   (on the site: the session's host)
// Back to the identity provider's page, always: with a code, or `signed_out`.
pub async fn from_app(State(st): State<Shared>, cookies: Cookies, Query(q): Query<Asked>) -> Result<Response, AppError> {
    if q.challenge.len() != 43 || !q.challenge.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err(AppError::BadRequest("This page is opened by the sign-in window. Start from there.".into()));
    }
    let answer = match current_session(&st, &cookies)? {
        Some(s) => format!("code={}", st.tickets.code(s.account.id, &q.challenge, st.now())),
        None => "signed_out=1".to_string(),
    };
    Ok(redirect(&format!("{}/device-authorize#{answer}", st.config.handle_origin())))
}

#[derive(Deserialize)]
pub struct TicketReq {
    presentation: Option<String>,
    code: Option<String>,
    verifier: Option<String>,
}

// POST /device-authorize/ticket  { presentation } | { code, verifier }
//   -> { ticket, identity }   (`identity`: null without a handle)
pub async fn ticket(State(st): State<Shared>, Json(req): Json<TicketReq>) -> Result<Json<Value>, ApiError> {
    let account = match (&req.presentation, &req.code, &req.verifier) {
        (Some(presentation), _, _) => {
            let verified = st
                .verifier
                .verify(presentation, &st.config.handle_origin())
                .await
                .and_then(crate::verify::Verified::sign_in)
                .map_err(AppError::InvalidPresentation)?;
            reject_handle_domain(&verified.address, &st.config.handle_domain)?;
            st.store.find_or_create_account(&verified.address)?
        }
        (None, Some(code), Some(verifier)) => {
            let id = st.tickets.trade(code, verifier, st.now()).ok_or(AppError::NotAuthenticated)?;
            st.store.get_account(id)?.ok_or(AppError::NotAuthenticated)?
        }
        _ => return Err(AppError::BadRequest("A presentation, or a code and its verifier.".into()).into()),
    };
    let identity = account.handle.as_ref().map(|h| format!("{h}@{}", st.config.handle_domain));
    Ok(Json(json!({ "ticket": st.tickets.ticket(account.id, st.now()), "identity": identity })))
}
