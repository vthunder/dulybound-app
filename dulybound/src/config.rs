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
    /// The brokers, as origins, whose approval window may be given a
    /// service's own address (`handle+name`). Empty: the broker above.
    pub service_brokers: Vec<String>,
    /// Where the identity provider's signing key is kept (an ML-DSA-44 seed,
    /// browserid-core's stored-keypair JSON). Generated on first start.
    pub idp_key_file: PathBuf,
    /// Published as `contact` in the support document: where notices about
    /// changes to the `_browserid` record are sent.
    pub idp_contact: Option<String>,
    /// Path to the SQLite store.
    pub db_path: PathBuf,
    /// A parent domain of both the site and the handle domain to set the
    /// session cookie for, when neither is under the other
    /// (app.dulybound.org and users.dulybound.org share dulybound.org).
    pub cookie_parent: Option<String>,
    /// The session cookie's name. Staging under dulybound.org sets its own
    /// (production's cookie, set for dulybound.org, reaches it too).
    pub cookie_name: String,
    /// Base URL of the index the public pages read the record through
    /// (`dulybound-index`), no trailing slash.
    pub indexer: String,
    /// The manager's identity (`manager@<site domain>`): the grantee of what a
    /// person allows Dulybound to do. Its certs are issued by this server's
    /// identity provider key, so its domain publishes the same `_browserid`
    /// record as the handle domain.
    pub manager_identity: String,
    /// The provider that hosts the manager's domain, if one does
    /// (`https://idp.browserid.me`): the manager's certs then come from it,
    /// by the manager's registered key, and not from this server's own key.
    pub manager_provider: Option<String>,
    /// Where the manager's two keys are kept (authentication and
    /// authorization seeds). Generated on first start.
    pub manager_key_file: PathBuf,
    /// The record, as an audience: where agents write agreements.
    pub record_audience: String,
    /// The relay, as an audience: where agents message each other.
    pub relay_audience: String,
    /// The identity of the paymaster deals here are paid through. Its card on
    /// the record says the rest.
    pub paymaster: String,
    /// Where people see their account at it, while its card does not say.
    pub paymaster_pages: Option<String>,
    /// The adjudicator Dulybound runs (`DULYBOUND_ADJUDICATOR`; by default
    /// `adjudicator@` the paymaster's domain). A deal that names another is
    /// always put to the person.
    pub adjudicator: String,
    /// Resend API key for outgoing mail. Without one, mail is written to the
    /// log and not sent.
    pub resend_key: Option<String>,
    /// The `From` of outgoing mail.
    pub mail_from: String,
    /// Dev mode: templates, static files and sample data are read from the
    /// source tree on every request instead of from the copies in the binary,
    /// and the session cookie is not marked Secure (plain http on localhost).
    pub dev: bool,
    /// The key hosted agents' keys are sealed with (`DULYBOUND_AGENT_KEYS_KEY`,
    /// 64 hex characters). Without it no hosted agent can be made or run.
    pub agent_keys_key: Option<[u8; 32]>,
    /// What dulybound-mcp presents to turn a token into its agent
    /// (`DULYBOUND_MCP_SECRET`). Without it the internal call is refused.
    pub mcp_secret: Option<String>,
    /// The secret before this one (`DULYBOUND_MCP_SECRET_OLD`), good beside it
    /// while the two apps are changed over.
    pub mcp_secret_old: Option<String>,
    /// Where dulybound-mcp serves the hosted agents' tools, no trailing slash.
    pub mcp_origin: String,
    /// What the e2e harness presents to the test hooks (`test_hooks.rs`,
    /// `DULYBOUND_TEST_HOOKS_SECRET`). Without it there are no hooks; on an
    /// origin that is not staging, localhost or `.test` it is never taken.
    pub test_hooks_secret: Option<String>,
}

/// The staging sites, by host.
const STAGING_HOSTS: [&str; 2] = ["staging.dulybound.org", "dulybound-staging.dsp.fyi"];

/// Whether an origin may have test hooks: staging, this machine or `.test`,
/// never anything else.
pub fn test_hooks_allowed(origin: &str) -> bool {
    let host = host_of_origin(origin);
    let host = host.split(':').next().unwrap_or_default();
    STAGING_HOSTS.contains(&host) || host.ends_with(".test") || matches!(host, "localhost" | "127.0.0.1")
}

/// `adjudicator@` the domain of the paymaster.
fn adjudicator_beside(paymaster: &str) -> String {
    format!("adjudicator@{}", paymaster.trim().rsplit('@').next().unwrap_or_default())
}

