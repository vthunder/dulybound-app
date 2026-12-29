//! The certificates this server has issued, so that each can be revoked, and
//! the agents still to be retired at a registry.
//!
//! One row per identity and key. Its number is the bit the certificates carry
//! in the published list (`idp::status_list`). For an agent and for a service
//! the bit follows their own rows, so nothing can stop one here and forget
//! the list; a browser's is set when the person removes the browser.

use rusqlite::{params, OptionalExtension};

use super::{Store, AGENT_CONNECTED, AGENT_CUT_OFF, AGENT_REMOVED};

pub const ISSUED_AGENT: &str = "agent";
pub const ISSUED_BROWSER: &str = "browser";
pub const ISSUED_SERVICE: &str = "service";

/// A certificate about to be issued.
pub struct NewIssue<'a> {
    pub identity: &'a str,
    pub public_key: &'a str,
    /// The config key certified beside it, for a browser.
    pub config_key: Option<&'a str>,
    pub holder: &'a str,
    /// [`ISSUED_AGENT`], [`ISSUED_BROWSER`] or [`ISSUED_SERVICE`].
    pub kind: &'a str,
    pub account_id: i64,
    /// What the person is shown.
    pub label: &'a str,
}

/// A browser (or the window that approved a service) that holds certificates
/// for the person's handle.
#[derive(Debug, Clone)]
pub struct Browser {
    pub holder: String,
    pub label: String,
    pub since: i64,
    pub last_used: i64,
    pub config_keys: Vec<String>,
}

/// An agent stopped here whose registration is still to be retired.
#[derive(Debug, Clone)]
pub struct Retirement {
    pub id: i64,
    pub owner: String,
    pub identity: String,
    pub registration: String,
    pub tries: i64,
}

/// What makes an issued row's bit set. `?1`, `?2`: the record and the relay;
/// `?3`: now. An agent's certificate is good while it is connected, not
/// paused, holds this key, and its owner lets Dulybound manage agents.
const REVOKED: &str = "(i.revoked_at IS NOT NULL
    OR (i.kind = 'agent' AND NOT EXISTS (
        SELECT 1 FROM agents a WHERE a.identity = i.identity AND a.public_key = i.public_key AND a.state = 'connected' AND a.paused = 0
          AND (SELECT count(*) FROM grants g WHERE g.account_id = a.account_id AND g.audience IN (?1, ?2) AND g.withdrawn_at IS NULL AND g.expires_at > ?3) = 2))
    OR (i.kind = 'service' AND NOT EXISTS (
        SELECT 1 FROM service_addresses s WHERE s.identity = i.identity AND s.public_key = i.public_key)))";

/// `idx`: SQLite counts it from 1.
fn bit(r: &rusqlite::Row<'_>) -> rusqlite::Result<u64> {
    r.get::<_, i64>(0).map(|n| n as u64)
}

