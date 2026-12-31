//! SQLite store: accounts, sessions, deal numbers, and what the manager
//! keeps: grants, agents, connect links, the history of changes, requests to
//! the person, the ledger of committed deals, and the mail outbox.
//!
//! An account is keyed by the person's verified private address (the one
//! their own identity provider confirmed at sign-in). A handle, once chosen,
//! belongs to one account for good and yields the `handle@<handle domain>`
//! identity this server issues certs for.
//!
//! Later stages add their tables to [`SCHEMA`] and, for databases that
//! already exist, a line to [`MIGRATIONS`]. Agent identities
//! (`handle+name@<handle domain>`) will be their own table keyed by account
//! and name: a handle cannot contain `+`, so the two never collide and
//! `accounts.handle` stays the only place a handle is reserved.

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

/// How long a session stays valid. Matches the cookie's max-age, so cookie
/// and session end together; an expired session is deleted when it is read.
pub const SESSION_TTL_SECS: i64 = 30 * 24 * 60 * 60;

pub struct Store {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: i64,
    /// The private address the person signs in with. Never shown to others.
    pub address: String,
    /// The public handle (no `@`), once chosen.
    pub handle: Option<String>,
    /// Show the address's domain, as verified, next to the handle.
    pub show_domain: bool,
    pub created_at: i64,
    /// Let the person's agents send Dulybound what the record does not show
    /// about their deals (`sharing.rs`). On unless the person turned it off.
    pub share_deals: bool,
    /// The sandbox switch: the person's own pages show test deals and test
    /// money (on, as an account starts) or real ones.
    pub sandbox: bool,
}

impl Account {
    /// The domain of the private address.
    pub fn domain(&self) -> &str {
        self.address.rsplit('@').next().unwrap_or("")
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    /// Checked on every state-changing POST.
    pub csrf: String,
    /// The identity provider that confirmed the address for this sign-in.
    pub issuer: String,
    pub account: Account,
}

/// One thing a person has allowed Dulybound to do, at one audience.
#[derive(Debug, Clone)]
pub struct Grant {
    pub account_id: i64,
    pub audience: String,
    /// `warrant~config_cert`.
    pub pair: String,
    /// The ceiling (`{amount, currency, window}`), on the paymaster's grant.
    pub cap: Option<serde_json::Value>,
    pub allowed_at: i64,
    pub expires_at: i64,
    pub withdrawn_at: Option<i64>,
    /// `here` or `registry`.
    pub withdrawn_where: Option<String>,
}

impl Grant {
    /// Usable now: not withdrawn, not expired, and in the current format.
    /// The broker signed `browserid-warrant-v1` until 2026-12-14; agents
    /// refuse a v1 grant inside the bundles they are handed, so one counts as
    /// missing here and the person is asked again.
    pub fn live(&self, now: i64) -> bool {
        self.withdrawn_at.is_none() && self.expires_at > now && self.current_format()
    }

    /// The grant carries this scope (plain or with parameters).
    pub fn carries(&self, scope: &str) -> bool {
        let warrant = self.pair.split('~').next().unwrap_or_default();
        browserid_core::device::Warrant::parse(warrant).is_ok_and(|w| w.claims().scopes.iter().any(|s| s.scope() == scope))
    }

    /// The warrant is `browserid-warrant-v2`.
    pub fn current_format(&self) -> bool {
        let warrant = self.pair.split('~').next().unwrap_or_default();
        browserid_core::device::Warrant::parse(warrant)
            .is_ok_and(|w| w.claims().typ == browserid_core::device::TYP_WARRANT_V2)
    }
}

/// The request for grants a person has open at the broker.
#[derive(Debug, Clone)]
pub struct GrantRequest {
    pub code: String,
    pub uri: String,
    /// What was asked: `{ "audiences": [...], "ceiling": cents }`.
    pub asked: serde_json::Value,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct Agent {
    pub id: i64,
    /// `handle+name@<handle domain>`.
    pub identity: String,
    pub account_id: i64,
    /// The name inside the identity (lowercase).
    pub name: String,
    /// The name as the person wrote it.
    pub display: String,
    /// Who asked to be connected, in the agent's own words.
    pub label: String,
    /// `hiring` or `selling`.
    pub kind: String,
    /// Amounts in cents; see `limits.rs`.
    pub limits: serde_json::Value,
    pub paused: bool,
    /// `connected`, `cut_off` or `removed`.
    pub state: String,
    pub registration: String,
    pub public_key: String,
    pub holder: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// A hosted agent's key, sealed (`hosted.rs`); `None` for an agent that
    /// holds its own.
    pub sealed_key: Option<String>,
    /// `sandbox` or `live`: the money it deals in, test or real, and the
    /// agents it deals with. Kept here and never read from its address: the
    /// `.sandbox` in an address is only how Dulybound names the ones it
    /// issues itself.
    pub world: String,
    /// A sandbox agent: its deals are paid in test money.
    pub test: bool,
}

impl Agent {
    pub fn hosted(&self) -> bool {
        self.sealed_key.is_some()
    }
}

mod issued;
mod kept;

pub use kept::{Ending, NewShare, ShareCaps, Sharing};
pub use issued::{Browser, NewIssue, Retirement, ISSUED_AGENT, ISSUED_BROWSER, ISSUED_SERVICE};

pub const AGENT_CONNECTED: &str = "connected";
pub const WORLD_SANDBOX: &str = "sandbox";
pub const WORLD_LIVE: &str = "live";

/// The world's name for test money (`true`) or real money.
pub fn world_of(test: bool) -> &'static str {
    if test { WORLD_SANDBOX } else { WORLD_LIVE }
}
pub const AGENT_CUT_OFF: &str = "cut_off";
pub const AGENT_REMOVED: &str = "removed";

#[derive(Debug, Clone)]
pub struct ConnectLink {
    pub code: String,
    pub label: String,
    pub name: String,
    pub kind: String,
    pub wants: serde_json::Value,
    pub public_key: String,
    pub created_at: i64,
    pub expires_at: i64,
    /// `open`, `used`, `declined` or `mismatch`.
    pub state: String,
    /// Who answered it.
    pub account_id: Option<i64>,
    pub agent_id: Option<i64>,
    pub closed_at: Option<i64>,
}

impl ConnectLink {
    pub fn expired(&self, now: i64) -> bool {
        self.state == "open" && now >= self.expires_at
    }
}

#[derive(Debug, Clone)]
pub struct HistoryRow {
    pub agent_id: Option<i64>,
    pub what: String,
    pub detail: String,
    pub by: String,
    pub at: i64,
}

/// What a new agent row is made from.
pub struct NewAgent<'a> {
    pub identity: &'a str,
    pub account_id: i64,
    pub name: &'a str,
    pub display: &'a str,
    pub label: &'a str,
    pub kind: &'a str,
    pub limits: &'a serde_json::Value,
    pub registration: &'a str,
    pub public_key: &'a str,
    pub holder: &'a str,
}

/// A request to the person about a deal over a limit.
#[derive(Debug, Clone)]
pub struct Request {
    pub id: i64,
    pub account_id: i64,
    pub agent_id: i64,
    /// `over_limit` or `over_budget`.
    pub kind: String,
    /// `check` or `commit`.
    pub origin: String,
    pub agreement_id: Option<String>,
    /// `{ money, rest_hash }` as the agent sent them, for a request made at commit.
    pub terms: Option<serde_json::Value>,
    /// The summary shown: `{ title, due, money: { … cents } }`.
    pub deal: serde_json::Value,
    pub counterparty: String,
    pub currency: String,
    pub price: u64,
    pub total: u64,
    /// `open`, `allowed`, `declined` or `expired`.
    pub state: String,
    /// `once` or `raise`.
    pub answer: Option<String>,
    pub raising: bool,
    pub result: Option<serde_json::Value>,
    pub created_at: i64,
    pub expires_at: i64,
    pub answered_at: Option<i64>,
    pub used_at: Option<i64>,
    /// The deal would be paid with test money.
    pub test: bool,
}

pub const REQUEST_OPEN: &str = "open";
pub const REQUEST_ALLOWED: &str = "allowed";
pub const REQUEST_DECLINED: &str = "declined";
pub const REQUEST_EXPIRED: &str = "expired";

/// What a new request is made from.
pub struct NewRequest<'a> {
    pub account_id: i64,
    pub agent_id: i64,
    pub kind: &'a str,
    pub origin: &'a str,
    pub agreement_id: Option<&'a str>,
    pub terms: Option<&'a serde_json::Value>,
    pub deal: &'a serde_json::Value,
    pub counterparty: &'a str,
    pub currency: &'a str,
    pub price: u64,
    pub total: u64,
    pub now: i64,
    pub ttl_secs: i64,
    pub test: bool,
}

/// One deal in Dulybound's ledger: committed (v1, escrow) or approved (v2,
/// paid at completion).
#[derive(Debug, Clone)]
pub struct Commitment {
    pub id: i64,
    pub account_id: i64,
    pub agent_id: i64,
    pub agreement_id: String,
    pub counterparty: String,
    pub currency: String,
    pub price: u64,
    pub paymaster_fee: u64,
    pub adjudicator_fee: u64,
    pub contribution: u64,
    pub total: u64,
    pub request_id: Option<i64>,
    pub at: i64,
    /// 1: committed to escrow. 2: approved, paid at completion.
    pub version: i64,
    /// `on_completion` or `held` (v2).
    pub payment: Option<String>,
    pub held: bool,
    pub hold_expires_at: Option<i64>,
    /// When Dulybound saw it paid (the record's time of the charge when known).
    pub paid_at: Option<i64>,
    /// When Dulybound saw it end with nothing to pay (not delivered, refunded).
    pub ended_at: Option<i64>,
    /// It ended with no dispute: the adjudicator's fee was never charged.
    pub fee_released: bool,
    /// The index was seen to have it.
    pub known: bool,
    /// Until when the offer stood. `None`: nobody said.
    pub offer_until: Option<i64>,
    /// Since when the index was seen not to have it, though the offer had ended.
    pub missing_since: Option<i64>,
    /// Paid with test money.
    pub test: bool,
}

impl Commitment {
    /// What the deal counts for: its total, less the adjudicator's fee once
    /// it ended with no dispute.
    pub fn counted(&self) -> u64 {
        if self.fee_released {
            self.total.saturating_sub(self.adjudicator_fee)
        } else {
            self.total
        }
    }
}

/// A row of the ledger about to be written.
pub struct NewCommitment<'a> {
    pub account_id: i64,
    pub agent_id: i64,
    pub agreement_id: &'a str,
    pub counterparty: &'a str,
    pub currency: &'a str,
    pub price: u64,
    pub paymaster_fee: u64,
    pub adjudicator_fee: u64,
    pub contribution: u64,
    pub total: u64,
    pub request_id: Option<i64>,
    pub at: i64,
    /// 2 for every new approval; 1 only for rows written before (tests).
    pub version: i64,
    pub payment: Option<&'a str>,
    pub held: bool,
    pub hold_expires_at: Option<i64>,
    pub test: bool,
}

/// A message in the outbox.
#[derive(Debug, Clone)]
pub struct OutboxRow {
    pub id: i64,
    pub account_id: i64,
    pub request_id: Option<i64>,
    pub to_address: String,
    pub subject: String,
    pub text: String,
    pub html: String,
    pub created_at: i64,
    pub attempts: i64,
    pub next_try_at: i64,
    pub sent_at: Option<i64>,
    pub last_error: Option<String>,
}

/// What an agent sent about one deal (`sharing.rs`).
#[derive(Debug, Clone)]
pub struct Share {
    pub agent_id: i64,
    pub terms: Option<serde_json::Value>,
    /// The deal's entries as the agent read them, oldest first.
    pub entries: serde_json::Value,
    pub updated_at: i64,
}

/// One thing a listing offers, at a listed price.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Offer {
    pub title: String,
    #[serde(default)]
    pub detail: String,
    /// Cents, in US dollars.
    pub price: u64,
}

/// An agent's listing in the directory (`listing.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub agent_id: i64,
    /// One line: what the agent does.
    pub summary: String,
    /// One of `listing::KINDS`.
    pub kind: String,
    pub offers: Vec<Offer>,
    /// The standard terms, one sentence each.
    pub terms: Vec<String>,
    /// Shown in the directory.
    pub listed: bool,
    pub updated_at: i64,
    /// `agent` or `owner`.
    pub updated_by: String,
}

/// What became of a request to take a handle.
#[derive(Debug, PartialEq, Eq)]
pub enum HandleOutcome {
    Set,
    /// Another account has it.
    Taken,
    /// This account already has a handle; it was not changed.
    AlreadyChosen,
}

/// Whether handle ?1 is not free for the holder ?2 (`holder_of`).
const HANDLE_TAKEN: &str = "SELECT EXISTS (SELECT 1 FROM accounts WHERE handle = ?1
    UNION ALL SELECT 1 FROM freed_handles WHERE handle = ?1 AND holder != ?2)";

/// Who had a handle, without keeping their address.
fn holder_of(handle: &str, address: &str) -> String {
    hex::encode(Sha256::digest(format!("{handle}\n{}", address.trim().to_lowercase())))
}

