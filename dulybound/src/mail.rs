//! Email: an outbox in the database, and a sender.
//!
//! A message is written to the `outbox` table by whatever needs it sent (a
//! new request to a person, `requests.rs`) and is sent later by
//! [`deliver_due`], which the binary runs on a small background task
//! ([`run`]). So a sender that fails never fails, or slows, the call that
//! wanted the mail: the row stays and is tried again, less often each time.
//!
//! Two senders: [`ResendMailer`] posts to Resend's HTTP API
//! (`DULYBOUND_RESEND_KEY`, `DULYBOUND_MAIL_FROM`), and [`LogMailer`], used
//! when no key is set, writes the message to the log and sends nothing.
//! A message is plain text and a simple HTML copy of it: no images, and
//! nothing that reports back when it is opened.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::json;

use crate::routes::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

pub type MailFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

pub trait Mailer: Send + Sync {
    /// Send one message. The error is a detail for the log and the outbox.
    fn send<'a>(&'a self, mail: &'a Mail) -> MailFuture<'a>;
}

/// Sends nothing: the message goes to the log (no key configured).
pub struct LogMailer;

impl Mailer for LogMailer {
    fn send<'a>(&'a self, mail: &'a Mail) -> MailFuture<'a> {
        Box::pin(async move {
            tracing::info!(to = %mail.to, subject = %mail.subject, "mail (not sent: no DULYBOUND_RESEND_KEY)\n{}", mail.text);
            Ok(())
        })
    }
}

/// Resend's HTTP API: `POST https://api.resend.com/emails`, bearer key,
/// `{ from, to: [..], subject, text, html }`.
pub struct ResendMailer {
    key: String,
    from: String,
    endpoint: String,
    client: reqwest::Client,
}

pub const RESEND_ENDPOINT: &str = "https://api.resend.com/emails";

impl ResendMailer {
    pub fn new(key: &str, from: &str, client: reqwest::Client) -> Self {
        Self::at(RESEND_ENDPOINT, key, from, client)
    }

    /// The same sender against another endpoint (tests: a loopback server).
    pub fn at(endpoint: &str, key: &str, from: &str, client: reqwest::Client) -> Self {
        Self { key: key.to_string(), from: from.to_string(), endpoint: endpoint.to_string(), client }
    }
}

impl Mailer for ResendMailer {
    fn send<'a>(&'a self, mail: &'a Mail) -> MailFuture<'a> {
        Box::pin(async move {
            let body = json!({ "from": self.from, "to": [mail.to], "subject": mail.subject, "text": mail.text, "html": mail.html });
            let reply = self
                .client
                .post(&self.endpoint)
                .bearer_auth(&self.key)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("POST {}: {e}", self.endpoint))?;
            let status = reply.status();
            if status.is_success() {
                return Ok(());
            }
            let detail = reply.text().await.unwrap_or_default();
            Err(format!("POST {} -> {status}: {}", self.endpoint, detail.chars().take(300).collect::<String>()))
        })
    }
}

/// How many messages one pass sends.
const BATCH: u32 = 20;
/// After this many failed tries a message is left in the outbox, unsent.
pub const MAX_ATTEMPTS: i64 = 8;

/// How long to wait before trying a failed message again: one minute,
/// doubling, up to six hours.
pub fn backoff_secs(attempts_so_far: i64) -> i64 {
    (60_i64 << attempts_so_far.clamp(0, 9)).min(6 * 3600)
}

/// Send what is due in the outbox. Returns how many were sent.
pub async fn deliver_due(st: &AppState) -> usize {
    let now = st.now();
    let due = match st.store.due_mail(now, BATCH) {
        Ok(due) => due,
        Err(e) => {
            tracing::error!("outbox: {e}");
            return 0;
        }
    };
    let mut sent = 0;
    for row in due {
        if row.attempts >= MAX_ATTEMPTS {
            // Given up on: pushed far out, so it stops coming up, and kept.
            let _ = st.store.mail_failed(row.id, row.last_error.as_deref().unwrap_or("given up"), i64::MAX / 2);
            continue;
        }
        let mail = Mail { to: row.to_address.clone(), subject: row.subject.clone(), text: row.text.clone(), html: row.html.clone() };
        let outcome = match st.mailer.send(&mail).await {
            Ok(()) => st.store.mail_sent(row.id, st.now()).map(|()| sent += 1),
            Err(detail) => {
                tracing::warn!(outbox = row.id, attempts = row.attempts + 1, "mail not sent: {detail}");
                st.store.mail_failed(row.id, &detail, st.now() + backoff_secs(row.attempts))
            }
        };
        if let Err(e) = outcome {
            tracing::error!("outbox: {e}");
        }
    }
    sent
}

/// The background task: send what is due, then wait for new mail or half a
/// minute, whichever comes first. Never returns.
pub async fn run(st: crate::Shared) {
    loop {
        deliver_due(&st).await;
        tokio::select! {
            _ = st.mail_wake.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
    }
}

/// Text as the HTML copy carries it.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The HTML copy of a message: its paragraphs, and one link. No images, no
/// remote content, nothing that tracks.
pub fn simple_html(paragraphs: &[String], link: (&str, &str), after: &[String]) -> String {
    let p = |t: &String| format!("<p>{}</p>", escape(t));
    format!(
        "<!doctype html><html><body style=\"font-family: sans-serif; color: #141214; max-width: 34em\">{}<p><a href=\"{}\">{}</a></p>{}</body></html>",
        paragraphs.iter().map(p).collect::<String>(),
        escape(link.1),
        escape(link.0),
        after.iter().map(p).collect::<String>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_mail_is_tried_less_and_less_often() {
        assert_eq!(backoff_secs(0), 60);
        assert_eq!(backoff_secs(1), 120);
        assert_eq!(backoff_secs(5), 1920);
        assert_eq!(backoff_secs(20), 6 * 3600);
    }

    #[test]
    fn the_html_copy_is_plain() {
        let html = simple_html(&["Scout & <Examiner>".to_string()], ("See the request", "https://dulybound.test/requests/7"), &["Closes soon.".to_string()]);
        assert!(html.contains("<p>Scout &amp; &lt;Examiner&gt;</p>"));
        assert!(html.contains("<a href=\"https://dulybound.test/requests/7\">See the request</a>"));
        assert!(!html.contains("<img") && !html.contains("<script"));
    }
}
