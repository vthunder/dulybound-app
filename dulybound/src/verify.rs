//! Verifying presentations: a person signing in, and an agent signed in as
//! itself.
//!
//! The sign-in page hands us the access presentation the broker's sign-in
//! window produced for the person's own address, addressed to this site's
//! origin. An agent's calls about money carry the agent's own presentation
//! for the same origin (browserid-pay agreement-v1, "The manager's route").
//! [`DnssecVerifier`] checks both the conformant way,
//! `browserid_rp::Verifier::verify_dnssec`: each issuer's keys are resolved
//! from its authenticated `_browserid` record, a hosted identity provider's
//! `host=` is honoured, an address's own domain is authoritative if it is an
//! issuer and otherwise the accepted fallback broker may vouch for it, and
//! the revocation references are checked fail-closed. What it reports is
//! read by [`Verified::sign_in`] or [`Verified::as_itself`].
//!
//! Verification sits behind [`PresentationVerifier`] so tests can boot the
//! router with a stub and no network.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use browserid_core::identity::identity_eq;
use browserid_core::StatusRef;
use browserid_dnssec::DnsFetcher;
use browserid_rp::{Verifier, KEEP_ISSUERS_MAX};

use crate::error::AppError;

/// The scope that lets a grantee act as itself (agreement-v1, "Signed in as itself").
pub const LOGIN_SCOPE: &str = "login";

/// A verified presentation.
#[derive(Debug, Clone)]
pub struct Verified {
    /// The grantor: the address the presentation certifies. For a person
    /// signing in, their own.
    pub address: String,
    /// The identity provider that confirmed it.
    pub issuer: String,
    /// The acting identity.
    pub grantee: String,
    /// The grant's scopes (for a managed agent, its agent record's).
    pub scopes: Vec<String>,
    /// Set for a managed agent's seven objects: the manager that passed the
    /// person's grant on.
    pub manager: Option<String>,
    /// Which of the acting identity's things it was: for an agent, its key's.
    pub holder: String,
    /// Where each certificate and grant in it may be revoked later.
    pub status_refs: Vec<StatusRef>,
}

impl Verified {
    /// A person signing in: their own grant to themselves, scoped to
    /// `login` (what a browser's sign-in presents) or to nothing. Anything
    /// else is a grant to act within other scopes, or for someone else (an
    /// agent's), not a person signing in. Agents' own addresses are kept out
    /// separately: the handle domain cannot sign in as a person.
    pub fn sign_in(self) -> Result<Self, String> {
        if self.manager.is_some() {
            return Err("a managed agent's presentation is not a person signing in".into());
        }
        if !identity_eq(&self.address, &self.grantee) {
            return Err(format!("a grant from {} to {} is not a person signing in", self.address, self.grantee));
        }
        if self.scopes.iter().any(|s| s != LOGIN_SCOPE) {
            return Err(format!("presentation is scoped ({:?}), not a sign-in", self.scopes));
        }
        Ok(self)
    }

    /// The acting identity, when this is an agent (or anyone) signed in as
    /// itself, as agreement-v1 defines it: no `pay:` scope, and the grant is
    /// the acting identity's own or carries `login`. A managed agent's seven
    /// objects are refused here: they carry its person's authority, passed on
    /// by its manager, not the agent signed in as itself.
    pub fn as_itself(&self) -> Result<&str, String> {
        if let Some(manager) = &self.manager {
            return Err(format!("a managed agent's presentation (manager {manager}) is its person's grant, not the agent signed in as itself"));
        }
        if let Some(pay) = self.scopes.iter().find(|s| s.starts_with("pay:")) {
            return Err(format!("the presentation carries '{pay}': it acts for its grantor"));
        }
        if !identity_eq(&self.address, &self.grantee) && !self.scopes.iter().any(|s| s == LOGIN_SCOPE) {
            return Err(format!("a grant from {} to {} without `login` is not {} signed in as itself", self.address, self.grantee, self.grantee));
        }
        Ok(&self.grantee)
    }
}

impl From<browserid_rp::VerifiedIdentity> for Verified {
    fn from(v: browserid_rp::VerifiedIdentity) -> Self {
        Verified {
            address: v.email,
            issuer: v.issuer,
            grantee: v.grantee,
            scopes: v.scopes,
            manager: v.manager,
            holder: v.holder.as_str().to_string(),
            status_refs: v.status_refs,
        }
    }
}

pub type VerifyFuture<'a> = Pin<Box<dyn Future<Output = Result<Verified, AppError>> + Send + 'a>>;

pub type RevokedFuture<'a> = Pin<Box<dyn Future<Output = Vec<StatusRef>> + Send + 'a>>;

pub trait PresentationVerifier: Send + Sync {
    /// Verify `presentation` (four objects, or a managed agent's seven) as
    /// addressed to `audience`. [`AppError::InvalidPresentation`] if it does
    /// not hold, [`AppError::Unavailable`] if that could not be told now.
    fn verify<'a>(&'a self, presentation: &'a str, audience: &'a str) -> VerifyFuture<'a>;

    /// Which of these are revoked now. One whose list cannot be read is not
    /// among them: it is asked about again the next time.
    fn revoked<'a>(&'a self, refs: &'a [StatusRef]) -> RevokedFuture<'a>;
}