/// Whether an address is an agent's, whatever its state, or a service's.
/// An address in use: an agent's that is not removed, or a service's.
const TAKEN: &str = "SELECT EXISTS (SELECT 1 FROM agents WHERE identity = ?1 AND state != 'removed'
    UNION ALL SELECT 1 FROM service_addresses WHERE identity = ?1)";

/// Writes an agent's row inside `tx`: a new one, or, when the account had an
/// agent of that address and removed it, that row again with the new key and
/// registration, its limits as now given and no listing. Its history and its
/// deals stay with it. `None`: the address is another account's.
fn place_agent(tx: &rusqlite::Transaction<'_>, agent: &NewAgent<'_>, sealed_key: Option<&str>, now: i64) -> rusqlite::Result<Option<(i64, bool)>> {
    let removed: Option<(i64, i64)> = tx
        .query_row("SELECT id, account_id FROM agents WHERE identity = ?1 AND state = 'removed'", params![agent.identity], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match removed {
        Some((_, account)) if account != agent.account_id => Ok(None),
        Some((id, _)) => {
            tx.execute(
                "UPDATE agents SET name = ?1, display = ?2, label = ?3, kind = ?4, limits = ?5, registration = ?6, public_key = ?7,
                        holder = ?8, sealed_key = ?9, state = 'connected', paused = 0, updated_at = ?10 WHERE id = ?11",
                params![agent.name, agent.display, agent.label, agent.kind, agent.limits.to_string(), agent.registration, agent.public_key, agent.holder, sealed_key, now, id],
            )?;
            tx.execute("DELETE FROM listings WHERE agent_id = ?1", params![id])?;
            Ok(Some((id, true)))
        }
        None => {
            tx.execute(
                "INSERT INTO agents (identity, account_id, name, display, label, kind, limits, registration, public_key, holder, created_at, updated_at, sealed_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12)",
                params![agent.identity, agent.account_id, agent.name, agent.display, agent.label, agent.kind, agent.limits.to_string(), agent.registration, agent.public_key, agent.holder, now, sealed_key],
            )?;
            Ok(Some((tx.last_insert_rowid(), false)))
        }
    }
}

fn connected(again: bool) -> &'static str {
    if again { "Connected again" } else { "Connected" }
}

