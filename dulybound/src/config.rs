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
    /// Where this server reaches the record (`DULYBOUND_RECORD`).
    pub record_url: String,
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
    /// How much of anything one caller, agent or person may use.
    pub caps: Caps,
}

/// How much of anything one caller, agent or person may use, and how long what
/// nobody uses is kept. Each is a whole number in a variable of its own (the
/// README's table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caps {
    /// What one agent may share of one deal, in bytes (`sharing.rs`).
    pub share_bytes: u64,
    /// What all of a person's agents may have shared, in bytes.
    pub account_share_bytes: u64,
    /// How many of the deals an agent shared the index may not know yet.
    pub unknown_shares: u64,
    /// After this many days, what was shared of a deal the index still does
    /// not know is deleted.
    pub unknown_share_days: u64,
    /// Pages that read the record, for each address without a session.
    pub pages_per_minute: u64,
    /// `/api/directory`, for each address. dulybound-mcp asks for every agent
    /// it runs, from one address.
    pub directory_per_minute: u64,
    /// Sign-ins to verify, for each address.
    pub sign_ins_per_minute: u64,
    /// Agents' calls about listings and sharing, for each address.
    pub agent_calls_per_minute: u64,
    /// How many days after an offer can no longer be approved a signed deal
    /// the index never knew is given up.
    pub unknown_deal_days: u64,
    /// The deals an agent that pays may have open, offers among them.
    pub open_deals: u64,
    /// Deals looked up at the index at once, by the whole server.
    pub lookups_at_once: u64,
    /// How many seconds a deal the index did not know is not asked for again.
    pub ask_again_secs: u64,
    /// After this many days an app that registered and was never allowed by
    /// anybody is forgotten.
    pub unused_client_days: u64,
    /// The most of those there may be: beyond it, the oldest are forgotten.
    pub unused_clients: u64,
    /// The agents a person's apps may make in 24 hours.
    pub new_agents_a_day: u64,
    /// The agents made by apps a person may have connected.
    pub app_agents: u64,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            share_bytes: 256 * 1024,
            account_share_bytes: 50_000_000,
            unknown_shares: 50,
            unknown_share_days: 3,
            pages_per_minute: 120,
            directory_per_minute: 600,
            sign_ins_per_minute: 60,
            agent_calls_per_minute: 240,
            unknown_deal_days: 2,
            open_deals: 200,
            lookups_at_once: 8,
            ask_again_secs: 300,
            unused_client_days: 1,
            unused_clients: 10_000,
            new_agents_a_day: 20,
            app_agents: 100,
        }
    }
}

impl Caps {
    fn from_env() -> Self {
        Self::read(|key| std::env::var(key).ok())
    }

    /// One that is not a whole number from 1 to 10^12 is not taken: the
    /// default holds.
    fn read(var: impl Fn(&str) -> Option<String>) -> Self {
        let or = |key: &str, default: u64| match var(key) {
            None => default,
            Some(v) => v.trim().parse().ok().filter(|n| (1..=1_000_000_000_000).contains(n)).unwrap_or_else(|| {
                tracing::error!("{key} is not a whole number above zero: {default} it is");
                default
            }),
        };
        let d = Self::default();
        Self {
            share_bytes: or("DULYBOUND_SHARE_BYTES", d.share_bytes),
            account_share_bytes: or("DULYBOUND_ACCOUNT_SHARE_BYTES", d.account_share_bytes),
            unknown_shares: or("DULYBOUND_UNKNOWN_SHARES", d.unknown_shares),
            unknown_share_days: or("DULYBOUND_UNKNOWN_SHARE_DAYS", d.unknown_share_days),
            pages_per_minute: or("DULYBOUND_PAGES_PER_MINUTE", d.pages_per_minute),
            directory_per_minute: or("DULYBOUND_DIRECTORY_PER_MINUTE", d.directory_per_minute),
            sign_ins_per_minute: or("DULYBOUND_SIGN_INS_PER_MINUTE", d.sign_ins_per_minute),
            agent_calls_per_minute: or("DULYBOUND_AGENT_CALLS_PER_MINUTE", d.agent_calls_per_minute),
            unknown_deal_days: or("DULYBOUND_UNKNOWN_DEAL_DAYS", d.unknown_deal_days),
            open_deals: or("DULYBOUND_OPEN_DEALS", d.open_deals),
            lookups_at_once: or("DULYBOUND_LOOKUPS_AT_ONCE", d.lookups_at_once).min(1000),
            ask_again_secs: or("DULYBOUND_ASK_AGAIN_SECS", d.ask_again_secs),
            unused_client_days: or("DULYBOUND_UNUSED_CLIENT_DAYS", d.unused_client_days),
            unused_clients: or("DULYBOUND_UNUSED_CLIENTS", d.unused_clients),
            new_agents_a_day: or("DULYBOUND_NEW_AGENTS_A_DAY", d.new_agents_a_day),
            app_agents: or("DULYBOUND_APP_AGENTS", d.app_agents),
        }
    }
}

/// A number of days, in seconds.
pub fn days(n: u64) -> i64 {
    i64::try_from(n.saturating_mul(86_400)).unwrap_or(i64::MAX / 4)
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
            record_url: env_or("DULYBOUND_RECORD", &env_or("DULYBOUND_RECORD_AUDIENCE", "https://record.dulybound.org")).trim_end_matches('/').to_string(),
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
            caps: Caps::from_env(),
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

    /// The session cookie's name. `__Host-`: the browser takes it only from
    /// this very host and sends it to no other, so neither staging nor any
    /// other `*.dulybound.org` host can read it or set one. (Not in dev: the
    /// prefix needs https.)
    pub fn cookie_name(&self) -> &'static str {
        if self.dev { "dulybound_session" } else { "__Host-dulybound_session" }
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
            indexer: "http://indexer.invalid".into(),
            manager_identity: format!("manager@{}", host_of_origin(origin)),
            manager_provider: None,
            manager_key_file: PathBuf::from("/nonexistent"),
            record_url: "https://record.test".into(),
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
            caps: Caps::default(),
        }
    }

    #[test]
    fn a_cap_is_a_number_above_zero_or_its_default() {
        let caps = Caps::read(|key| match key {
            "DULYBOUND_OPEN_DEALS" => Some(" 7 ".into()),
            "DULYBOUND_SHARE_BYTES" => Some("0".into()),
            "DULYBOUND_APP_AGENTS" => Some("many".into()),
            _ => None,
        });
        assert_eq!(caps, Caps { open_deals: 7, ..Caps::default() });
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