impl Store {
    /// The number for a certificate for this identity and key: the one it
    /// has, or a new one. `None` when that key was revoked: it gets no other
    /// certificate.
    pub fn issue(&self, new: &NewIssue<'_>) -> rusqlite::Result<Option<u64>> {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "INSERT INTO issued (identity, public_key, config_key, holder, kind, account, label, created_at, last_used)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
                 ON CONFLICT (identity, public_key) DO UPDATE SET config_key = excluded.config_key, holder = excluded.holder,
                     account = excluded.account, label = excluded.label, last_used = excluded.last_used
                 WHERE revoked_at IS NULL AND kind = excluded.kind
                 RETURNING idx",
                params![new.identity.to_lowercase(), new.public_key, new.config_key, new.holder, new.kind, new.account_id, new.label, Self::now()],
                bit,
            )
            .optional()
    }

    /// The number of a browser's certificate for a handle's identity, if it
    /// was issued, still stands, and the account it was issued to still has
    /// the handle. Notes that it was used.
    pub fn use_browser(&self, identity: &str, public_key: &str, handle: &str) -> rusqlite::Result<Option<u64>> {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "UPDATE issued SET last_used = ?4 WHERE identity = ?1 AND public_key = ?2 AND kind = 'browser' AND revoked_at IS NULL
                    AND account = (SELECT id FROM accounts WHERE handle = ?3) RETURNING idx",
                params![identity.to_lowercase(), public_key, handle, Self::now()],
                bit,
            )
            .optional()
    }

    /// Every number whose bit is set, and the highest number given.
    pub fn revoked(&self, audiences: [&str; 2], now: i64) -> rusqlite::Result<(Vec<u64>, u64)> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!("SELECT i.idx FROM issued i WHERE {REVOKED} ORDER BY i.idx"))?;
        let revoked = stmt.query_map(params![audiences[0], audiences[1], now], bit)?.collect::<rusqlite::Result<_>>()?;
        let last = conn.query_row("SELECT coalesce(max(idx), 0) FROM issued", [], bit)?;
        Ok((revoked, last))
    }

    /// Whether the person removed the browser this number was issued to.
    pub fn browser_removed(&self, idx: u64) -> rusqlite::Result<bool> {
        self.conn.lock().unwrap().query_row("SELECT EXISTS (SELECT 1 FROM issued WHERE idx = ?1 AND revoked_at IS NOT NULL)", params![idx as i64], |r| r.get(0))
    }

    /// The browsers that hold certificates for the person's handle, the one
    /// used last first. Those not used for longer than a certificate lasts
    /// (`since`) hold nothing any more.
    pub fn browsers(&self, account_id: i64, since: i64) -> rusqlite::Result<Vec<Browser>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT holder, label, created_at, last_used, config_key FROM issued
             WHERE account = ?1 AND kind = 'browser' AND revoked_at IS NULL AND last_used > ?2 ORDER BY last_used DESC, idx DESC",
        )?;
        let rows = stmt.query_map(params![account_id, since], |r| {
            Ok(Browser { holder: r.get(0)?, label: r.get(1)?, since: r.get(2)?, last_used: r.get(3)?, config_keys: r.get::<_, Option<String>>(4)?.into_iter().collect() })
        })?;
        let mut out: Vec<Browser> = Vec::new();
        for row in rows {
            let row = row?;
            match out.iter_mut().find(|b| b.holder == row.holder) {
                Some(b) => {
                    b.since = b.since.min(row.since);
                    b.config_keys.extend(row.config_keys);
                }
                None => out.push(row),
            }
        }
        Ok(out)
    }

    /// Remove a browser: none of its certificates is good any more, and every
    /// session but `keep` ends. Its config keys, or `None` if there is no
    /// such browser.
    pub fn remove_browser(&self, account_id: i64, holder: &str, keep: &str) -> rusqlite::Result<Option<Vec<String>>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let keys: Vec<Option<String>> = tx
            .prepare(
                "UPDATE issued SET revoked_at = ?3 WHERE account = ?1 AND holder = ?2 AND kind = 'browser' AND revoked_at IS NULL RETURNING config_key",
            )?
            .query_map(params![account_id, holder, Self::now()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if keys.is_empty() {
            return Ok(None);
        }
        tx.execute("DELETE FROM sessions WHERE account_id = ?1 AND id != ?2", params![account_id, keep])?;
        tx.commit()?;
        Ok(Some(keys.into_iter().flatten().collect()))
    }

    /// End every session of the person but `keep`.
    pub fn end_other_sessions(&self, account_id: i64, keep: &str) -> rusqlite::Result<usize> {
        self.conn.lock().unwrap().execute("DELETE FROM sessions WHERE account_id = ?1 AND id != ?2", params![account_id, keep])
    }

    // ------------------------------------------------------------------
    // Stopping an agent
    // ------------------------------------------------------------------

    /// Cut an agent off or remove it. It is stopped here with this one write,
    /// which also leaves its registration to be retired at the registry
    /// (`manager::keep_retiring`): nothing outside has to answer first.
    /// False when it already was in that state.
    pub fn stop_agent(&self, id: i64, state: &str, owner: &str) -> rusqlite::Result<bool> {
        debug_assert!([AGENT_CUT_OFF, AGENT_REMOVED].contains(&state));
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO retirements (owner, identity, registration, due)
             SELECT ?2, identity, registration, 0 FROM agents WHERE id = ?1 AND state = ?3",
            params![id, owner, AGENT_CONNECTED],
        )?;
        let changed = tx.execute(
            "UPDATE agents SET state = ?2, updated_at = ?3 WHERE id = ?1 AND (state = 'connected' OR (state = 'cut_off' AND ?2 = 'removed'))",
            params![id, state, Self::now()],
        )?;
        tx.commit()?;
        Ok(changed == 1)
    }

    fn retirements_where(&self, which: &str, value: &dyn rusqlite::ToSql) -> rusqlite::Result<Vec<Retirement>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!("SELECT id, owner, identity, registration, tries FROM retirements WHERE {which} ORDER BY id"))?;
        let rows = stmt.query_map([value], |r| Ok(Retirement { id: r.get(0)?, owner: r.get(1)?, identity: r.get(2)?, registration: r.get(3)?, tries: r.get(4)? }))?;
        rows.collect()
    }

    pub fn due_retirements(&self, now: i64) -> rusqlite::Result<Vec<Retirement>> {
        self.retirements_where("due <= ?1", &now)
    }

    /// Those still to be done for one agent's address, due or not.
    pub fn retirements_of(&self, identity: &str) -> rusqlite::Result<Vec<Retirement>> {
        self.retirements_where("identity = ?1", &identity.to_lowercase())
    }

    pub fn retirement_done(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.lock().unwrap().execute("DELETE FROM retirements WHERE id = ?1", params![id]).map(|_| ())
    }

    pub fn retirement_failed(&self, id: i64, due: i64) -> rusqlite::Result<()> {
        self.conn.lock().unwrap().execute("UPDATE retirements SET tries = tries + 1, due = ?2 WHERE id = ?1", params![id, due]).map(|_| ())
    }

    // ------------------------------------------------------------------
    // Sessions, by what they were opened with
    // ------------------------------------------------------------------

    /// Every session with the revocation references of its sign-in (JSON).
    pub fn sessions_opened_with(&self) -> rusqlite::Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, status_refs FROM sessions WHERE status_refs != '[]'")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }
}
