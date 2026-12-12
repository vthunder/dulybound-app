//! Verifying the presentation a person signs in with.
//!
//! The sign-in page hands us the access presentation the broker's sign-in
//! window produced for the person's own address, addressed to this site's
//! origin. [`DnssecVerifier`] checks it the conformant way,
//! `browserid_rp::Verifier::verify_dnssec`: each issuer's keys are resolved
//! from its authenticated `_browserid` record, a hosted identity provider's
//! `host=` is honoured, an address's own domain is authoritative if it is an
//! issuer and otherwise the accepted fallback broker may vouch for it, and
//! the revocation references are checked fail-closed.
//!
//! Verification sits behind [`PresentationVerifier`] so tests can boot the
//! router with a stub and no network.

use std::future::Future;
use std::pin::Pin;

use browserid_dnssec::DnsFetcher;
use browserid_rp::Verifier;

/// A verified sign-in.
#[derive(Debug, Clone)]
pub struct Verified {
    /// The address the presentation certifies.
    pub address: String,
    /// The identity provider that confirmed it.
    pub issuer: String,
}

pub type VerifyFuture<'a> = Pin<Box<dyn Future<Output = Result<Verified, String>> + Send + 'a>>;

pub trait PresentationVerifier: Send + Sync {
    /// Verify `presentation` (`access_cert~assertion~warrant~config_cert`)
    /// as addressed to `audience`. The error is a detail for the log.
    fn verify<'a>(&'a self, presentation: &'a str, audience: &'a str) -> VerifyFuture<'a>;
}

/// The real thing: DNSSEC-rooted verification, with one accepted fallback broker.
pub struct DnssecVerifier {
    pub broker_domain: String,
}

impl PresentationVerifier for DnssecVerifier {
    fn verify<'a>(&'a self, presentation: &'a str, audience: &'a str) -> VerifyFuture<'a> {
        Box::pin(async move {
            let fetcher = DnsFetcher::new().map_err(|e| format!("dns resolver: {e}"))?;
            let verified = Verifier::new(audience)
                .accept_fallback(self.broker_domain.as_str())
                .verify_dnssec(presentation, &fetcher)
                .await
                .map_err(|e| format!("presentation invalid: {e:?}"))?;
            // A presentation with scopes is a grant to act within them (an
            // agent's), not a person signing in.
            if !verified.scopes.is_empty() {
                return Err(format!("presentation is scoped ({:?}), not a sign-in", verified.scopes));
            }
            Ok(Verified { address: verified.email, issuer: verified.issuer })
        })
    }
}
