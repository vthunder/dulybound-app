//! Runtime configuration (all via env, with sensible local-dev defaults).

use std::path::PathBuf;

use browserid_core::keys::KeyPair;

#[derive(Clone, Debug)]
pub struct Config {
    /// Address to bind the HTTP server.
    pub bind: String,
    /// The site's public origin (e.g. "https://dulybound.org"), no trailing slash.
    pub origin: String,
    /// The domain of the handles this server issues (`handle@<handle domain>`),
    /// e.g. "users.dulybound.org". The same server answers for this host.
    pub handle_domain: String,
    /// The broker whose sign-in window the site opens, and the one fallback
    /// issuer accepted for addresses whose domain has no identity provider.
    pub broker_domain: String,
    /// Where the identity provider's signing key is kept (an ML-DSA-44 seed,
    /// browserid-core's stored-keypair JSON). Generated on first start.
    pub idp_key_file: PathBuf,
    /// Published as `contact` in the support document: where notices about
    /// changes to the `_browserid` record are sent.
    pub idp_contact: Option<String>,
    /// Path to the SQLite store.
    pub db_path: PathBuf,
    /// Base URL of the indexer the public pages read the record through
    /// (browserid-pay's `crates/indexer`), no trailing slash.
    pub indexer: String,
    /// Dev mode: templates, static files and sample data are read from the
    /// source tree on every request instead of from the copies in the binary,
    /// and the session cookie is not marked Secure (plain http on localhost).
    pub dev: bool,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
}

fn env_or(key: &str, default: impl Into<String>) -> String {
    std::env::var(key).unwrap_or_else(|_| default.into())
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            bind: env_or("DULYBOUND_BIND", "0.0.0.0:7895"),
            origin: env_or("DULYBOUND_ORIGIN", "http://localhost:7895")
                .trim_end_matches('/')
                .to_string(),
            handle_domain: env_or("DULYBOUND_HANDLE_DOMAIN", "users.dulybound.org").to_lowercase(),
            broker_domain: env_or("DULYBOUND_BROKER_DOMAIN", "browserid.me"),
            idp_key_file: std::env::var("DULYBOUND_IDP_KEY_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home().join(".dulybound").join("idp-key.json")),
            idp_contact: std::env::var("DULYBOUND_IDP_CONTACT").ok().filter(|c| !c.is_empty()),
            db_path: std::env::var("DULYBOUND_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home().join(".dulybound").join("dulybound.sqlite")),
            indexer: env_or("DULYBOUND_INDEXER", "https://index.dsp.fyi").trim_end_matches('/').to_string(),
            dev: std::env::var("DULYBOUND_DEV")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        }
    }

    fn scheme(&self) -> &str {
        if self.origin.starts_with("http://") {
            "http"
        } else {
            "https"
        }
    }

    /// The origin of the handle domain's host, with the site's scheme.
    pub fn handle_origin(&self) -> String {
        format!("{}://{}", self.scheme(), self.handle_domain)
    }

    /// The origin a sign-in must be addressed to, for a request that arrived
    /// with this `Host`: the handle domain's own origin on that host (the
    /// identity provider's page can sign a person in there), the site's
    /// otherwise.
    pub fn audience_for_host(&self, host: Option<&str>) -> String {
        match host {
            Some(h) if h.eq_ignore_ascii_case(&self.handle_domain) => self.handle_origin(),
            _ => self.origin.clone(),
        }
    }

    /// `scheme://host` of the broker: https, except on localhost (dev).
    pub fn broker_origin(&self) -> String {
        let d = &self.broker_domain;
        if d.starts_with("localhost") || d.starts_with("127.") {
            format!("http://{d}")
        } else {
            format!("https://{d}")
        }
    }

    /// The `Domain` of the session cookie. When the handle domain is a
    /// subdomain of the site's host (users.dulybound.org under dulybound.org)
    /// the cookie is set for the site's host and so reaches both; otherwise
    /// it is left host-only.
    pub fn cookie_domain(&self) -> Option<String> {
        let host_of = |s: &str| {
            let s = s.split("://").last().unwrap_or(s);
            s.split(':').next().unwrap_or(s).to_lowercase()
        };
        let site = host_of(&self.origin);
        let handles = host_of(&self.handle_domain);
        handles.ends_with(&format!(".{site}")).then_some(site)
    }
}