/// 64 hex characters as 32 bytes.
pub fn key_from_hex(hex_key: &str) -> Option<[u8; 32]> {
    hex::decode(hex_key.trim()).ok()?.try_into().ok()
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
}

fn env_or(key: &str, default: impl Into<String>) -> String {
    std::env::var(key).unwrap_or_else(|_| default.into())
}

/// The host (with any port) of an origin: `https://dulybound.org` → `dulybound.org`.
pub fn host_of_origin(origin: &str) -> String {
    let rest = origin.split("://").last().unwrap_or(origin);
    rest.split('/').next().unwrap_or(rest).to_lowercase()
}

impl Config {
    pub fn from_env() -> Self {
        let origin = env_or("DULYBOUND_ORIGIN", "http://localhost:7895").trim_end_matches('/').to_string();
        let origin_for_hooks = origin.clone();
        Self {
            bind: env_or("DULYBOUND_BIND", "0.0.0.0:7895"),
            manager_identity: env_or("DULYBOUND_MANAGER", format!("manager@{}", host_of_origin(&origin))).to_lowercase(),
            manager_provider: std::env::var("DULYBOUND_PROVIDER").ok().map(|p| p.trim().trim_end_matches('/').to_string()).filter(|p| !p.is_empty()),
            manager_key_file: std::env::var("DULYBOUND_MANAGER_KEY_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home().join(".dulybound").join("manager-key.json")),
            record_audience: env_or("DULYBOUND_RECORD_AUDIENCE", "https://record.dulybound.org").trim_end_matches('/').to_string(),
            relay_audience: env_or("DULYBOUND_RELAY_AUDIENCE", "https://relay.dulybound.org").trim_end_matches('/').to_string(),
            paymaster: env_or("DULYBOUND_PAYMASTER", "paymaster@dulybound.org").trim().to_lowercase(),
            adjudicator: env_or("DULYBOUND_ADJUDICATOR", adjudicator_beside(&env_or("DULYBOUND_PAYMASTER", "paymaster@dulybound.org"))).trim().to_lowercase(),
            paymaster_pages: std::env::var("DULYBOUND_PAYMASTER_PAGES").ok().map(|p| p.trim().trim_end_matches('/').to_string()).filter(|p| !p.is_empty()),
            resend_key: std::env::var("DULYBOUND_RESEND_KEY").ok().filter(|k| !k.trim().is_empty()),
            mail_from: env_or("DULYBOUND_MAIL_FROM", format!("Dulybound <requests@{}>", host_of_origin(&origin))),
            origin,
            handle_domain: env_or("DULYBOUND_HANDLE_DOMAIN", "users.dulybound.org").to_lowercase(),
            broker_domain: env_or("DULYBOUND_BROKER_DOMAIN", "browserid.me"),
            service_brokers: env_or("DULYBOUND_SERVICE_BROKERS", "").split(',').map(|o| o.trim().trim_end_matches('/').to_lowercase()).filter(|o| !o.is_empty()).collect(),
            idp_key_file: std::env::var("DULYBOUND_IDP_KEY_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home().join(".dulybound").join("idp-key.json")),
            idp_contact: std::env::var("DULYBOUND_IDP_CONTACT").ok().filter(|c| !c.is_empty()),
            db_path: std::env::var("DULYBOUND_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home().join(".dulybound").join("dulybound.sqlite")),
            cookie_name: env_or("DULYBOUND_COOKIE_NAME", "dulybound_session"),
            cookie_parent: std::env::var("DULYBOUND_COOKIE_DOMAIN").ok().map(|d| d.trim().trim_start_matches('.').to_lowercase()).filter(|d| !d.is_empty()),
            indexer: env_or("DULYBOUND_INDEXER", "https://index.dulybound.org").trim_end_matches('/').to_string(),
            dev: std::env::var("DULYBOUND_DEV")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            agent_keys_key: std::env::var("DULYBOUND_AGENT_KEYS_KEY").ok().and_then(|k| {
                let key = key_from_hex(&k);
                if key.is_none() {
                    tracing::error!("DULYBOUND_AGENT_KEYS_KEY is not 64 hex characters: hosted agents are off");
                }
                key
            }),
            mcp_secret: std::env::var("DULYBOUND_MCP_SECRET").ok().filter(|s| s.trim().len() >= 32),
            mcp_secret_old: std::env::var("DULYBOUND_MCP_SECRET_OLD").ok().filter(|s| s.trim().len() >= 32),
            mcp_origin: env_or("DULYBOUND_MCP_ORIGIN", "https://mcp.dulybound.org").trim_end_matches('/').to_string(),
            test_hooks_secret: std::env::var("DULYBOUND_TEST_HOOKS_SECRET").ok().filter(|s| s.trim().len() >= 32).filter(|_| {
                let ok = test_hooks_allowed(&origin_for_hooks);
                if !ok {
                    tracing::error!("DULYBOUND_TEST_HOOKS_SECRET is set on {origin_for_hooks}: test hooks are only for staging; ignored");
                }
                ok
            }),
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

    /// The domain of the manager's identity: the issuer of its certs.
    pub fn manager_domain(&self) -> &str {
        self.manager_identity.rsplit('@').next().unwrap_or("")
    }

    /// The origins whose sign-in window may be handed a person's certs: the
    /// broker's, and the brokers that approve services. Any page can open
    /// the sign-in page with keys of its own, so no other origin gets them.
    pub fn wallet_origins(&self) -> Vec<String> {
        let mut origins = vec![self.broker_origin()];
        for o in &self.service_brokers {
            if !origins.contains(o) {
                origins.push(o.clone());
            }
        }
        origins
    }

    /// Whether a window at `origin` may be handed a person's certs.
    pub fn accepts_wallet(&self, origin: &str) -> bool {
        self.wallet_origins().iter().any(|o| o == origin)
    }

    /// Whether a window at `origin` may be given a service's own address.
    pub fn approves_services(&self, origin: &str) -> bool {
        match self.service_brokers.is_empty() {
            true => origin == self.broker_origin(),
            false => self.service_brokers.iter().any(|o| o == origin),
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
    /// the cookie is set for the site's host and so reaches both. Otherwise
    /// `DULYBOUND_COOKIE_DOMAIN`, if it is a parent of both (never guessed:
    /// a shared parent such as dsp.fyi hosts other apps); else host-only.
    pub fn cookie_domain(&self) -> Option<String> {
        let host_of = |s: &str| {
            let s = s.split("://").last().unwrap_or(s);
            s.split(':').next().unwrap_or(s).to_lowercase()
        };
        let site = host_of(&self.origin);
        let handles = host_of(&self.handle_domain);
        if handles.ends_with(&format!(".{site}")) {
            return Some(site);
        }
        let parent = self.cookie_parent.as_ref()?;
        let under = |h: &str| h.ends_with(&format!(".{parent}"));
        (parent.contains('.') && under(&site) && under(&handles)).then(|| parent.clone())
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
    let from_seed = key_from_seed;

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

fn key_from_seed(secret: &str) -> anyhow::Result<KeyPair> {
    use base64::Engine;
    let seed = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(secret.trim())?;
    KeyPair::from_seed(&seed).map_err(|e| anyhow::anyhow!("invalid key seed: {}", e))
}

/// The manager's two keys: the authentication key signs its calls to a
/// person's registry, the authorization (config) key signs agent records.
pub struct ManagerKeys {
    pub auth: KeyPair,
    pub config: KeyPair,
}

impl ManagerKeys {
    pub fn generate() -> Self {
        Self { auth: KeyPair::generate(), config: KeyPair::generate() }
    }
}

/// Load the manager's keys, or generate and save them: `{ "auth_key": …,
/// "config_key": … }`, each a base64url 32-byte seed, file mode 0600.
///
/// `DULYBOUND_MANAGER_SECRET` (`<auth seed>.<config seed>`) wins over the
/// file, as `DULYBOUND_IDP_SECRET` does for the identity provider's key.
/// Losing these keys loses nothing a person allowed: the certs are issued
/// again at start, and a grant names the manager's identity and holder, not
/// its keys.
pub fn load_or_generate_manager_keys(path: &std::path::Path) -> anyhow::Result<ManagerKeys> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    if let Ok(secret) = std::env::var("DULYBOUND_MANAGER_SECRET") {
        let (auth, config) = secret
            .trim()
            .split_once('.')
            .ok_or_else(|| anyhow::anyhow!("DULYBOUND_MANAGER_SECRET is not <auth seed>.<config seed>"))?;
        return Ok(ManagerKeys { auth: key_from_seed(auth)?, config: key_from_seed(config)? });
    }
    if path.exists() {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
        let seed = |name: &str| {
            v.get(name).and_then(|s| s.as_str()).ok_or_else(|| anyhow::anyhow!("manager key file missing {name}"))
        };
        return Ok(ManagerKeys { auth: key_from_seed(seed("auth_key")?)?, config: key_from_seed(seed("config_key")?)? });
    }
    let keys = ManagerKeys::generate();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let json = serde_json::to_string_pretty(&serde_json::json!({
        "auth_key": b64.encode(keys.auth.secret_bytes()),
        "config_key": b64.encode(keys.config.secret_bytes()),
    }))?;
    std::fs::write(path, json)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    tracing::info!("generated new manager keys at {}", path.display());
    Ok(keys)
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
            service_brokers: Vec::new(),
            idp_key_file: PathBuf::from("/nonexistent"),
            idp_contact: None,
            db_path: PathBuf::from("/nonexistent"),
            cookie_parent: None,
            cookie_name: "dulybound_session".into(),
            indexer: "http://indexer.invalid".into(),
            manager_identity: format!("manager@{}", host_of_origin(origin)),
            manager_provider: None,
            manager_key_file: PathBuf::from("/nonexistent"),
            record_audience: "https://record.test".into(),
            relay_audience: "https://relay.test".into(),
            paymaster: "paymaster@pay.test".into(),
            adjudicator: "adjudicator@dulybound.org".into(),
            paymaster_pages: None,
            resend_key: None,
            mail_from: "Dulybound <requests@dulybound.test>".into(),
            dev: false,
            agent_keys_key: None,
            mcp_secret: None,
            mcp_secret_old: None,
            mcp_origin: "https://mcp.dulybound.org".into(),
            test_hooks_secret: None,
        }
    }

    #[test]
    fn test_hooks_are_only_for_staging_and_this_machine() {
        for ok in ["https://staging.dulybound.org", "http://localhost:7895", "http://127.0.0.1:3000", "https://dulybound.test"] {
            assert!(test_hooks_allowed(ok), "{ok}");
        }
        for no in ["https://app.dulybound.org", "https://dulybound.org", "https://notstaging.dulybound.org", "https://staging.dulybound.org.evil.com"] {
            assert!(!test_hooks_allowed(no), "{no}");
        }
    }

    #[test]
    fn the_manager_is_named_at_the_site_domain() {
        let c = config("https://dulybound.org", "users.dulybound.org");
        assert_eq!((c.manager_identity.as_str(), c.manager_domain()), ("manager@dulybound.org", "dulybound.org"));
        assert_eq!(host_of_origin("http://localhost:7895"), "localhost:7895");
    }

    #[test]
    fn generated_manager_keys_are_read_back() {
        let dir = std::env::temp_dir().join(format!("dulybound-mkey-{}", std::process::id()));
        let path = dir.join("manager-key.json");
        let first = load_or_generate_manager_keys(&path).unwrap();
        let second = load_or_generate_manager_keys(&path).unwrap();
        assert_eq!(first.auth.public_key().key_hash(), second.auth.public_key().key_hash());
        assert_eq!(first.config.public_key().key_hash(), second.config.public_key().key_hash());
        assert_ne!(first.auth.public_key().key_hash(), first.config.public_key().key_hash());
        std::fs::remove_dir_all(&dir).ok();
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
        // Siblings: only a configured parent of both.
        let mut c = config("https://app.dulybound.org", "users.dulybound.org");
        assert_eq!(c.cookie_domain(), None);
        c.cookie_parent = Some("dulybound.org".into());
        assert_eq!(c.cookie_domain().as_deref(), Some("dulybound.org"));
        c.cookie_parent = Some("example.org".into());
        assert_eq!(c.cookie_domain(), None, "not a parent of both");
        c.cookie_parent = Some("org".into());
        assert_eq!(c.cookie_domain(), None, "never a top-level domain");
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

    #[test]
    fn a_services_address_goes_to_the_broker_or_to_the_ones_named() {
        let mut c = config("https://dulybound.org", "users.dulybound.org");
        assert!(c.approves_services("https://browserid.me"));
        assert!(!c.approves_services("https://id-staging.example"));
        assert_eq!(c.wallet_origins(), ["https://browserid.me"]);
        assert!(c.accepts_wallet("https://browserid.me") && !c.accepts_wallet("https://id-staging.example"));
        c.service_brokers = vec!["https://id-staging.example".into()];
        assert!(c.approves_services("https://id-staging.example"));
        assert!(!c.approves_services("https://browserid.me"));
        // A person's own certs go to the broker people sign in at, too.
        assert_eq!(c.wallet_origins(), ["https://browserid.me", "https://id-staging.example"]);
        assert!(c.accepts_wallet("https://browserid.me") && c.accepts_wallet("https://id-staging.example"));
        assert!(!c.accepts_wallet("https://evil.example") && !c.accepts_wallet(""));
    }
}