/// Schema, shared by `open()` and the in-memory test constructor. Every
/// statement is `CREATE … IF NOT EXISTS`, so it runs on every open.
const SCHEMA: &str = r#"
    CREATE TABLE IF NOT EXISTS meta (
        key    TEXT PRIMARY KEY,
        value  TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS accounts (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        address      TEXT NOT NULL UNIQUE,
        handle       TEXT UNIQUE,
        show_domain  INTEGER NOT NULL DEFAULT 0,
        created_at   INTEGER NOT NULL,
        share_deals  INTEGER NOT NULL DEFAULT 1
    );
    -- The handles of removed accounts. The record and the paymaster still know
    -- the person by it, so only the address that had it may choose it again.
    -- `holder` is a hash of the handle and that address (`holder_of`).
    CREATE TABLE IF NOT EXISTS freed_handles (
        handle  TEXT PRIMARY KEY,
        holder  TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS sessions (
        id          TEXT PRIMARY KEY,
        account_id  INTEGER NOT NULL REFERENCES accounts(id),
        csrf        TEXT NOT NULL,
        issuer      TEXT NOT NULL,
        created_at  INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_sessions_account ON sessions(account_id);
    -- The short number Dulybound shows for an agreement on the record
    -- ("Deal 0415"), given in the order it first saw them. Never reused.
    CREATE TABLE IF NOT EXISTS deals (
        n             INTEGER PRIMARY KEY AUTOINCREMENT,
        agreement_id  TEXT NOT NULL UNIQUE,
        first_seen    INTEGER NOT NULL
    );
    -- What a person has allowed Dulybound to do, one row per audience: the
    -- record and the relay (the manager grants). `pair` is `warrant~config_cert` as the person's wallet
    -- signed it; `cap` is the ceiling's JSON ({amount, currency, window}) on
    -- the paymaster's row. A new trip to the wallet replaces the row.
    -- `withdrawn_where`: 'here' (the person, in Settings) or 'registry'
    -- (seen withdrawn at their identity provider).
    CREATE TABLE IF NOT EXISTS grants (
        account_id       INTEGER NOT NULL REFERENCES accounts(id),
        audience         TEXT NOT NULL,
        pair             TEXT NOT NULL,
        cap              TEXT,
        allowed_at       INTEGER NOT NULL,
        expires_at       INTEGER NOT NULL,
        withdrawn_at     INTEGER,
        withdrawn_where  TEXT,
        PRIMARY KEY (account_id, audience)
    );
    -- The one request for grants a person has open at the broker.
    CREATE TABLE IF NOT EXISTS grant_requests (
        account_id  INTEGER PRIMARY KEY REFERENCES accounts(id),
        code        TEXT NOT NULL,
        uri         TEXT NOT NULL,
        asked       TEXT NOT NULL,
        expires_at  INTEGER NOT NULL
    );
    -- An agent: `handle+name@<handle domain>`, issued to a key the agent
    -- made. `limits` (JSON, amounts in cents) and `paused` are enforced only
    -- by Dulybound and are never written to the record or to a grant.
    -- `state`: connected | cut_off | removed. An identity is never reused.
    CREATE TABLE IF NOT EXISTS agents (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        identity      TEXT NOT NULL UNIQUE,
        account_id    INTEGER NOT NULL REFERENCES accounts(id),
        name          TEXT NOT NULL,
        display       TEXT NOT NULL,
        label         TEXT NOT NULL,
        kind          TEXT NOT NULL,
        limits        TEXT NOT NULL,
        paused        INTEGER NOT NULL DEFAULT 0,
        state         TEXT NOT NULL DEFAULT 'connected',
        registration  TEXT NOT NULL,
        public_key    TEXT NOT NULL,
        holder        TEXT NOT NULL,
        created_at    INTEGER NOT NULL,
        updated_at    INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_agents_account ON agents(account_id);
    -- A service's own address, `handle+name@<handle domain>`: certified for a
    -- key the service holds when its owner approves it at the broker. It acts
    -- as itself, so no limits apply and Dulybound manages nothing for it. Its
    -- name is never also an agent's. A new approval replaces the key.
    CREATE TABLE IF NOT EXISTS service_addresses (
        identity    TEXT PRIMARY KEY,
        account_id  INTEGER NOT NULL REFERENCES accounts(id),
        public_key  TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL
    );
    -- OAuth (oauth.rs): clients that registered themselves (RFC 7591),
    -- authorization codes, and tokens. Codes and tokens are kept hashed
    -- (sha-256, hex); each names one account and one hosted agent.
    CREATE TABLE IF NOT EXISTS oauth_clients (
        client_id      TEXT PRIMARY KEY,
        name           TEXT NOT NULL,
        redirect_uris  TEXT NOT NULL,
        created_at     INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS mcp_codes (
        hash          TEXT PRIMARY KEY,
        client_id     TEXT NOT NULL,
        account_id    INTEGER NOT NULL REFERENCES accounts(id),
        redirect_uri  TEXT NOT NULL,
        challenge     TEXT NOT NULL,
        expires_at    INTEGER NOT NULL,
        used          INTEGER NOT NULL DEFAULT 0
    );
    -- `kind`: access | refresh. A refresh token is used once: the token call
    -- revokes it and issues a new pair.
    -- A token is the person's, not one agent's: a session of the app picks
    -- which of their agents to act as (dulybound-mcp).
    CREATE TABLE IF NOT EXISTS mcp_tokens (
        hash         TEXT PRIMARY KEY,
        kind         TEXT NOT NULL,
        client_id    TEXT NOT NULL,
        account_id   INTEGER NOT NULL REFERENCES accounts(id),
        created_at   INTEGER NOT NULL,
        expires_at   INTEGER NOT NULL,
        revoked_at   INTEGER
    );
    CREATE INDEX IF NOT EXISTS idx_mcp_tokens_account ON mcp_tokens(account_id);
    -- A link an agent asked for, to be connected. `state`: open | used |
    -- declined | mismatch (the person said the codes differ). An open link
    -- past `expires_at` has expired.
    CREATE TABLE IF NOT EXISTS connect_links (
        code        TEXT PRIMARY KEY,
        label       TEXT NOT NULL,
        name        TEXT NOT NULL,
        kind        TEXT NOT NULL,
        wants       TEXT NOT NULL,
        public_key  TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        expires_at  INTEGER NOT NULL,
        state       TEXT NOT NULL DEFAULT 'open',
        account_id  INTEGER REFERENCES accounts(id),
        agent_id    INTEGER REFERENCES agents(id),
        closed_at   INTEGER
    );
    -- Every change, with who and when. Rows are only ever added.
    CREATE TABLE IF NOT EXISTS history (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id  INTEGER NOT NULL REFERENCES accounts(id),
        agent_id    INTEGER REFERENCES agents(id),
        what        TEXT NOT NULL,
        detail      TEXT NOT NULL,
        by          TEXT NOT NULL,
        at          INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_history_agent ON history(agent_id);
    -- A request to the person: one of their agents wants a deal that is over
    -- a limit of its own (`over_limit`: largest single deal; `over_budget`)
    -- or over the person's ceiling at the paymaster (`over_ceiling`).
    -- `origin`: 'check' (asked before the agent signed: there is no
    -- agreement yet) or 'commit' (asked when the agent tried to commit: the
    -- agreement and the terms' money part are kept, and allowing commits).
    -- `deal` is the summary shown (JSON); amounts are cents.
    -- `state`: open | allowed | declined | expired. `answer`: once | raise |
    -- ceiling. `raising`: the person chose to raise the ceiling and the
    -- request waits for that trip. `result`: what committing came to (JSON).
    -- `used_at`: when the deal it allowed was committed.
    CREATE TABLE IF NOT EXISTS requests (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id    INTEGER NOT NULL REFERENCES accounts(id),
        agent_id      INTEGER NOT NULL REFERENCES agents(id),
        kind          TEXT NOT NULL,
        origin        TEXT NOT NULL,
        agreement_id  TEXT,
        terms         TEXT,
        deal          TEXT NOT NULL,
        counterparty  TEXT NOT NULL,
        currency      TEXT NOT NULL,
        price         INTEGER NOT NULL,
        total         INTEGER NOT NULL,
        state         TEXT NOT NULL DEFAULT 'open',
        answer        TEXT,
        raising       INTEGER NOT NULL DEFAULT 0,
        result        TEXT,
        created_at    INTEGER NOT NULL,
        expires_at    INTEGER NOT NULL,
        answered_at   INTEGER,
        used_at       INTEGER
    );
    CREATE INDEX IF NOT EXISTS idx_requests_account ON requests(account_id, state);
    CREATE INDEX IF NOT EXISTS idx_requests_agent ON requests(agent_id, state);
    -- Dulybound's own ledger of what each agent has committed: one row per
    -- deal the paymaster took money for. An agent's budget is counted from
    -- it, by calendar month (UTC) of `at`. Amounts are cents; `total` is
    -- everything the buyer committed (price, the paymaster's fee, the
    -- adjudicator's fee, the contribution).
    CREATE TABLE IF NOT EXISTS commitments (
        id               INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id       INTEGER NOT NULL REFERENCES accounts(id),
        agent_id         INTEGER NOT NULL REFERENCES agents(id),
        agreement_id     TEXT NOT NULL,
        counterparty     TEXT NOT NULL,
        currency         TEXT NOT NULL,
        price            INTEGER NOT NULL,
        paymaster_fee    INTEGER NOT NULL,
        adjudicator_fee  INTEGER NOT NULL,
        contribution     INTEGER NOT NULL,
        total            INTEGER NOT NULL,
        request_id       INTEGER REFERENCES requests(id),
        at               INTEGER NOT NULL,
        UNIQUE (agent_id, agreement_id)
    );
    CREATE INDEX IF NOT EXISTS idx_commitments_agent ON commitments(agent_id, at);
    -- What a buying agent has offered and not yet had approved: a deal that
    -- passed `check` holds its total against the agent's monthly budget until
    -- it is signed (the commitment takes over) or the offer runs out. So
    -- open offers never add up to more than the budget.
    CREATE TABLE IF NOT EXISTS reservations (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        agent_id      INTEGER NOT NULL REFERENCES agents(id),
        counterparty  TEXT NOT NULL,
        total         INTEGER NOT NULL,
        title         TEXT NOT NULL,
        created_at    INTEGER NOT NULL,
        expires_at    INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_reservations_agent ON reservations(agent_id, expires_at);
    -- Mail waiting to go out, and what went. A row is sent by the background
    -- task (`mail.rs`); one that fails is tried again later. `to_address` is
    -- the person's private sign-in address.
    CREATE TABLE IF NOT EXISTS outbox (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id   INTEGER NOT NULL REFERENCES accounts(id),
        request_id   INTEGER REFERENCES requests(id),
        to_address   TEXT NOT NULL,
        subject      TEXT NOT NULL,
        text         TEXT NOT NULL,
        html         TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        attempts     INTEGER NOT NULL DEFAULT 0,
        next_try_at  INTEGER NOT NULL,
        sent_at      INTEGER,
        last_error   TEXT
    );
    -- What a person's agent sent about one of its deals (`sharing.rs`):
    -- the full terms, and the deal's entries as it read them (`entries`,
    -- below). The columns between are from the first record and unused.
    CREATE TABLE IF NOT EXISTS deal_shares (
        agent_id      INTEGER NOT NULL REFERENCES agents(id),
        agreement_id  TEXT NOT NULL,
        account_id    INTEGER NOT NULL REFERENCES accounts(id),
        terms         TEXT,
        deliveries    TEXT NOT NULL DEFAULT '{}',
        statements    TEXT NOT NULL DEFAULT '{}',
        ruling        TEXT,
        updated_at    INTEGER NOT NULL,
        PRIMARY KEY (agent_id, agreement_id)
    );
    CREATE INDEX IF NOT EXISTS idx_deal_shares_agreement ON deal_shares(agreement_id);
    -- An agent's listing in the directory: what it offers, its prices and
    -- its standard terms (`listing.rs`). Dulybound's own, not the record's.
    -- `offers` and `terms` are JSON arrays; prices are cents. `listed`: shown
    -- in the directory. `updated_by`: 'agent' or 'owner'.
    CREATE TABLE IF NOT EXISTS listings (
        agent_id    INTEGER PRIMARY KEY REFERENCES agents(id),
        summary     TEXT NOT NULL,
        kind        TEXT NOT NULL,
        offers      TEXT NOT NULL,
        terms       TEXT NOT NULL,
        listed      INTEGER NOT NULL DEFAULT 1,
        updated_at  INTEGER NOT NULL,
        updated_by  TEXT NOT NULL
    );
    -- Every certificate issued, by identity and key (`store/issued.rs`):
    -- `idx` is its bit in the published list, never given twice. `account`
    -- is not `account_id`: these rows outlive the account, revoked.
    CREATE TABLE IF NOT EXISTS issued (
        idx         INTEGER PRIMARY KEY AUTOINCREMENT,
        identity    TEXT NOT NULL,
        public_key  TEXT NOT NULL,
        config_key  TEXT,
        holder      TEXT NOT NULL,
        kind        TEXT NOT NULL,
        account     INTEGER NOT NULL,
        label       TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        last_used   INTEGER NOT NULL,
        revoked_at  INTEGER,
        UNIQUE (identity, public_key)
    );
    -- Agents stopped here whose registration is still to be retired at the
    -- owner's registry. They outlive the account too.
    CREATE TABLE IF NOT EXISTS retirements (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        owner         TEXT NOT NULL,
        identity      TEXT NOT NULL,
        registration  TEXT NOT NULL,
        tries         INTEGER NOT NULL DEFAULT 0,
        due           INTEGER NOT NULL
    );
"#;

/// Changes to tables that may already exist (SQLite has no ADD COLUMN IF NOT
/// EXISTS). Each runs on every open and its error is ignored, so each must be
/// safe to repeat: an `ALTER TABLE … ADD COLUMN` fails harmlessly the second
/// time. Append only; never edit or reorder a line that has shipped.
const MIGRATIONS: &[&str] = &[
    "ALTER TABLE accounts ADD COLUMN share_deals INTEGER NOT NULL DEFAULT 1",
    // agreement.v2: a ledger row is an approval; when it was paid or ended
    // is learned from the record.
    "ALTER TABLE commitments ADD COLUMN version INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE commitments ADD COLUMN payment TEXT",
    "ALTER TABLE commitments ADD COLUMN held INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE commitments ADD COLUMN hold_expires_at INTEGER",
    "ALTER TABLE commitments ADD COLUMN paid_at INTEGER",
    "ALTER TABLE commitments ADD COLUMN ended_at INTEGER",
    // A hosted agent: Dulybound made its key and keeps it, sealed (hosted.rs).
    "ALTER TABLE agents ADD COLUMN sealed_key TEXT",
    // Tokens named one agent each before they became the person's (never in
    // production): the old tables go.
    "DROP TABLE IF EXISTS oauth_codes",
    "DROP TABLE IF EXISTS oauth_tokens",
    // The adjudicator's fee is charged only in a dispute: it counts against
    // the budget while a deal runs, and not once it ended with none.
    "ALTER TABLE commitments ADD COLUMN fee_released INTEGER NOT NULL DEFAULT 0",
    // The deals moved to Dulybound's own record: a share is the deal's
    // entries in order. (The ceiling is the paymaster's to keep now; an older
    // database still has its `ceilings` table, unused and left as it was.)
    "ALTER TABLE deal_shares ADD COLUMN entries TEXT NOT NULL DEFAULT '[]'",
    // The sandbox: test money is kept apart from real money. Everything
    // before this was test money; an agent's limits were its test limits.
    "ALTER TABLE accounts ADD COLUMN sandbox INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE agents ADD COLUMN real_limits TEXT NOT NULL DEFAULT '{}'",
    "ALTER TABLE commitments ADD COLUMN test INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE requests ADD COLUMN test INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE reservations ADD COLUMN test INTEGER NOT NULL DEFAULT 1",
    // An agent is in one world, the sandbox or live. Every agent before
    // this was a sandbox agent. (`real_limits` is no longer read: an agent
    // has one set of limits, those of its world.)
    "ALTER TABLE agents ADD COLUMN world TEXT NOT NULL DEFAULT 'sandbox'",
    // One connection of an app to an account: every token that comes of one
    // Allow, through each renewal, carries its name. Tokens from before have none.
    "ALTER TABLE mcp_tokens ADD COLUMN grant_id TEXT NOT NULL DEFAULT ''",
    // A deal that ended before it began (not accepted, taken back, not
    // approved) holds nothing of the budget.
    "ALTER TABLE commitments ADD COLUMN void INTEGER NOT NULL DEFAULT 0",
    // A hold is one offer's, by its id on the record: two offers with the
    // same terms have two ids. So is what the person allowed, once an offer
    // uses it (`requests.held_for`, no longer read: a request is about one
    // deal from the start, `requests.agreement_id`).
    "ALTER TABLE reservations ADD COLUMN agreement_id TEXT NOT NULL DEFAULT ''",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_reservations_deal ON reservations(agent_id, agreement_id) WHERE agreement_id != ''",
    "ALTER TABLE requests ADD COLUMN held_for TEXT",
    // The session cookie became this host's alone. Sessions from before went
    // to every host under dulybound.org: they end, and people sign in again.
    "ALTER TABLE sessions ADD COLUMN host_only INTEGER NOT NULL DEFAULT 0",
    "DELETE FROM sessions WHERE host_only = 0",
    // A code used twice ends the connection it made; a connection has a last
    // day, counted from its Allow (0: from before this, so from its token).
    "ALTER TABLE mcp_codes ADD COLUMN grant_id TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE mcp_tokens ADD COLUMN allowed_at INTEGER NOT NULL DEFAULT 0",
    "UPDATE mcp_tokens SET allowed_at = created_at WHERE allowed_at = 0",
    "CREATE INDEX IF NOT EXISTS idx_mcp_tokens_grant ON mcp_tokens(grant_id)",
    // A session knows what it was opened with, and ends when that is revoked.
    // Those from before do not: they end, and people sign in again.
    "ALTER TABLE sessions ADD COLUMN status_refs TEXT",
    "DELETE FROM sessions WHERE status_refs IS NULL",
    // What was shared of a deal: when first, and whether the index was seen
    // to have the deal. (Not known for those from before: looked up in time.)
    "ALTER TABLE deal_shares ADD COLUMN known INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE deal_shares ADD COLUMN first_at INTEGER NOT NULL DEFAULT 0",
    "UPDATE deal_shares SET first_at = updated_at WHERE first_at = 0",
    "CREATE INDEX IF NOT EXISTS idx_deal_shares_account ON deal_shares(account_id)",
    "CREATE INDEX IF NOT EXISTS idx_deal_shares_unknown ON deal_shares(first_at) WHERE known = 0",
    // The directory in order, without reading the listings.
    "CREATE INDEX IF NOT EXISTS idx_listings_shown ON listings(listed, updated_at, agent_id, kind)",
    // A signed deal the index never has is given up some time after its offer
    // ended (`money::refresh_ledger`). NULL: when that is was not said.
    "ALTER TABLE reservations ADD COLUMN offer_until INTEGER",
    "ALTER TABLE commitments ADD COLUMN offer_until INTEGER",
    "ALTER TABLE commitments ADD COLUMN known INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE commitments ADD COLUMN missing_since INTEGER",
    // When somebody first allowed an app. Those from before that ever had a
    // code or a token were allowed; the others never were.
    "ALTER TABLE oauth_clients ADD COLUMN used_at INTEGER",
    "UPDATE oauth_clients SET used_at = created_at WHERE used_at IS NULL
        AND client_id IN (SELECT client_id FROM mcp_codes UNION SELECT client_id FROM mcp_tokens)",
    "CREATE INDEX IF NOT EXISTS idx_oauth_clients_unused ON oauth_clients(created_at) WHERE used_at IS NULL",
    "CREATE INDEX IF NOT EXISTS idx_mcp_codes_client ON mcp_codes(client_id)",
    "CREATE INDEX IF NOT EXISTS idx_mcp_tokens_client ON mcp_tokens(client_id)",
    // Until when the details of a deal that is over are kept (`letting_go.rs`),
    // when the index was last asked for it, and when the person was told.
    "ALTER TABLE deal_shares ADD COLUMN kept_until INTEGER",
    "ALTER TABLE deal_shares ADD COLUMN looked_at INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE deal_shares ADD COLUMN told_at INTEGER",
    // When they were deleted.
    "ALTER TABLE deals ADD COLUMN gone_at INTEGER",
];

fn account_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: r.get(0)?,
        address: r.get(1)?,
        handle: r.get(2)?,
        show_domain: r.get::<_, i64>(3)? != 0,
        created_at: r.get(4)?,
        share_deals: r.get::<_, i64>(5)? != 0,
        sandbox: r.get::<_, i64>(6)? != 0,
    })
}

fn json_column(text: String) -> serde_json::Value {
    serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
}

/// The sum an agent committed in a stretch of time, of one kind of money.
const COMMITTED: &str = "SELECT COALESCE(SUM(total - CASE WHEN fee_released = 1 THEN adjudicator_fee ELSE 0 END), 0) FROM commitments
     WHERE agent_id = ?1 AND at >= ?2 AND at < ?3 AND test = ?4 AND void = 0";

/// An offer an agent is about to sign and pay for, and the limits it is
/// weighed against. Amounts are cents. `test`: which money it would be paid
/// with; only that money's holds and deals count against it.
pub struct Weigh<'a> {
    pub agent_id: i64,
    /// The offer's id on the record.
    pub agreement_id: &'a str,
    pub counterparty: &'a str,
    pub title: &'a str,
    /// Everything it may cost: the price, both fees and the contribution.
    pub total: u64,
    pub single_deal: u64,
    pub budget: u64,
    /// The calendar month the budget counts: from, and up to.
    pub month: (i64, i64),
    pub now: i64,
    pub expires_at: i64,
    /// Until when the offer stands, as the agent says; a hold may end sooner.
    pub offer_until: Option<i64>,
    /// The deals the agent may have open, offers among them.
    pub most_open: u64,
    /// It names an adjudicator that is not Dulybound's: only the person allows it.
    pub stranger_rules: bool,
    /// The other side proposed it: only the person allows it.
    pub theirs: bool,
    /// Only say how it would be weighed: nothing is held.
    pub look: bool,
    pub test: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weighed {
    /// It may be signed. `allowed_by`: the request the person allowed it in.
    Held { allowed_by: Option<i64> },
    Over { limit: bool, budget: bool },
    /// It is inside the limits, and somebody unknown would rule its disputes.
    StrangerRules,
    /// It is inside the limits, and the other side asks the agent to pay.
    Theirs,
    /// The agent has as many deals open as it may.
    TooMany,
}

const GRANT_COLUMNS: &str = "account_id, audience, pair, cap, allowed_at, expires_at, withdrawn_at, withdrawn_where";

fn grant_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Grant> {
    Ok(Grant {
        account_id: r.get(0)?,
        audience: r.get(1)?,
        pair: r.get(2)?,
        cap: r.get::<_, Option<String>>(3)?.map(json_column),
        allowed_at: r.get(4)?,
        expires_at: r.get(5)?,
        withdrawn_at: r.get(6)?,
        withdrawn_where: r.get(7)?,
    })
}

const AGENT_COLUMNS: &str = "id, identity, account_id, name, display, label, kind, limits, paused, state, \
                             registration, public_key, holder, created_at, updated_at, sealed_key, world";

fn agent_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    Ok(Agent {
        id: r.get(0)?,
        identity: r.get(1)?,
        account_id: r.get(2)?,
        name: r.get(3)?,
        display: r.get(4)?,
        label: r.get(5)?,
        kind: r.get(6)?,
        limits: json_column(r.get(7)?),
        paused: r.get::<_, i64>(8)? != 0,
        state: r.get(9)?,
        registration: r.get(10)?,
        public_key: r.get(11)?,
        holder: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        sealed_key: r.get(15)?,
        test: r.get::<_, String>(16)? != WORLD_LIVE,
        world: r.get(16)?,
    })
}

const LINK_COLUMNS: &str =
    "code, label, name, kind, wants, public_key, created_at, expires_at, state, account_id, agent_id, closed_at";

fn link_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ConnectLink> {
    Ok(ConnectLink {
        code: r.get(0)?,
        label: r.get(1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
        wants: json_column(r.get(4)?),
        public_key: r.get(5)?,
        created_at: r.get(6)?,
        expires_at: r.get(7)?,
        state: r.get(8)?,
        account_id: r.get(9)?,
        agent_id: r.get(10)?,
        closed_at: r.get(11)?,
    })
}

const REQUEST_COLUMNS: &str = "id, account_id, agent_id, kind, origin, agreement_id, terms, deal, counterparty, currency, price, \
                               total, state, answer, raising, result, created_at, expires_at, answered_at, used_at, test";

fn request_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Request> {
    Ok(Request {
        id: r.get(0)?,
        account_id: r.get(1)?,
        agent_id: r.get(2)?,
        kind: r.get(3)?,
        origin: r.get(4)?,
        agreement_id: r.get(5)?,
        terms: r.get::<_, Option<String>>(6)?.map(json_column),
        deal: json_column(r.get(7)?),
        counterparty: r.get(8)?,
        currency: r.get(9)?,
        price: r.get::<_, i64>(10)? as u64,
        total: r.get::<_, i64>(11)? as u64,
        state: r.get(12)?,
        answer: r.get(13)?,
        raising: r.get::<_, i64>(14)? != 0,
        result: r.get::<_, Option<String>>(15)?.map(json_column),
        created_at: r.get(16)?,
        expires_at: r.get(17)?,
        answered_at: r.get(18)?,
        used_at: r.get(19)?,
        test: r.get::<_, i64>(20)? != 0,
    })
}

const COMMITMENT_COLUMNS: &str = "id, account_id, agent_id, agreement_id, counterparty, currency, price, paymaster_fee, \
                                  adjudicator_fee, contribution, total, request_id, at, version, payment, held, \
                                  hold_expires_at, paid_at, ended_at, fee_released, test, known, offer_until, missing_since";

fn commitment_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Commitment> {
    Ok(Commitment {
        id: r.get(0)?,
        account_id: r.get(1)?,
        agent_id: r.get(2)?,
        agreement_id: r.get(3)?,
        counterparty: r.get(4)?,
        currency: r.get(5)?,
        price: r.get::<_, i64>(6)? as u64,
        paymaster_fee: r.get::<_, i64>(7)? as u64,
        adjudicator_fee: r.get::<_, i64>(8)? as u64,
        contribution: r.get::<_, i64>(9)? as u64,
        total: r.get::<_, i64>(10)? as u64,
        request_id: r.get(11)?,
        at: r.get(12)?,
        version: r.get(13)?,
        payment: r.get(14)?,
        held: r.get::<_, i64>(15)? != 0,
        hold_expires_at: r.get(16)?,
        paid_at: r.get(17)?,
        ended_at: r.get(18)?,
        fee_released: r.get::<_, i64>(19)? != 0,
        test: r.get::<_, i64>(20)? != 0,
        known: r.get(21)?,
        offer_until: r.get(22)?,
        missing_since: r.get(23)?,
    })
}

const LISTING_COLUMNS: &str = "agent_id, summary, kind, offers, terms, listed, updated_at, updated_by";

/// The directory's agents in order: `?1` what to look for, `?2` the kind, `?3`
/// how many, `?4` the world.
fn directory_sql(q: &str) -> String {
    let matching = if q.is_empty() { "?1 = ''" } else { "instr(lower(a.display || ' ' || l.summary || ' ' || l.offers), lower(?1)) > 0" };
    format!(
        "SELECT a.id, a.identity FROM listings l JOIN agents a ON a.id = l.agent_id
          WHERE l.listed = 1 AND a.state = 'connected' AND a.paused = 0 AND {matching}
            AND (?2 = '' OR l.kind = ?2) AND a.world = ?4
          ORDER BY l.updated_at DESC, a.id DESC LIMIT ?3"
    )
}

fn listing_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Listing> {
    listing_from_row_at(r, 0)
}

fn listing_from_row_at(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Listing> {
    Ok(Listing {
        agent_id: r.get(at)?,
        summary: r.get(at + 1)?,
        kind: r.get(at + 2)?,
        offers: serde_json::from_str(&r.get::<_, String>(at + 3)?).unwrap_or_default(),
        terms: serde_json::from_str(&r.get::<_, String>(at + 4)?).unwrap_or_default(),
        listed: r.get::<_, i64>(at + 5)? != 0,
        updated_at: r.get(at + 6)?,
        updated_by: r.get(at + 7)?,
    })
}

const ACCOUNT_COLUMNS: &str = "a.id, a.address, a.handle, a.show_domain, a.created_at, a.share_deals, a.sandbox";

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        Self::init(Connection::open(path)?)
    }

    /// In-memory store (tests).
    pub fn open_in_memory() -> rusqlite::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> rusqlite::Result<Self> {
        // What is deleted is written over.
        conn.pragma_update(None, "secure_delete", true)?;
        conn.execute_batch(SCHEMA)?;
        for migration in MIGRATIONS {
            let _ = conn.execute(migration, []);
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// The database answers a query (the health check).
    pub fn ping(&self) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT count(*) FROM meta", [], |r| r.get::<_, i64>(0))?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Accounts
    // ------------------------------------------------------------------

    /// The account for a private address, created if there is none.
    pub fn find_or_create_account(&self, address: &str) -> rusqlite::Result<Account> {
        let address = address.trim().to_lowercase();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO accounts (address, created_at) VALUES (?1, ?2)",
            params![address, Self::now()],
        )?;
        conn.query_row(
            &format!("SELECT {ACCOUNT_COLUMNS} FROM accounts a WHERE a.address = ?1"),
            params![address],
            account_from_row,
        )
    }

    pub fn get_account(&self, id: i64) -> rusqlite::Result<Option<Account>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            &format!("SELECT {ACCOUNT_COLUMNS} FROM accounts a WHERE a.id = ?1"),
            params![id],
            account_from_row,
        )
        .optional()
    }

    /// This handle (already normalised) is not free for `address`: some
    /// account has it, or a removed account of another address had it.
    pub fn handle_taken(&self, handle: &str, address: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(HANDLE_TAKEN, params![handle, holder_of(handle, address)], |r| r.get(0))
    }

    /// Removes an account and everything kept for it, whatever the table: every
    /// row that names it or one of its agents. Its handle is kept for its
    /// address alone. The record is not touched. False: there is none.
    pub fn remove_account(&self, account_id: i64) -> rusqlite::Result<bool> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        // The rows name each other: checked when all are gone.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        let account: Option<(String, Option<String>)> =
            tx.query_row("SELECT address, handle FROM accounts WHERE id = ?1", params![account_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some((address, handle)) = account else { return Ok(false) };
        if let Some(handle) = handle {
            tx.execute("INSERT OR REPLACE INTO freed_handles (handle, holder) VALUES (?1, ?2)", params![handle, holder_of(&handle, &address)])?;
        }
        let owned = |column: &str| -> rusqlite::Result<Vec<String>> {
            let mut stmt = tx.prepare("SELECT m.name FROM sqlite_master m JOIN pragma_table_info(m.name) c WHERE m.type = 'table' AND c.name = ?1")?;
            let names = stmt.query_map(params![column], |r| r.get(0))?.collect();
            names
        };
        // What it was issued is no longer good (an agent's and a service's go
        // with their rows).
        tx.execute("UPDATE issued SET revoked_at = ?2 WHERE account = ?1 AND kind = 'browser' AND revoked_at IS NULL", params![account_id, Self::now()])?;
        for table in owned("agent_id")? {
            tx.execute(&format!("DELETE FROM \"{table}\" WHERE agent_id IN (SELECT id FROM agents WHERE account_id = ?1)"), params![account_id])?;
        }
        for table in owned("account_id")? {
            tx.execute(&format!("DELETE FROM \"{table}\" WHERE account_id = ?1"), params![account_id])?;
        }
        tx.execute("DELETE FROM accounts WHERE id = ?1", params![account_id])?;
        tx.commit()?;
        Ok(true)
    }

    /// Give an account its handle (already normalised). A handle is chosen
    /// once: an account that has one keeps it.
    pub fn choose_handle(&self, account_id: i64, handle: &str, show_domain: bool) -> rusqlite::Result<HandleOutcome> {
        let conn = self.conn.lock().unwrap();
        let (current, address): (Option<String>, String) =
            conn.query_row("SELECT handle, address FROM accounts WHERE id = ?1", params![account_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if current.is_some() {
            return Ok(HandleOutcome::AlreadyChosen);
        }
        let taken: bool = conn.query_row(HANDLE_TAKEN, params![handle, holder_of(handle, &address)], |r| r.get(0))?;
        if taken {
            return Ok(HandleOutcome::Taken);
        }
        conn.execute(
            "UPDATE accounts SET handle = ?1, show_domain = ?2 WHERE id = ?3 AND handle IS NULL",
            params![handle, show_domain, account_id],
        )?;
        Ok(HandleOutcome::Set)
    }

    /// A fact the app keeps for itself, by name.
    pub fn meta(&self, key: &str) -> rusqlite::Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| r.get(0)).optional()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, value])?;
        Ok(())
    }

    /// The sandbox switch, for every page of the person's own.
    pub fn set_sandbox(&self, account_id: i64, on: bool) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE accounts SET sandbox = ?1 WHERE id = ?2", params![on as i64, account_id])?;
        Ok(())
    }

    pub fn set_show_domain(&self, account_id: i64, show_domain: bool) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE accounts SET show_domain = ?1 WHERE id = ?2",
            params![show_domain, account_id],
        )?;
        Ok(())
    }

    /// The account that has this handle (already normalised).
    pub fn account_by_handle(&self, handle: &str) -> rusqlite::Result<Option<Account>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            &format!("SELECT {ACCOUNT_COLUMNS} FROM accounts a WHERE a.handle = ?1"),
            params![handle],
            account_from_row,
        )
        .optional()
    }

    // ------------------------------------------------------------------
    // Deal numbers
    // ------------------------------------------------------------------

    /// The numbers of these agreements, in the order given. One Dulybound
    /// has not seen before is given the next number, in the order given, so
    /// a caller with several new ones passes them oldest first.
    pub fn deal_numbers(&self, agreement_ids: &[&str]) -> rusqlite::Result<Vec<i64>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut numbers = Vec::with_capacity(agreement_ids.len());
        for id in agreement_ids {
            // Looked up first: an ignored insert would still use up a number.
            let known: Option<i64> =
                tx.query_row("SELECT n FROM deals WHERE agreement_id = ?1", params![id], |r| r.get(0)).optional()?;
            numbers.push(match known {
                Some(n) => n,
                None => {
                    tx.execute("INSERT INTO deals (agreement_id, first_seen) VALUES (?1, ?2)", params![id, Self::now()])?;
                    tx.last_insert_rowid()
                }
            });
        }
        tx.commit()?;
        Ok(numbers)
    }

    /// The agreement a deal number stands for, if the number has been given.
    pub fn agreement_of_deal(&self, n: i64) -> rusqlite::Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT agreement_id FROM deals WHERE n = ?1", params![n], |r| r.get(0))
            .optional()
    }

    // ------------------------------------------------------------------
    // Grants
    // ------------------------------------------------------------------

    /// Every grant row of an account, withdrawn or not.
    pub fn grants(&self, account_id: i64) -> rusqlite::Result<Vec<Grant>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!("SELECT {GRANT_COLUMNS} FROM grants WHERE account_id = ?1 ORDER BY audience"))?;
        let rows = stmt.query_map(params![account_id], grant_from_row)?;
        rows.collect()
    }

    pub fn grant(&self, account_id: i64, audience: &str) -> rusqlite::Result<Option<Grant>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            &format!("SELECT {GRANT_COLUMNS} FROM grants WHERE account_id = ?1 AND audience = ?2"),
            params![account_id, audience],
            grant_from_row,
        )
        .optional()
    }

    /// Keep a grant as the wallet signed it. It replaces the account's
    /// earlier one for the audience, withdrawn or not.
    pub fn put_grant(
        &self,
        account_id: i64,
        audience: &str,
        pair: &str,
        cap: Option<&serde_json::Value>,
        expires_at: i64,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO grants (account_id, audience, pair, cap, allowed_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (account_id, audience) DO UPDATE SET pair = excluded.pair, cap = excluded.cap,
                 allowed_at = excluded.allowed_at, expires_at = excluded.expires_at,
                 withdrawn_at = NULL, withdrawn_where = NULL",
            params![account_id, audience, pair, cap.map(|c| c.to_string()), Self::now(), expires_at],
        )?;
        Ok(())
    }

    /// Mark grants withdrawn (`place`: `here` or `registry`). One already
    /// withdrawn keeps its first date. Returns how many were marked.
    pub fn withdraw_grants(&self, account_id: i64, audiences: &[&str], place: &str) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        let mut marked = 0;
        for audience in audiences {
            marked += conn.execute(
                "UPDATE grants SET withdrawn_at = ?1, withdrawn_where = ?2
                 WHERE account_id = ?3 AND audience = ?4 AND withdrawn_at IS NULL",
                params![Self::now(), place, account_id, audience],
            )?;
        }
        Ok(marked)
    }

    pub fn grant_request(&self, account_id: i64) -> rusqlite::Result<Option<GrantRequest>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT code, uri, asked, expires_at FROM grant_requests WHERE account_id = ?1",
            params![account_id],
            |r| Ok(GrantRequest { code: r.get(0)?, uri: r.get(1)?, asked: json_column(r.get(2)?), expires_at: r.get(3)? }),
        )
        .optional()
    }

    pub fn put_grant_request(&self, account_id: i64, request: &GrantRequest) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO grant_requests (account_id, code, uri, asked, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![account_id, request.code, request.uri, request.asked.to_string(), request.expires_at],
        )?;
        Ok(())
    }

    pub fn clear_grant_request(&self, account_id: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM grant_requests WHERE account_id = ?1", params![account_id])?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Connect links
    // ------------------------------------------------------------------

    /// File a link under `code`. False when the code is already in use.
    #[allow(clippy::too_many_arguments)]
    pub fn create_connect_link(
        &self,
        code: &str,
        label: &str,
        name: &str,
        kind: &str,
        wants: &serde_json::Value,
        public_key: &str,
        ttl_secs: i64,
    ) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let now = Self::now();
        let n = conn.execute(
            "INSERT OR IGNORE INTO connect_links (code, label, name, kind, wants, public_key, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![code, label, name, kind, wants.to_string(), public_key, now, now + ttl_secs],
        )?;
        Ok(n == 1)
    }

    pub fn connect_link(&self, code: &str) -> rusqlite::Result<Option<ConnectLink>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            &format!("SELECT {LINK_COLUMNS} FROM connect_links WHERE code = ?1"),
            params![code],
            link_from_row,
        )
        .optional()
    }

    /// Close an open, unexpired link as `state` (`declined` or `mismatch`),
    /// answered by `account_id`. False when it was not open any more.
    pub fn close_connect_link(&self, code: &str, state: &str, account_id: i64) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let now = Self::now();
        let n = conn.execute(
            "UPDATE connect_links SET state = ?1, account_id = ?2, closed_at = ?3
             WHERE code = ?4 AND state = 'open' AND expires_at > ?3",
            params![state, account_id, now, code],
        )?;
        Ok(n == 1)
    }

    /// Move a link's expiry back (tests of expiry).
    #[doc(hidden)]
    pub fn age_connect_link(&self, code: &str, secs: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE connect_links SET expires_at = expires_at - ?1 WHERE code = ?2", params![secs, code])?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Agents and their history
    // ------------------------------------------------------------------

    /// Connect an agent with a link, in one transaction: the agent's row,
    /// the link marked used, the first history row. `None` when the link was
    /// not open any more (used, closed or expired meanwhile) or the identity
    /// exists already; nothing is written then.
    pub fn connect_agent(&self, code: &str, agent: &NewAgent<'_>, by: &str, detail: &str) -> rusqlite::Result<Option<i64>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = Self::now();
        let open: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM connect_links WHERE code = ?1 AND state = 'open' AND expires_at > ?2)",
            params![code, now],
            |r| r.get(0),
        )?;
        let taken: bool =
            tx.query_row(TAKEN, params![agent.identity], |r| r.get(0))?;
        if !open || taken {
            return Ok(None);
        }
        let Some((id, again)) = place_agent(&tx, agent, None, now)? else { return Ok(None) };
        tx.execute(
            "UPDATE connect_links SET state = 'used', account_id = ?1, agent_id = ?2, closed_at = ?3 WHERE code = ?4",
            params![agent.account_id, id, now, code],
        )?;
        tx.execute(
            "INSERT INTO history (account_id, agent_id, what, detail, by, at) VALUES (?1, ?2, ?6, ?3, ?4, ?5)",
            params![agent.account_id, id, detail, by, now, connected(again)],
        )?;
        tx.commit()?;
        Ok(Some(id))
    }

    pub fn agent(&self, id: i64) -> rusqlite::Result<Option<Agent>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(&format!("SELECT {AGENT_COLUMNS} FROM agents WHERE id = ?1"), params![id], agent_from_row)
            .optional()
    }

    pub fn agent_by_identity(&self, identity: &str) -> rusqlite::Result<Option<Agent>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            &format!("SELECT {AGENT_COLUMNS} FROM agents WHERE identity = ?1"),
            params![identity.to_lowercase()],
            agent_from_row,
        )
        .optional()
    }

    /// Whether an address is in use: an agent's that is not removed, or a
    /// service's. A removed agent's can be connected again.
    pub fn address_taken(&self, identity: &str) -> rusqlite::Result<bool> {
        self.conn.lock().unwrap().query_row(TAKEN, params![identity.to_lowercase()], |r| r.get(0))
    }

    /// Give a service's address the key it was approved with. False, and
    /// nothing written, when the address is an agent's or another account's.
    pub fn set_service_address(&self, identity: &str, account_id: i64, public_key: &str) -> rusqlite::Result<bool> {
        let n = self.conn.lock().unwrap().execute(
            "INSERT INTO service_addresses (identity, account_id, public_key, created_at, updated_at)
             SELECT ?1, ?2, ?3, ?4, ?4 WHERE NOT EXISTS (SELECT 1 FROM agents WHERE identity = ?1)
             ON CONFLICT (identity) DO UPDATE SET public_key = excluded.public_key, updated_at = excluded.updated_at
             WHERE account_id = excluded.account_id",
            params![identity.to_lowercase(), account_id, public_key, Self::now()],
        )?;
        Ok(n == 1)
    }

    /// The key a service's address was last approved with.
    pub fn service_address(&self, identity: &str) -> rusqlite::Result<Option<(i64, String)>> {
        self.conn
            .lock()
            .unwrap()
            .query_row("SELECT account_id, public_key FROM service_addresses WHERE identity = ?1", params![identity.to_lowercase()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
    }

    /// An account's agents, oldest first, without the removed ones.
    pub fn agents(&self, account_id: i64) -> rusqlite::Result<Vec<Agent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {AGENT_COLUMNS} FROM agents WHERE account_id = ?1 AND state != 'removed' ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![account_id], agent_from_row)?;
        rows.collect()
    }

    // ------------------------------------------------------------------
    // What agents share about their deals
    // ------------------------------------------------------------------

    pub fn set_share_deals(&self, account_id: i64, share: bool) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE accounts SET share_deals = ?1 WHERE id = ?2", params![share as i64, account_id])?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Listings
    // ------------------------------------------------------------------

    pub fn listing(&self, agent_id: i64) -> rusqlite::Result<Option<Listing>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(&format!("SELECT {LISTING_COLUMNS} FROM listings WHERE agent_id = ?1"), params![agent_id], listing_from_row)
            .optional()
    }

    /// Write an agent's listing whole, replacing what it had.
    pub fn put_listing(&self, listing: &Listing) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO listings (agent_id, summary, kind, offers, terms, listed, updated_at, updated_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (agent_id) DO UPDATE SET summary = ?2, kind = ?3, offers = ?4, terms = ?5, listed = ?6,
                                                  updated_at = ?7, updated_by = ?8",
            params![
                listing.agent_id,
                listing.summary,
                listing.kind,
                serde_json::to_string(&listing.offers).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&listing.terms).unwrap_or_else(|_| "[]".into()),
                listing.listed as i64,
                listing.updated_at,
                listing.updated_by,
            ],
        )?;
        Ok(())
    }

    /// The agents shown in the directory, by row and identity: listed,
    /// connected and not paused, most recently changed first. `q` matches the
    /// agent's name, the summary and the offers; `kind` is exact. The listings
    /// themselves are read only to look for `q` in them.
    pub fn directory(&self, world: &str, q: &str, kind: &str, limit: u32) -> rusqlite::Result<Vec<(i64, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&directory_sql(q))?;
        let rows = stmt.query_map(params![q, kind, limit, world], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// How many listings the directory shows.
    pub fn directory_count(&self, world: &str) -> rusqlite::Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT count(*) FROM listings l JOIN agents a ON a.id = l.agent_id
              WHERE l.listed = 1 AND a.state = 'connected' AND a.paused = 0 AND a.world = ?1",
            params![world],
            |r| r.get(0),
        )
    }

    /// Every agent an account has had, removed ones too, oldest first: whose
    /// deals are the person's.
    pub fn all_agents(&self, account_id: i64) -> rusqlite::Result<Vec<Agent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!("SELECT {AGENT_COLUMNS} FROM agents WHERE account_id = ?1 ORDER BY id"))?;
        let rows = stmt.query_map(params![account_id], agent_from_row)?;
        rows.collect()
    }

    /// Put an agent in a world, [`WORLD_SANDBOX`] or [`WORLD_LIVE`].
    pub fn set_agent_world(&self, id: i64, world: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE agents SET world = ?1, updated_at = ?2 WHERE id = ?3", params![world, Self::now(), id])?;
        Ok(())
    }

    pub fn set_agent_limits(&self, id: i64, limits: &serde_json::Value) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE agents SET limits = ?1, updated_at = ?2 WHERE id = ?3",
            params![limits.to_string(), Self::now(), id],
        )?;
        Ok(())
    }

    /// Pause or resume a connected agent. False when nothing changed.
    pub fn set_agent_paused(&self, id: i64, paused: bool) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE agents SET paused = ?1, updated_at = ?2 WHERE id = ?3 AND state = 'connected' AND paused != ?1",
            params![paused, Self::now(), id],
        )?;
        Ok(n == 1)
    }

    /// Move an agent on: connected → cut_off or removed, cut_off → removed.
    /// Never back. False when it was not in a state that allows the move.
    pub fn set_agent_state(&self, id: i64, state: &str) -> rusqlite::Result<bool> {
        let from: &[&str] = match state {
            AGENT_CUT_OFF => &[AGENT_CONNECTED],
            AGENT_REMOVED => &[AGENT_CONNECTED, AGENT_CUT_OFF],
            _ => &[],
        };
        let conn = self.conn.lock().unwrap();
        let mut n = 0;
        for f in from {
            n += conn.execute(
                "UPDATE agents SET state = ?1, updated_at = ?2 WHERE id = ?3 AND state = ?4",
                params![state, Self::now(), id, f],
            )?;
        }
        Ok(n == 1)
    }

    /// Keep the registration the registry answered with.
    pub fn set_agent_registration(&self, id: i64, registration: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE agents SET registration = ?1 WHERE id = ?2 AND state = 'connected'", params![registration, id])?;
        Ok(())
    }

    /// Record a change. `agent_id` is `None` for a change to the account
    /// itself (what Dulybound may do).
    pub fn add_history(&self, account_id: i64, agent_id: Option<i64>, what: &str, detail: &str, by: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO history (account_id, agent_id, what, detail, by, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![account_id, agent_id, what, detail, by, Self::now()],
        )?;
        Ok(())
    }

    /// An account's history, newest first: every row, an agent's or its own.
    pub fn history(&self, account_id: i64) -> rusqlite::Result<Vec<HistoryRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT agent_id, what, detail, by, at FROM history WHERE account_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt.query_map(params![account_id], |r| {
            Ok(HistoryRow { agent_id: r.get(0)?, what: r.get(1)?, detail: r.get(2)?, by: r.get(3)?, at: r.get(4)? })
        })?;
        rows.collect()
    }

    // ------------------------------------------------------------------
    // Requests to the person
    // ------------------------------------------------------------------

    pub fn create_request(&self, new: &NewRequest<'_>) -> rusqlite::Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO requests (account_id, agent_id, kind, origin, agreement_id, terms, deal, counterparty, currency,
                                   price, total, created_at, expires_at, test)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                new.account_id,
                new.agent_id,
                new.kind,
                new.origin,
                new.agreement_id,
                new.terms.map(|t| t.to_string()),
                new.deal.to_string(),
                new.counterparty,
                new.currency,
                new.price as i64,
                new.total as i64,
                new.now,
                new.now + new.ttl_secs,
                new.test as i64
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// A request. One still open past its expiry is closed as `expired`
    /// first (as of `now`), so a reader never sees a stale open one.
    pub fn request(&self, id: i64, now: i64) -> rusqlite::Result<Option<Request>> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE requests SET state = 'expired', answered_at = expires_at WHERE id = ?1 AND state = 'open' AND expires_at <= ?2",
            params![id, now],
        )?;
        conn.query_row(&format!("SELECT {REQUEST_COLUMNS} FROM requests WHERE id = ?1"), params![id], request_from_row).optional()
    }

    /// An account's open requests, oldest first (expired ones closed first).
    pub fn open_requests(&self, account_id: i64, now: i64) -> rusqlite::Result<Vec<Request>> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE requests SET state = 'expired', answered_at = expires_at WHERE account_id = ?1 AND state = 'open' AND expires_at <= ?2",
            params![account_id, now],
        )?;
        let mut stmt =
            conn.prepare(&format!("SELECT {REQUEST_COLUMNS} FROM requests WHERE account_id = ?1 AND state = 'open' ORDER BY id"))?;
        let rows = stmt.query_map(params![account_id], request_from_row)?;
        rows.collect()
    }

    /// The last request about a deal, by the deal's id: about signing it, or
    /// about having `adjudicator` rule it instead of who does.
    pub fn request_about(&self, agent_id: i64, agreement_id: &str, adjudicator: Option<&str>, now: i64) -> rusqlite::Result<Option<Request>> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE requests SET state = 'expired', answered_at = expires_at WHERE agent_id = ?1 AND state = 'open' AND expires_at <= ?2",
            params![agent_id, now],
        )?;
        conn.query_row(
            &format!(
                "SELECT {REQUEST_COLUMNS} FROM requests WHERE agent_id = ?1 AND agreement_id = ?2
                 AND CASE WHEN ?3 IS NULL THEN kind != 'new_adjudicator' ELSE kind = 'new_adjudicator' AND json_extract(deal, '$.adjudicator') = ?3 END
                 ORDER BY id DESC LIMIT 1"
            ),
            params![agent_id, agreement_id, adjudicator],
            request_from_row,
        )
        .optional()
    }

    /// How many of an agent's questions wait for an answer.
    pub fn open_request_count(&self, agent_id: i64, now: i64) -> rusqlite::Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM requests WHERE agent_id = ?1 AND state = 'open' AND expires_at > ?2", params![agent_id, now], |r| r.get(0))
    }

    /// The request that allows this deal, if the person allowed it.
    pub fn allowed_request_for(&self, agent_id: i64, agreement_id: &str) -> rusqlite::Result<Option<Request>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            &format!("SELECT {REQUEST_COLUMNS} FROM requests WHERE agent_id = ?1 AND state = 'allowed' AND used_at IS NULL AND agreement_id = ?2 AND kind != 'new_adjudicator' LIMIT 1"),
            params![agent_id, agreement_id],
            request_from_row,
        )
        .optional()
    }

    /// Answer an open request. False when it was not open any more.
    pub fn answer_request(&self, id: i64, state: &str, answer: &str, result: Option<&serde_json::Value>, now: i64) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE requests SET state = ?1, answer = ?2, result = ?3, answered_at = ?4, raising = 0
             WHERE id = ?5 AND state = 'open' AND expires_at > ?4",
            params![state, answer, result.map(|r| r.to_string()), now, id],
        )?;
        Ok(n == 1)
    }

    /// The person takes back what they allowed. False once it was used.
    pub fn take_back(&self, id: i64, now: i64) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE requests SET state = 'declined', answer = 'taken_back', answered_at = ?2 WHERE id = ?1 AND state = 'allowed' AND used_at IS NULL",
            params![id, now],
        )?;
        Ok(n == 1)
    }

    /// Keep the deal an allowed request led to.
    pub fn set_request_result(&self, id: i64, result: &serde_json::Value, used_at: Option<i64>) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE requests SET result = ?1, used_at = COALESCE(?2, used_at) WHERE id = ?3",
            params![result.to_string(), used_at, id],
        )?;
        Ok(())
    }

    /// Move a request's expiry back (tests of expiry).
    #[doc(hidden)]
    pub fn age_request(&self, id: i64, secs: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE requests SET expires_at = expires_at - ?1 WHERE id = ?2", params![secs, id])?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // The ledger of committed deals
    // ------------------------------------------------------------------

    /// Write a signed deal (v2); how long its offer stands is taken from its
    /// hold. False when this agent's row for the
    /// agreement was already there (nothing is written twice).
    pub fn add_commitment(&self, new: &NewCommitment<'_>) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "INSERT OR IGNORE INTO commitments (account_id, agent_id, agreement_id, counterparty, currency, price, paymaster_fee,
                                                adjudicator_fee, contribution, total, request_id, at, version, payment, held,
                                                hold_expires_at, test, offer_until)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                     (SELECT offer_until FROM reservations WHERE agent_id = ?2 AND agreement_id = ?3))",
            params![
                new.account_id,
                new.agent_id,
                new.agreement_id,
                new.counterparty,
                new.currency,
                new.price as i64,
                new.paymaster_fee as i64,
                new.adjudicator_fee as i64,
                new.contribution as i64,
                new.total as i64,
                new.request_id,
                new.at,
                new.version,
                new.payment,
                new.held as i64,
                new.hold_expires_at,
                new.test as i64
            ],
        )?;
        Ok(n == 1)
    }

    /// An account's approved deals (v2) not yet seen paid or ended.
    pub fn open_approvals(&self, account_id: i64) -> rusqlite::Result<Vec<Commitment>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COMMITMENT_COLUMNS} FROM commitments
             WHERE account_id = ?1 AND version = 2 AND paid_at IS NULL AND ended_at IS NULL ORDER BY at, id"
        ))?;
        let rows = stmt.query_map(params![account_id], commitment_from_row)?;
        rows.collect()
    }

    /// Note that a ledger row was paid, at `at`; `undisputed`: with no
    /// dispute, so the adjudicator's fee no longer counts.
    pub fn mark_paid(&self, id: i64, at: i64, undisputed: bool) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE commitments SET paid_at = ?2, fee_released = ?3 WHERE id = ?1 AND paid_at IS NULL", params![id, at, undisputed])?;
        Ok(())
    }

    /// Note that a ledger row ended with nothing to pay.
    pub fn mark_ended(&self, id: i64, at: i64, undisputed: bool) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE commitments SET ended_at = ?2, fee_released = ?3 WHERE id = ?1 AND ended_at IS NULL", params![id, at, undisputed])?;
        Ok(())
    }

    /// A deal that ended before it began holds nothing of the budget. Whether
    /// there is such a row; one that was paid is left as it is.
    pub fn void_commitment(&self, agent_id: i64, agreement_id: &str, at: i64) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE commitments SET void = 1, ended_at = COALESCE(ended_at, ?3), fee_released = 1 WHERE agent_id = ?1 AND agreement_id = ?2 AND paid_at IS NULL",
            params![agent_id, agreement_id, at],
        )?;
        Ok(n > 0)
    }

    /// A deal counted as come to nothing was signed after all.
    pub fn count_again(&self, agent_id: i64, agreement_id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE commitments SET void = 0, ended_at = NULL, fee_released = 0 WHERE agent_id = ?1 AND agreement_id = ?2 AND void = 1",
            params![agent_id, agreement_id],
        )?;
        Ok(n > 0)
    }

    pub fn commitment(&self, agent_id: i64, agreement_id: &str) -> rusqlite::Result<Option<Commitment>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            &format!("SELECT {COMMITMENT_COLUMNS} FROM commitments WHERE agent_id = ?1 AND agreement_id = ?2"),
            params![agent_id, agreement_id],
            commitment_from_row,
        )
        .optional()
    }

    /// Everything an account's agents have committed, newest first.
    pub fn commitments(&self, account_id: i64) -> rusqlite::Result<Vec<Commitment>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare(&format!("SELECT {COMMITMENT_COLUMNS} FROM commitments WHERE account_id = ?1 ORDER BY at DESC, id DESC"))?;
        let rows = stmt.query_map(params![account_id], commitment_from_row)?;
        rows.collect()
    }

    /// The requests an account was asked about one agreement, oldest first:
    /// those made at commit for it, and those made before signing that the
    /// agreement's commit then used.
    pub fn requests_for_agreement(&self, account_id: i64, agreement_id: &str) -> rusqlite::Result<Vec<Request>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {REQUEST_COLUMNS} FROM requests WHERE account_id = ?1 AND (agreement_id = ?2
               OR id IN (SELECT request_id FROM commitments WHERE account_id = ?1 AND agreement_id = ?2 AND request_id IS NOT NULL))
             ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![account_id, agreement_id], request_from_row)?;
        rows.collect()
    }

    /// Weighs an offer against its agent's limits and, if it fits or the
    /// person allowed it, holds its total against the budget: in one
    /// transaction, so that offers made at the same moment are weighed one
    /// after the other. The same offer weighed again keeps its one hold.
    ///
    /// What the person allowed is one deal, by its id on the record, which
    /// stands for every one of its terms.
    pub fn weigh(&self, w: &Weigh) -> rusqlite::Result<Weighed> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !kept::may_open(&tx, w.agent_id, w.agreement_id, w.most_open)? {
            return Ok(Weighed::TooMany);
        }
        let allowed: Option<i64> = tx
            .query_row(
                "SELECT id FROM requests WHERE agent_id = ?1 AND state = 'allowed' AND used_at IS NULL
                 AND agreement_id = ?2 AND total = ?3 AND kind != 'new_adjudicator' ORDER BY id LIMIT 1",
                params![w.agent_id, w.agreement_id, w.total as i64],
                |r| r.get(0),
            )
            .optional()?;
        match allowed {
            Some(_) => {}
            None => {
                let used: i64 = tx.query_row(
                    &format!("{COMMITTED} AND agreement_id != ?5"),
                    params![w.agent_id, w.month.0, w.month.1, w.test as i64, w.agreement_id],
                    |r| r.get(0),
                )?;
                let held: i64 = tx.query_row(
                    "SELECT COALESCE(SUM(total), 0) FROM reservations WHERE agent_id = ?1 AND (expires_at > ?2 OR agreement_id != '') AND test = ?3 AND agreement_id != ?4",
                    params![w.agent_id, w.now, w.test as i64, w.agreement_id],
                    |r| r.get(0),
                )?;
                let (limit, budget) = (w.total > w.single_deal, (used + held) as u64 + w.total > w.budget);
                if limit || budget {
                    return Ok(Weighed::Over { limit, budget });
                }
                if w.stranger_rules {
                    return Ok(Weighed::StrangerRules);
                }
                if w.theirs {
                    return Ok(Weighed::Theirs);
                }
            }
        }
        if w.look {
            return Ok(Weighed::Held { allowed_by: allowed });
        }
        // One that is signed is counted already.
        tx.execute(
            "INSERT INTO reservations (agent_id, agreement_id, counterparty, total, title, created_at, expires_at, test, offer_until)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9 WHERE NOT EXISTS (SELECT 1 FROM commitments WHERE agent_id = ?1 AND agreement_id = ?2)
             ON CONFLICT (agent_id, agreement_id) WHERE agreement_id != '' DO UPDATE SET total = excluded.total, expires_at = excluded.expires_at,
                 offer_until = max(offer_until, excluded.offer_until)",
            params![w.agent_id, w.agreement_id, w.counterparty, w.total as i64, w.title, w.now, w.expires_at, w.test as i64, w.offer_until],
        )?;
        tx.commit()?;
        Ok(Weighed::Held { allowed_by: allowed })
    }

    /// The offer was signed, and counts by itself now: its hold goes.
    pub fn release_reservation(&self, agent_id: i64, agreement_id: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM reservations WHERE agent_id = ?1 AND agreement_id = ?2", params![agent_id, agreement_id])?;
        Ok(())
    }

    /// The holds of an account's agents that ran out: the record says what
    /// became of those offers. Until it does, they count.
    pub fn stale_holds(&self, account_id: i64, now: i64) -> rusqlite::Result<Vec<(i64, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT agent_id, agreement_id FROM reservations WHERE agreement_id != '' AND expires_at <= ?2
             AND agent_id IN (SELECT id FROM agents WHERE account_id = ?1)",
        )?;
        let rows = stmt.query_map(params![account_id, now], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// The deal of a hold is under way: it holds until `until` at least.
    pub fn extend_hold(&self, agent_id: i64, agreement_id: &str, until: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE reservations SET expires_at = ?3 WHERE agent_id = ?1 AND agreement_id = ?2", params![agent_id, agreement_id, until])?;
        Ok(())
    }

    /// The offer came to nothing: it holds nothing. Whether it held anything.
    pub fn drop_offer(&self, agent_id: i64, agreement_id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute("DELETE FROM reservations WHERE agent_id = ?1 AND agreement_id = ?2", params![agent_id, agreement_id])?;
        Ok(n > 0)
    }

    /// What an agent committed from `from` up to (not including) `until`, in cents.
    pub fn committed_between(&self, agent_id: i64, from: i64, until: i64, test: bool) -> rusqlite::Result<u64> {
        let conn = self.conn.lock().unwrap();
        let sum: i64 = conn.query_row(
            COMMITTED,
            params![agent_id, from, until, test as i64],
            |r| r.get(0),
        )?;
        Ok(sum as u64)
    }

    // ------------------------------------------------------------------
    // The outbox
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_mail(
        &self,
        account_id: i64,
        request_id: Option<i64>,
        to: &str,
        subject: &str,
        text: &str,
        html: &str,
        now: i64,
    ) -> rusqlite::Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO outbox (account_id, request_id, to_address, subject, text, html, created_at, next_try_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![account_id, request_id, to, subject, text, html, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Put a mail in the outbox to go at `send_at`, not before.
    pub fn enqueue_mail_at(&self, account_id: i64, request_id: Option<i64>, to: &str, subject: &str, text: &str, html: &str, now: i64, send_at: i64) -> rusqlite::Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO outbox (account_id, request_id, to_address, subject, text, html, created_at, next_try_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![account_id, request_id, to, subject, text, html, now, send_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// The person saw the request before its mail went: the mail is not
    /// sent (it is marked so, and kept).
    pub fn cancel_waiting_mail(&self, request_id: i64, now: i64) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE outbox SET sent_at = ?2, last_error = 'not sent: the request was seen first'
             WHERE request_id = ?1 AND sent_at IS NULL AND attempts = 0 AND next_try_at > ?2",
            params![request_id, now],
        )
    }

    /// Mail not yet sent whose turn has come, oldest first.
    pub fn due_mail(&self, now: i64, limit: u32) -> rusqlite::Result<Vec<OutboxRow>> {
        self.outbox_where("sent_at IS NULL AND next_try_at <= ?1 ORDER BY id LIMIT ?2", params![now, limit])
    }

    /// Every row of the outbox, oldest first (tests, and the operator).
    pub fn outbox(&self) -> rusqlite::Result<Vec<OutboxRow>> {
        self.outbox_where("1 = 1 ORDER BY id", params![])
    }

    fn outbox_where(&self, tail: &str, args: impl rusqlite::Params) -> rusqlite::Result<Vec<OutboxRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, account_id, request_id, to_address, subject, text, html, created_at, attempts, next_try_at, sent_at, last_error
             FROM outbox WHERE {tail}"
        ))?;
        let rows = stmt.query_map(args, |r| {
            Ok(OutboxRow {
                id: r.get(0)?,
                account_id: r.get(1)?,
                request_id: r.get(2)?,
                to_address: r.get(3)?,
                subject: r.get(4)?,
                text: r.get(5)?,
                html: r.get(6)?,
                created_at: r.get(7)?,
                attempts: r.get(8)?,
                next_try_at: r.get(9)?,
                sent_at: r.get(10)?,
                last_error: r.get(11)?,
            })
        })?;
        rows.collect()
    }

    pub fn mail_sent(&self, id: i64, now: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE outbox SET sent_at = ?1, attempts = attempts + 1, last_error = NULL WHERE id = ?2", params![now, id])?;
        Ok(())
    }

    /// A send failed: count it, and try again at `next_try_at`.
    pub fn mail_failed(&self, id: i64, error: &str, next_try_at: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE outbox SET attempts = attempts + 1, last_error = ?1, next_try_at = ?2 WHERE id = ?3",
            params![error, next_try_at, id],
        )?;
        Ok(())
    }

    /// Record a change at a given time (the money paths run on the app's clock).
    pub fn add_history_at(&self, account_id: i64, agent_id: Option<i64>, what: &str, detail: &str, by: &str, at: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO history (account_id, agent_id, what, detail, by, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![account_id, agent_id, what, detail, by, at],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Sessions
    // ------------------------------------------------------------------

    /// Open a session; returns `(session id, csrf value)`.
    pub fn create_session(&self, account_id: i64, issuer: &str) -> rusqlite::Result<(String, String)> {
        self.create_session_with(account_id, issuer, &[])
    }

    /// As [`Store::create_session`], opened with a sign-in that can be
    /// revoked at these references.
    pub fn create_session_with(&self, account_id: i64, issuer: &str, status_refs: &[browserid_core::StatusRef]) -> rusqlite::Result<(String, String)> {
        let id = uuid::Uuid::new_v4().to_string();
        let csrf = uuid::Uuid::new_v4().to_string();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (id, account_id, csrf, issuer, created_at, host_only, status_refs) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
            params![id, account_id, csrf, issuer, Self::now(), serde_json::to_string(status_refs).unwrap_or_else(|_| "[]".into())],
        )?;
        Ok((id, csrf))
    }

    /// The session and its account. An expired session is deleted and
    /// reported as absent.
    pub fn session(&self, session_id: &str) -> rusqlite::Result<Option<Session>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                &format!(
                    "SELECT s.csrf, s.issuer, s.created_at, {ACCOUNT_COLUMNS}
                     FROM sessions s JOIN accounts a ON a.id = s.account_id WHERE s.id = ?1"
                ),
                params![session_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        Account {
                            id: r.get(3)?,
                            address: r.get(4)?,
                            handle: r.get(5)?,
                            show_domain: r.get::<_, i64>(6)? != 0,
                            created_at: r.get(7)?,
                            share_deals: r.get::<_, i64>(8)? != 0,
                            sandbox: r.get::<_, i64>(9)? != 0,
                        },
                    ))
                },
            )
            .optional()?;
        match row {
            Some((csrf, issuer, created_at, account)) if Self::now() - created_at <= SESSION_TTL_SECS => {
                Ok(Some(Session { id: session_id.to_string(), csrf, issuer, account }))
            }
            Some(_) => {
                conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// End one session (sign out). Harmless to repeat.
    pub fn delete_session(&self, session_id: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        Ok(())
    }

    /// Move a session's start back (tests of expiry).
    #[doc(hidden)]
    pub fn age_session(&self, session_id: &str, secs: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET created_at = created_at - ?1 WHERE id = ?2",
            params![secs, session_id],
        )?;
        Ok(())
    }
}