/// Load the identity provider's keypair, or generate and save one
/// (browserid-core's stored-keypair format: `{ "secret_key": "<base64url
/// 32-byte seed>" }`, the same file the broker and mingo write).
///
/// `DULYBOUND_IDP_SECRET` (the bare base64url seed) wins over the file: it
/// survives `dokku config:set` and needs no storage mount.
pub fn load_or_generate_keypair(path: &std::path::Path) -> anyhow::Result<KeyPair> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let from_seed = |secret: &str| -> anyhow::Result<KeyPair> {
        let seed = b64.decode(secret.trim())?;
        KeyPair::from_seed(&seed).map_err(|e| anyhow::anyhow!("invalid key seed: {}", e))
    };

    if let Ok(secret) = std::env::var("DULYBOUND_IDP_SECRET") {
        return from_seed(&secret);
    }
    if path.exists() {
        let contents = std::fs::read_to_string(path)?;
        let v: serde_json::Value = serde_json::from_str(&contents)?;
        let secret = v
            .get("secret_key")
            .and_then(|s| s.as_str())
            .ok_or_else(|| anyhow::anyhow!("key file missing secret_key"))?;
        from_seed(secret)
    } else {
        let kp = KeyPair::generate();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let secret = b64.encode(kp.secret_bytes());
        let json = serde_json::to_string_pretty(&serde_json::json!({ "secret_key": secret }))?;
        std::fs::write(path, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        tracing::info!("generated a new identity provider key at {}", path.display());
        Ok(kp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(origin: &str, handle_domain: &str) -> Config {
        Config {
            bind: String::new(),
            origin: origin.into(),
            handle_domain: handle_domain.into(),
            broker_domain: "browserid.me".into(),
            idp_key_file: PathBuf::from("/nonexistent"),
            idp_contact: None,
            db_path: PathBuf::from("/nonexistent"),
            indexer: "http://indexer.invalid".into(),
            dev: false,
        }
    }

    #[test]
    fn the_cookie_reaches_a_handle_domain_under_the_site() {
        assert_eq!(
            config("https://dulybound.org", "users.dulybound.org").cookie_domain().as_deref(),
            Some("dulybound.org")
        );
        assert_eq!(config("http://localhost:7895", "localhost:7895").cookie_domain(), None);
        assert_eq!(config("https://dulybound-staging.dsp.fyi", "users-staging.dsp.fyi").cookie_domain(), None);
        assert_eq!(config("https://bound.org", "users.dulybound.org").cookie_domain(), None);
    }

    #[test]
    fn the_audience_follows_the_host() {
        let c = config("https://dulybound.org", "users.dulybound.org");
        assert_eq!(c.audience_for_host(Some("dulybound.org")), "https://dulybound.org");
        assert_eq!(c.audience_for_host(Some("Users.Dulybound.org")), "https://users.dulybound.org");
        assert_eq!(c.audience_for_host(Some("elsewhere.example")), "https://dulybound.org");
        assert_eq!(c.audience_for_host(None), "https://dulybound.org");
        let dev = config("http://localhost:7895", "localhost:7895");
        assert_eq!(dev.handle_origin(), "http://localhost:7895");
    }

    #[test]
    fn a_generated_key_is_read_back() {
        let dir = std::env::temp_dir().join(format!("dulybound-key-{}", std::process::id()));
        let path = dir.join("nested").join("idp-key.json");
        let first = load_or_generate_keypair(&path).unwrap();
        let second = load_or_generate_keypair(&path).unwrap();
        assert_eq!(first.public_key().key_hash(), second.public_key().key_hash());
        std::fs::remove_dir_all(&dir).ok();
    }
}