/// The real thing: DNSSEC-rooted verification, with one accepted fallback
/// broker. The verifier of each audience is kept, and with it what it found
/// about issuers and the revocation lists it has read, for the five minutes
/// at most that each allows.
pub struct DnssecVerifier {
    broker_domain: String,
    dns: OnceLock<DnsFetcher>,
    verifiers: Mutex<HashMap<String, Arc<Verifier>>>,
}

impl DnssecVerifier {
    pub fn new(broker_domain: &str) -> Self {
        DnssecVerifier { broker_domain: broker_domain.into(), dns: OnceLock::new(), verifiers: Mutex::default() }
    }

    /// (The audiences are this server's own two.)
    fn verifier(&self, audience: &str) -> Arc<Verifier> {
        let mut verifiers = self.verifiers.lock().unwrap();
        let new = || Arc::new(Verifier::new(audience).accept_fallback(self.broker_domain.as_str()).keep_issuers(KEEP_ISSUERS_MAX));
        verifiers.entry(audience.into()).or_insert_with(new).clone()
    }

    fn dns(&self) -> Result<&DnsFetcher, String> {
        if let Some(dns) = self.dns.get() {
            return Ok(dns);
        }
        let dns = DnsFetcher::new().map_err(|e| format!("dns resolver: {e}"))?;
        Ok(self.dns.get_or_init(|| dns))
    }
}

/// The audience of the verifier that looks after open sessions: nothing is
/// presented to it.
const SESSIONS: &str = "";

impl PresentationVerifier for DnssecVerifier {
    fn verify<'a>(&'a self, presentation: &'a str, audience: &'a str) -> VerifyFuture<'a> {
        Box::pin(async move {
            let verified = self
                .verifier(audience)
                .verify_dnssec(presentation, self.dns().map_err(AppError::Internal)?)
                .await
                .map_err(|e| {
                    if !e.may_pass_later() {
                        return AppError::InvalidPresentation(e.to_string());
                    }
                    tracing::warn!("a presentation could not be checked: {e}");
                    AppError::Unavailable("The sign-in could not be checked just now. Try again in a moment.".into())
                })?;
            Ok(verified.into())
        })
    }

    fn revoked<'a>(&'a self, refs: &'a [StatusRef]) -> RevokedFuture<'a> {
        Box::pin(async move {
            let dns = match self.dns() {
                Ok(dns) => dns,
                Err(e) => {
                    tracing::warn!("{e}");
                    return Vec::new();
                }
            };
            // Read now, each once: these lists are not kept.
            let told = self.verifier(SESSIONS).revoked_now(refs, dns).await;
            refs.iter().zip(told).filter(|(_, revoked)| *revoked == Some(true)).map(|(r, _)| r.clone()).collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verified(grantor: &str, grantee: &str, scopes: &[&str], manager: Option<&str>) -> Verified {
        Verified {
            address: grantor.into(),
            issuer: "users.dulybound.test".into(),
            grantee: grantee.into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            manager: manager.map(String::from),
            holder: "br000000.x".into(),
            status_refs: Vec::new(),
        }
    }

    #[test]
    fn signed_in_as_itself_is_agreement_v1s_rule() {
        let agent = "ada+scout@users.dulybound.test";
        // Its own grant, or one carrying `login`: the agent itself.
        assert_eq!(verified(agent, agent, &[], None).as_itself(), Ok(agent));
        assert_eq!(verified("manager@dulybound.test", agent, &[LOGIN_SCOPE], None).as_itself(), Ok(agent));
        // Someone else's grant without `login` acts for that someone.
        assert!(verified("ada@users.dulybound.test", agent, &["action:post"], None).as_itself().is_err());
        // A `pay:` scope acts for the grantor, `login` or not.
        assert!(verified("ada@users.dulybound.test", agent, &[LOGIN_SCOPE, "pay:commit"], None).as_itself().is_err());
        assert!(verified(agent, agent, &["pay:setup"], None).as_itself().is_err());
        // A managed agent's seven objects are its person's authority, even with `login`.
        assert!(verified("ada@users.dulybound.test", agent, &[LOGIN_SCOPE], Some("manager@dulybound.test")).as_itself().is_err());
    }

    #[test]
    fn a_sign_in_is_unscoped_and_nobody_elses() {
        assert!(verified("ada@example.com", "ada@example.com", &[], None).sign_in().is_ok());
        // What a browser's sign-in presents: the person's own grant, `login`.
        assert!(verified("ada@example.com", "ada@example.com", &[LOGIN_SCOPE], None).sign_in().is_ok());
        assert!(verified("ada@example.com", "ada@example.com", &[LOGIN_SCOPE, "pay:commit"], None).sign_in().is_err());
        assert!(verified("ada@example.com", "bo@example.com", &[LOGIN_SCOPE], None).sign_in().is_err());
        assert!(verified("ada@example.com", "ada+x@example.com", &[], Some("m@example.com")).sign_in().is_err());
    }
}