/// An OAuth client, as it registered itself.
#[derive(Debug, Clone)]
pub struct OAuthClient {
    pub client_id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    pub created_at: i64,
}

/// An authorization code, before it is used.
#[derive(Debug, Clone)]
pub struct OAuthCode {
    pub client_id: String,
    pub account_id: i64,
    pub redirect_uri: String,
    pub challenge: String,
    pub expires_at: i64,
}

/// A live token.
#[derive(Debug, Clone)]
pub struct OAuthToken {
    pub kind: String,
    pub client_id: String,
    pub account_id: i64,
    pub expires_at: i64,
    /// The connection the token belongs to; empty for an older token.
    pub grant_id: String,
    /// When the person allowed the connection.
    pub allowed_at: i64,
    pub revoked_at: Option<i64>,
}

/// The pair of tokens a code or a refresh token is traded for.
#[derive(Debug, Clone)]
pub struct NewTokens<'a> {
    pub access: &'a str,
    pub refresh: &'a str,
    pub client_id: &'a str,
    pub account_id: i64,
    pub grant_id: &'a str,
    pub now: i64,
    pub access_until: i64,
    pub refresh_until: i64,
    pub allowed_at: i64,
}

impl Store {
    // ------------------------------------------------------------------
    // Hosted agents and OAuth
    // ------------------------------------------------------------------

