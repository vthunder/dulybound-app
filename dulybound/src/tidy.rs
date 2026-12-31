//! What nobody needs any more is deleted: codes, tokens, links and sessions
//! that ran out, apps that registered and were never allowed, and what agents
//! shared of deals that never came to be, or that were over long enough.

use std::time::Duration;

use crate::config::days;
use crate::routes::{AppState, Shared};

pub async fn tidy(st: &AppState) {
    match st.store.delete_expired(st.now(), days(st.config.caps.unused_client_days)) {
        Ok(0) => {}
        Ok(n) => tracing::info!("{n} expired codes, tokens, links, sessions and unused apps deleted"),
        Err(e) => tracing::error!("deleting what expired: {e}"),
    }
    crate::sharing::sweep(st).await;
    crate::letting_go::run(st).await;
}

/// [`tidy`], at the start and every hour. (What it deletes ran out a day ago
/// or more, so how often it runs does not matter much.)
pub async fn keep_tidying(st: Shared) {
    loop {
        tidy(&st).await;
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}
