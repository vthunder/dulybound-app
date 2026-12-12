//! SQLite store: accounts, sessions and deal numbers.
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

/// What became of a request to take a handle.
#[derive(Debug, PartialEq, Eq)]
pub enum HandleOutcome {
    Set,
    /// Another account has it.
    Taken,
    /// This account already has a handle; it was not changed.
    AlreadyChosen,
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
        created_at   INTEGER NOT NULL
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
"#;

/// Changes to tables that may already exist (SQLite has no ADD COLUMN IF NOT
/// EXISTS). Each runs on every open and its error is ignored, so each must be
/// safe to repeat: an `ALTER TABLE … ADD COLUMN` fails harmlessly the second
/// time. Append only; never edit or reorder a line that has shipped.
const MIGRATIONS: &[&str] = &[];

fn account_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: r.get(0)?,
        address: r.get(1)?,
        handle: r.get(2)?,
        show_domain: r.get::<_, i64>(3)? != 0,
        created_at: r.get(4)?,
    })
}

const ACCOUNT_COLUMNS: &str = "a.id, a.address, a.handle, a.show_domain, a.created_at";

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

    /// Some account has this handle (already normalised).
    pub fn handle_taken(&self, handle: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM accounts WHERE handle = ?1)",
            params![handle],
            |r| r.get(0),
        )
    }

    /// Give an account its handle (already normalised). A handle is chosen
    /// once: an account that has one keeps it.
    pub fn choose_handle(&self, account_id: i64, handle: &str, show_domain: bool) -> rusqlite::Result<HandleOutcome> {
        let conn = self.conn.lock().unwrap();
        let current: Option<String> = conn
            .query_row("SELECT handle FROM accounts WHERE id = ?1", params![account_id], |r| r.get(0))?;
        if current.is_some() {
            return Ok(HandleOutcome::AlreadyChosen);
        }
        let taken: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM accounts WHERE handle = ?1)",
            params![handle],
            |r| r.get(0),
        )?;
        if taken {
            return Ok(HandleOutcome::Taken);
        }
        conn.execute(
            "UPDATE accounts SET handle = ?1, show_domain = ?2 WHERE id = ?3 AND handle IS NULL",
            params![handle, show_domain, account_id],
        )?;
        Ok(HandleOutcome::Set)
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
    // Sessions
    // ------------------------------------------------------------------

    /// Open a session; returns `(session id, csrf value)`.
    pub fn create_session(&self, account_id: i64, issuer: &str) -> rusqlite::Result<(String, String)> {
        let id = uuid::Uuid::new_v4().to_string();
        let csrf = uuid::Uuid::new_v4().to_string();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (id, account_id, csrf, issuer, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, account_id, csrf, issuer, Self::now()],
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
    fn a_handle_is_chosen_once_and_by_one_account() {
        let s = Store::open_in_memory().unwrap();
        let ada = s.find_or_create_account("ada@example.com").unwrap();
        let bob = s.find_or_create_account("bob@example.com").unwrap();
        assert!(!s.handle_taken("ada").unwrap());
        assert_eq!(s.choose_handle(ada.id, "ada", true).unwrap(), HandleOutcome::Set);
        assert!(s.handle_taken("ada").unwrap());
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
}