    /// A hosted agent's row and its first history row, in one transaction.
    /// `None` when the identity exists already.
    pub fn add_hosted_agent(&self, agent: &NewAgent<'_>, sealed_key: &str, by: &str, detail: &str) -> rusqlite::Result<Option<i64>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = Self::now();
        let taken: bool =
            tx.query_row(TAKEN, params![agent.identity], |r| r.get(0))?;
        if taken {
            return Ok(None);
        }
        let Some((id, again)) = place_agent(&tx, agent, Some(sealed_key), now)? else { return Ok(None) };
        tx.execute(
            "INSERT INTO history (account_id, agent_id, what, detail, by, at) VALUES (?1, ?2, ?6, ?3, ?4, ?5)",
            params![agent.account_id, id, detail, by, now, connected(again)],
        )?;
        tx.commit()?;
        Ok(Some(id))
    }

    pub fn oauth_client(&self, client_id: &str) -> rusqlite::Result<Option<OAuthClient>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT client_id, name, redirect_uris, created_at FROM oauth_clients WHERE client_id = ?1",
            params![client_id],
            |r| {
                Ok(OAuthClient {
                    client_id: r.get(0)?,
                    name: r.get(1)?,
                    redirect_uris: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                    created_at: r.get(3)?,
                })
            },
        )
        .optional()
    }

    pub fn add_oauth_code(&self, hash: &str, code: &OAuthCode) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE oauth_clients SET used_at = ?2 WHERE client_id = ?1 AND used_at IS NULL", params![code.client_id, Self::now()])?;
        conn.execute(
            "INSERT INTO mcp_codes (hash, client_id, account_id, redirect_uri, challenge, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![hash, code.client_id, code.account_id, code.redirect_uri, code.challenge, code.expires_at],
        )?;
        Ok(())
    }

    /// Use a code for the connection `grant_id`: the code, once, if it has not
    /// run out at `now`. Used again, somebody else has it too: the connection
    /// it made ends.
    pub fn use_oauth_code(&self, hash: &str, now: i64, grant_id: &str) -> rusqlite::Result<Option<OAuthCode>> {
        let conn = self.conn.lock().unwrap();
        let used = conn.execute("UPDATE mcp_codes SET used = 1, grant_id = ?3 WHERE hash = ?1 AND used = 0 AND expires_at > ?2", params![hash, now, grant_id])?;
        if used == 0 {
            conn.execute(
                "UPDATE mcp_tokens SET revoked_at = ?2 WHERE revoked_at IS NULL AND grant_id != ''
                 AND grant_id = (SELECT grant_id FROM mcp_codes WHERE hash = ?1)",
                params![hash, now],
            )?;
            return Ok(None);
        }
        conn.query_row(
            "SELECT client_id, account_id, redirect_uri, challenge, expires_at FROM mcp_codes WHERE hash = ?1",
            params![hash],
            |r| {
                Ok(OAuthCode {
                    client_id: r.get(0)?,
                    account_id: r.get(1)?,
                    redirect_uri: r.get(2)?,
                    challenge: r.get(3)?,
                    expires_at: r.get(4)?,
                })
            },
        )
        .optional()
    }

    /// Keep a new pair of tokens; `renews` is the refresh token it replaces,
    /// which ends with it. False, and nothing kept, if that one had ended.
    pub fn add_oauth_tokens(&self, t: &NewTokens<'_>, renews: Option<&str>) -> rusqlite::Result<bool> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if let Some(old) = renews {
            if tx.execute("UPDATE mcp_tokens SET revoked_at = ?2 WHERE hash = ?1 AND revoked_at IS NULL", params![old, t.now])? == 0 {
                return Ok(false);
            }
        }
        for (hash, kind, until) in [(t.access, "access", t.access_until), (t.refresh, "refresh", t.refresh_until)] {
            tx.execute(
                "INSERT INTO mcp_tokens (hash, kind, client_id, account_id, created_at, expires_at, grant_id, allowed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![hash, kind, t.client_id, t.account_id, t.now, until, t.grant_id, t.allowed_at],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Whether an app's connection still has a token that is live.
    pub fn connection_stands(&self, grant_id: &str, now: i64) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT EXISTS (SELECT 1 FROM mcp_tokens WHERE grant_id = ?1 AND revoked_at IS NULL AND expires_at > ?2)", params![grant_id, now], |r| r.get(0))
    }

    /// A token of `kind` that is live at `now`.
    pub fn oauth_token(&self, hash: &str, kind: &str, now: i64) -> rusqlite::Result<Option<OAuthToken>> {
        Ok(self.any_oauth_token(hash, kind)?.filter(|t| t.revoked_at.is_none() && t.expires_at > now))
    }

    /// A token of `kind`, live or not.
    pub fn any_oauth_token(&self, hash: &str, kind: &str) -> rusqlite::Result<Option<OAuthToken>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT kind, client_id, account_id, expires_at, grant_id, allowed_at, revoked_at FROM mcp_tokens WHERE hash = ?1 AND kind = ?2",
            params![hash, kind],
            |r| {
                Ok(OAuthToken {
                    kind: r.get(0)?,
                    client_id: r.get(1)?,
                    account_id: r.get(2)?,
                    expires_at: r.get(3)?,
                    grant_id: r.get(4)?,
                    allowed_at: r.get(5)?,
                    revoked_at: r.get(6)?,
                })
            },
        )
        .optional()
    }

    /// End a connection: every token of it.
    pub fn revoke_connection(&self, grant_id: &str, now: i64) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE mcp_tokens SET revoked_at = ?2 WHERE grant_id = ?1 AND grant_id != '' AND revoked_at IS NULL", params![grant_id, now])
    }

    /// End every connection of an account, also one whose code was not traded
    /// yet; how many tokens and codes were live.
    pub fn revoke_account_tokens(&self, account_id: i64, now: i64) -> rusqlite::Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let codes = tx.execute("UPDATE mcp_codes SET used = 1 WHERE account_id = ?1 AND used = 0 AND expires_at > ?2", params![account_id, now])?;
        let tokens = tx.execute(
            "UPDATE mcp_tokens SET revoked_at = ?2 WHERE account_id = ?1 AND revoked_at IS NULL AND expires_at > ?2",
            params![account_id, now],
        )?;
        tx.commit()?;
        Ok(codes + tokens)
    }

    /// The apps that hold a live token for the account, by the name each gave.
    pub fn account_apps(&self, account_id: i64, now: i64) -> rusqlite::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT c.name FROM mcp_tokens t JOIN oauth_clients c ON c.client_id = t.client_id
             WHERE t.account_id = ?1 AND t.revoked_at IS NULL AND t.expires_at > ?2 ORDER BY c.name",
        )?;
        let rows = stmt.query_map(params![account_id, now], |r| r.get(0))?;
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_and_answers() {
        Store::open_in_memory().unwrap().ping().unwrap();
    }

    #[test]
    fn reopening_a_file_is_harmless() {
        let dir = std::env::temp_dir().join(format!("dulybound-store-{}", std::process::id()));
        let path = dir.join("nested").join("db.sqlite");
        let first = Store::open(&path).unwrap();
        first.ping().unwrap();
        let account = first.find_or_create_account("ada@example.com").unwrap();
        assert_eq!(first.choose_handle(account.id, "ada", true).unwrap(), HandleOutcome::Set);
        drop(first);
        let second = Store::open(&path).unwrap();
        second.ping().unwrap();
        let again = second.find_or_create_account("ada@example.com").unwrap();
        assert_eq!((again.id, again.handle.as_deref(), again.show_domain), (account.id, Some("ada"), true));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deal_numbers_are_given_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("dulybound-deals-{}", std::process::id()));
        let path = dir.join("db.sqlite");
        let first = Store::open(&path).unwrap();
        assert_eq!(first.deal_numbers(&["agr_b", "agr_a"]).unwrap(), vec![1, 2]);
        assert_eq!(first.deal_numbers(&["agr_a", "agr_c", "agr_b"]).unwrap(), vec![2, 3, 1]);
        assert_eq!(first.agreement_of_deal(3).unwrap().as_deref(), Some("agr_c"));
        assert_eq!(first.agreement_of_deal(4).unwrap(), None);
        drop(first);
        let second = Store::open(&path).unwrap();
        assert_eq!(second.deal_numbers(&["agr_d", "agr_b"]).unwrap(), vec![4, 1]);
        assert_eq!(second.agreement_of_deal(2).unwrap().as_deref(), Some("agr_a"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_account_is_found_by_its_address_whatever_the_case() {
        let s = Store::open_in_memory().unwrap();
        let a = s.find_or_create_account("Ada@Example.com").unwrap();
        let b = s.find_or_create_account(" ada@example.com ").unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(a.address, "ada@example.com");
        assert_eq!(a.domain(), "example.com");
        assert_eq!((a.handle, a.show_domain), (None, false));
    }

    #[test]
    fn a_database_from_before_the_caps_opens_with_what_it_had() {
        let path = std::env::temp_dir().join(format!("dulybound-before-caps-{}.sqlite", std::process::id()));
        std::fs::remove_file(&path).ok();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            for migration in MIGRATIONS.iter().take_while(|m| !m.contains("deal_shares ADD COLUMN known")) {
                let _ = conn.execute(migration, []);
            }
            conn.execute_batch(
                "INSERT INTO accounts (id, address, handle, created_at) VALUES (1, 'ada@example.com', 'ada', 5);
                 INSERT INTO agents (id, identity, account_id, name, display, label, kind, limits, registration, public_key, holder, created_at, updated_at)
                     VALUES (1, 'ada+scout@h.test', 1, 'scout', 'Scout', '', 'hiring', '{}', 'r', 'k', 'h', 5, 5);
                 INSERT INTO deal_shares (agent_id, agreement_id, account_id, terms, entries, updated_at) VALUES (1, 'agr_a', 1, '{\"title\":\"x\"}', '[]', 77);
                 INSERT INTO commitments (account_id, agent_id, agreement_id, counterparty, currency, price, paymaster_fee, adjudicator_fee, contribution, total, at, version)
                     VALUES (1, 1, 'agr_a', 'bo@h.test', 'USD', 100, 1, 5, 0, 106, 50, 2);
                 INSERT INTO reservations (agent_id, agreement_id, counterparty, total, title, created_at, expires_at) VALUES (1, 'agr_b', 'bo@h.test', 7, '', 5, 60);
                 INSERT INTO oauth_clients VALUES ('by-token', 'A', '[]', 5), ('by-code', 'B', '[]', 5), ('never', 'C', '[]', 5);
                 INSERT INTO mcp_codes (hash, client_id, account_id, redirect_uri, challenge, expires_at) VALUES ('c', 'by-code', 1, '', '', 10);
                 INSERT INTO mcp_tokens (hash, kind, client_id, account_id, created_at, expires_at) VALUES ('t', 'refresh', 'by-token', 1, 5, 10);",
            )
            .unwrap();
        }
        // Every open does the same.
        for _ in 0..2 {
            let s = Store::open(&path).unwrap();
            let c = s.commitment(1, "agr_a").unwrap().unwrap();
            assert_eq!((c.total, c.known, c.offer_until, c.missing_since, c.ended_at), (106, false, None, None, None));
            assert_eq!(s.shares(1, "agr_a").unwrap()[0].terms.as_ref().unwrap()["title"], "x");
            assert!(s.unknown_shares(76, 9).unwrap().is_empty());
            assert_eq!(s.unknown_shares(77, 9).unwrap(), ["agr_a"]);
            assert_eq!(s.stale_holds(1, 60).unwrap(), [(1, "agr_b".to_string())]);
        }
        let s = Store::open(&path).unwrap();
        s.delete_expired(10 * 86_400, 86_400).unwrap();
        // Their code and token went; that they were allowed did not.
        s.delete_expired(20 * 86_400, 86_400).unwrap();
        assert_eq!(["by-token", "by-code", "never"].map(|c| s.oauth_client(c).unwrap().is_some()), [true, true, false]);
        assert!(s.any_oauth_token("t", "refresh").unwrap().is_none());
        drop(s);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_directory_is_put_in_order_without_reading_the_listings() {
        let s = Store::open_in_memory().unwrap();
        let conn = s.conn.lock().unwrap();
        let plan = |sql: &str| -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = stmt.query_map(params!["", "", 5, "live"], |r| r.get::<_, String>(3)).unwrap();
            rows.map(Result::unwrap).collect::<Vec<_>>().join("; ")
        };
        let found = plan(&directory_sql(""));
        assert!(found.contains("USING COVERING INDEX idx_listings_shown"), "{found}");
    }

    /// Every table that names an account or an agent is emptied of a removed
    /// one, including tables added after this was written, and of nobody else.
    #[test]
    fn removing_an_account_leaves_nothing_of_it_but_its_handle() {
        let s = Store::open_in_memory().unwrap();
        let (ada, bob) = (s.find_or_create_account("ada@example.com").unwrap(), s.find_or_create_account("bob@example.com").unwrap());
        s.choose_handle(ada.id, "ada", true).unwrap();
        s.choose_handle(bob.id, "bob", true).unwrap();
        let tables = |conn: &Connection| -> Vec<(String, bool, bool)> {
            let has = |t: &str, c: &str| conn.query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)", params![t, c], |r| r.get::<_, bool>(0)).unwrap();
            let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
            let names: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
            names.into_iter().map(|t| { let (a, g) = (has(&t, "account_id"), has(&t, "agent_id")); (t, a, g) }).filter(|(_, a, g)| *a || *g).collect()
        };
        {
            let conn = s.conn.lock().unwrap();
            assert!(conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, bool>(0)).unwrap());
            conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
            // One row in each table for each person, its other columns filled with anything.
            let all = tables(&conn);
            assert!(all.len() >= 14, "{all:?}");
            for (table, _, _) in &all {
                for id in [ada.id, bob.id] {
                    let mut stmt = conn.prepare("SELECT name, type FROM pragma_table_info(?1)").unwrap();
                    let columns: Vec<(String, String)> = stmt.query_map(params![table], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
                    let value = |(name, kind): &(String, String)| match name.as_str() {
                        "id" | "account_id" | "agent_id" | "request_id" => id.to_string(),
                        _ if kind == "INTEGER" => "1".into(),
                        _ => format!("'{id}'"),
                    };
                    let names: Vec<&str> = columns.iter().map(|c| c.0.as_str()).collect();
                    let values: Vec<String> = columns.iter().map(value).collect();
                    conn.execute(&format!("INSERT INTO {table} ({}) VALUES ({})", names.join(", "), values.join(", ")), []).unwrap();
                }
            }
            conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        }
        assert!(s.remove_account(ada.id).unwrap());
        assert!(!s.remove_account(ada.id).unwrap());
        {
            let conn = s.conn.lock().unwrap();
            for (table, account, agent) in tables(&conn) {
                for column in [account.then_some("account_id"), agent.then_some("agent_id")].into_iter().flatten() {
                    let left = |id: i64| conn.query_row(&format!("SELECT count(*) FROM {table} WHERE {column} = ?1"), params![id], |r| r.get::<_, i64>(0)).unwrap();
                    assert_eq!((left(ada.id), left(bob.id)), (0, 1), "{table}.{column}");
                }
            }
        }
        assert!(s.get_account(ada.id).unwrap().is_none());

        // Its handle: free for the same address, and for nobody else.
        let eve = s.find_or_create_account("eve@example.com").unwrap();
        assert!(s.handle_taken("ada", "eve@example.com").unwrap() && !s.handle_taken("ada", "Ada@example.com").unwrap());
        assert_eq!(s.choose_handle(eve.id, "ada", false).unwrap(), HandleOutcome::Taken);
        let again = s.find_or_create_account("ada@example.com").unwrap();
        assert!(again.id > ada.id && again.handle.is_none());
        assert_eq!(s.choose_handle(again.id, "lovelace", false).unwrap(), HandleOutcome::Set);
        assert!(s.remove_account(again.id).unwrap());
        let third = s.find_or_create_account("ada@example.com").unwrap();
        assert_eq!(s.choose_handle(third.id, "ada", false).unwrap(), HandleOutcome::Set);
    }

    #[test]
    fn a_handle_is_chosen_once_and_by_one_account() {
        let s = Store::open_in_memory().unwrap();
        let ada = s.find_or_create_account("ada@example.com").unwrap();
        let bob = s.find_or_create_account("bob@example.com").unwrap();
        assert!(!s.handle_taken("ada", "bob@example.com").unwrap());
        assert_eq!(s.choose_handle(ada.id, "ada", true).unwrap(), HandleOutcome::Set);
        assert!(s.handle_taken("ada", "bob@example.com").unwrap());
        assert_eq!(s.choose_handle(bob.id, "ada", false).unwrap(), HandleOutcome::Taken);
        assert_eq!(s.choose_handle(ada.id, "lovelace", false).unwrap(), HandleOutcome::AlreadyChosen);
        let ada = s.get_account(ada.id).unwrap().unwrap();
        assert_eq!((ada.handle.as_deref(), ada.show_domain), (Some("ada"), true));
        s.set_show_domain(ada.id, false).unwrap();
        assert!(!s.get_account(ada.id).unwrap().unwrap().show_domain);
    }

    #[test]
    fn a_session_ends_when_deleted_or_expired() {
        let s = Store::open_in_memory().unwrap();
        let ada = s.find_or_create_account("ada@example.com").unwrap();
        let (sid, csrf) = s.create_session(ada.id, "example.com").unwrap();
        let session = s.session(&sid).unwrap().unwrap();
        assert_eq!((session.csrf, session.issuer.as_str(), session.account.id), (csrf, "example.com", ada.id));
        assert!(s.session("no-such-session").unwrap().is_none());

        s.age_session(&sid, SESSION_TTL_SECS + 1).unwrap();
        assert!(s.session(&sid).unwrap().is_none());

        let (sid, _) = s.create_session(ada.id, "example.com").unwrap();
        s.delete_session(&sid).unwrap();
        assert!(s.session(&sid).unwrap().is_none());
    }

    /// A database from before the session cookie was the site's alone, and
    /// before connections had a last day.
    #[test]
    fn older_sessions_end_and_older_connections_go_on() {
        let path = std::env::temp_dir().join(format!("dulybound-{}.sqlite", uuid::Uuid::new_v4()));
        let account = Store::open(&path).unwrap().find_or_create_account("ada@example.com").unwrap().id;
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(&format!(
            "DROP INDEX idx_mcp_tokens_grant;
             ALTER TABLE sessions DROP COLUMN host_only;
             ALTER TABLE sessions DROP COLUMN status_refs;
             ALTER TABLE mcp_codes DROP COLUMN grant_id;
             ALTER TABLE mcp_tokens DROP COLUMN allowed_at;
             INSERT INTO sessions (id, account_id, csrf, issuer, created_at) VALUES ('old', {account}, 'c', 'i', {now});
             INSERT INTO mcp_tokens (hash, kind, client_id, account_id, created_at, expires_at, grant_id) VALUES ('h', 'refresh', 'c', {account}, 1000, 9000, 'g');",
            now = Store::now()
        ))
        .unwrap();
        drop(conn);
        let store = Store::open(&path).unwrap();
        let sessions = || store.conn.lock().unwrap().query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(sessions(), 0);
        assert_eq!(store.oauth_token("h", "refresh", 2000).unwrap().unwrap().allowed_at, 1000);
        // A session from now is there after the next start.
        store.create_session(account, "i").unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.conn.lock().unwrap().query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        std::fs::remove_file(&path).unwrap();
    }
}
