//! What is kept for others, and how much of it: what agents share of their
//! deals, how many deals an agent has open, how many agents apps made, and
//! the rows that go once nobody needs them.

use rusqlite::{params, OptionalExtension};

use super::{json_column, Share, Store, SESSION_TTL_SECS};

const DAY: i64 = 86_400;
/// An agent that asked to be connected may come late for what it was given.
const USED_LINK_SECS: i64 = 30 * DAY;

/// What an agent shares of one deal.
pub struct NewShare<'a> {
    pub agent_id: i64,
    pub account_id: i64,
    pub deal: &'a str,
    pub terms: Option<&'a serde_json::Value>,
    pub entries: &'a serde_json::Value,
    /// The index has the deal.
    pub known: bool,
    pub now: i64,
}

/// The most that is kept of it, in bytes and in deals.
pub struct ShareCaps {
    pub deal: u64,
    pub account: u64,
    pub unknown: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharing {
    Kept,
    /// This one deal's share would be too large.
    TooLarge,
    /// The account's shares would be, all together.
    Full,
    /// The agent shared as many deals nobody knows as it may.
    TooManyUnknown,
}

/// An app that never came as far as a code.
const UNUSED: &str = "used_at IS NULL AND NOT EXISTS (SELECT 1 FROM mcp_codes c WHERE c.client_id = oauth_clients.client_id)
    AND NOT EXISTS (SELECT 1 FROM mcp_tokens t WHERE t.client_id = oauth_clients.client_id)";

/// The deals an agent (`?1`) has open, offers it holds the budget for among
/// them, without the deal `?2`.
const OPEN_DEALS: &str = "SELECT (SELECT count(*) FROM commitments WHERE agent_id = ?1 AND agreement_id != ?2 AND version = 2 AND paid_at IS NULL AND ended_at IS NULL)
    + (SELECT count(*) FROM reservations WHERE agent_id = ?1 AND agreement_id != ?2 AND agreement_id != '')";
/// Whether the deal `?2` is one of them.
const IS_OPEN: &str = "SELECT EXISTS (SELECT 1 FROM commitments WHERE agent_id = ?1 AND agreement_id = ?2 AND version = 2 AND paid_at IS NULL AND ended_at IS NULL)
    OR EXISTS (SELECT 1 FROM reservations WHERE agent_id = ?1 AND agreement_id = ?2 AND agreement_id != '')";

/// Whether an agent may have this deal open: it is already, or there are
/// fewer than `most`.
pub(super) fn may_open(conn: &rusqlite::Connection, agent_id: i64, deal: &str, most: u64) -> rusqlite::Result<bool> {
    if conn.query_row(IS_OPEN, params![agent_id, deal], |r| r.get(0))? {
        return Ok(true);
    }
    let open: i64 = conn.query_row(OPEN_DEALS, params![agent_id, deal], |r| r.get(0))?;
    Ok((open as u64) < most)
}

impl Store {
    // ------------------------------------------------------------------
    // What agents share about their deals
    // ------------------------------------------------------------------

    /// Keep what an agent sent about a deal, in place of what it sent
    /// before. Terms it can no longer read do not take away those it could.
    /// Nothing is written unless all of it fits.
    pub fn add_share(&self, new: &NewShare<'_>, most: &ShareCaps) -> rusqlite::Result<Sharing> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let (terms, entries) = (new.terms.map(|t| t.to_string()), new.entries.to_string());
        // What was there: the size of its terms, of all of it, and whether the deal is known.
        let before: Option<(i64, i64, bool)> = tx
            .query_row(
                "SELECT coalesce(octet_length(terms), 0), coalesce(octet_length(terms), 0) + octet_length(entries), known FROM deal_shares WHERE agent_id = ?1 AND agreement_id = ?2",
                params![new.agent_id, new.deal],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (old_terms, old, was_known) = before.unwrap_or_default();
        let size = terms.as_ref().map_or(old_terms as u64, |t| t.len() as u64) + entries.len() as u64;
        if size > most.deal {
            return Ok(Sharing::TooLarge);
        }
        let all: i64 = tx.query_row(
            "SELECT coalesce(sum(coalesce(octet_length(terms), 0) + octet_length(entries)), 0) FROM deal_shares WHERE account_id = ?1",
            params![new.account_id],
            |r| r.get(0),
        )?;
        if size > old as u64 && (all - old) as u64 + size > most.account {
            return Ok(Sharing::Full);
        }
        if before.is_none() && !new.known {
            let unknown: i64 = tx.query_row("SELECT count(*) FROM deal_shares WHERE agent_id = ?1 AND known = 0", params![new.agent_id], |r| r.get(0))?;
            if unknown as u64 >= most.unknown {
                return Ok(Sharing::TooManyUnknown);
            }
        }
        tx.execute(
            "INSERT INTO deal_shares (agent_id, agreement_id, account_id, terms, entries, updated_at, first_at, known) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
             ON CONFLICT (agent_id, agreement_id) DO UPDATE SET terms = coalesce(?4, terms), entries = ?5, updated_at = ?6, known = ?7",
            params![new.agent_id, new.deal, new.account_id, terms, entries, new.now, new.known || was_known],
        )?;
        tx.commit()?;
        Ok(Sharing::Kept)
    }

    /// What an account's agents sent about one deal (one row per agent).
    pub fn shares(&self, account_id: i64, deal: &str) -> rusqlite::Result<Vec<Share>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT agent_id, terms, entries, updated_at FROM deal_shares WHERE agreement_id = ?1 AND account_id = ?2 ORDER BY agent_id",
        )?;
        let rows = stmt.query_map(params![deal, account_id], |r| {
            Ok(Share {
                agent_id: r.get(0)?,
                terms: r.get::<_, Option<String>>(1)?.map(json_column),
                entries: json_column(r.get(2)?),
                updated_at: r.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// The deals an agent shared that the index was not seen to have.
    pub fn unknown_shares_of(&self, agent_id: i64) -> rusqlite::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT agreement_id FROM deal_shares WHERE agent_id = ?1 AND known = 0")?;
        let rows = stmt.query_map(params![agent_id], |r| r.get(0))?;
        rows.collect()
    }

    /// Such deals of everybody's, first shared at `until` or before, oldest first.
    pub fn unknown_shares(&self, until: i64, limit: usize) -> rusqlite::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT agreement_id FROM deal_shares WHERE known = 0 AND first_at <= ?1 GROUP BY agreement_id ORDER BY min(first_at) LIMIT ?2")?;
        let rows = stmt.query_map(params![until, limit as i64], |r| r.get(0))?;
        rows.collect()
    }

    /// The index has this deal.
    pub fn share_known(&self, deal: &str) -> rusqlite::Result<()> {
        self.conn.lock().unwrap().execute("UPDATE deal_shares SET known = 1 WHERE agreement_id = ?1", params![deal])?;
        Ok(())
    }

    /// Deletes what was shared of a deal the index does not have, if that was
    /// at `until` or before.
    pub fn drop_unknown_share(&self, deal: &str, until: i64) -> rusqlite::Result<usize> {
        self.conn.lock().unwrap().execute("DELETE FROM deal_shares WHERE agreement_id = ?1 AND known = 0 AND first_at <= ?2", params![deal, until])
    }

    // ------------------------------------------------------------------
    // How many
    // ------------------------------------------------------------------

    /// Whether an agent may have this deal open ([`may_open`]).
    pub fn may_open(&self, agent_id: i64, deal: &str, most: u64) -> rusqlite::Result<bool> {
        may_open(&self.conn.lock().unwrap(), agent_id, deal, most)
    }

    /// The index has this signed deal.
    pub fn commitment_known(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.lock().unwrap().execute("UPDATE commitments SET known = 1, missing_since = NULL WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// The offer of this signed deal ended, and the index did not have it.
    pub fn commitment_missing(&self, id: i64, now: i64) -> rusqlite::Result<()> {
        self.conn.lock().unwrap().execute("UPDATE commitments SET missing_since = ?2 WHERE id = ?1 AND known = 0 AND missing_since IS NULL", params![id, now])?;
        Ok(())
    }

    /// A signed deal that came to nothing holds nothing of the budget. Not
    /// one the index ever had. Should the agent say again that it signed it,
    /// it counts again (`count_again`).
    pub fn give_up_commitment(&self, id: i64, now: i64) -> rusqlite::Result<bool> {
        let n = self.conn.lock().unwrap().execute(
            "UPDATE commitments SET void = 1, ended_at = ?2, fee_released = 1 WHERE id = ?1 AND known = 0 AND paid_at IS NULL AND ended_at IS NULL",
            params![id, now],
        )?;
        Ok(n > 0)
    }

    /// How many agents a person's apps made (or brought back) in the last
    /// `secs`.
    pub fn made_by_apps(&self, account_id: i64, secs: i64) -> rusqlite::Result<u64> {
        let n: i64 = self.conn.lock().unwrap().query_row(
            "SELECT count(*) FROM history h JOIN agents a ON a.id = h.agent_id
             WHERE h.account_id = ?1 AND h.at > ?2 AND h.what IN ('Connected', 'Connected again') AND a.sealed_key IS NOT NULL",
            params![account_id, Self::now() - secs],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    /// Move an account's history back (tests of a day's limit).
    #[doc(hidden)]
    pub fn age_history(&self, account_id: i64, secs: i64) -> rusqlite::Result<()> {
        self.conn.lock().unwrap().execute("UPDATE history SET at = at - ?1 WHERE account_id = ?2", params![secs, account_id])?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // What goes
    // ------------------------------------------------------------------

    /// Deletes what ran out a day ago or more: codes, tokens, links nobody
    /// used (one that was used stays a month) and sessions; and the apps that
    /// registered `unused_secs` ago and were never allowed by anybody. A token
    /// or code that was used stays until it would have run out: should it come
    /// a second time, its connection ends (`oauth.rs`). How many rows went.
    pub fn delete_expired(&self, now: i64, unused_secs: i64) -> rusqlite::Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut n = tx.execute(&format!("DELETE FROM oauth_clients WHERE {UNUSED} AND created_at <= ?1"), params![now - unused_secs])?;
        n += tx.execute("DELETE FROM mcp_codes WHERE expires_at <= ?1", params![now - DAY])?;
        n += tx.execute("DELETE FROM mcp_tokens WHERE expires_at <= ?1", params![now - DAY])?;
        n += tx.execute("DELETE FROM connect_links WHERE expires_at <= CASE state WHEN 'used' THEN ?1 ELSE ?2 END", params![now - USED_LINK_SECS, now - DAY])?;
        n += tx.execute("DELETE FROM sessions WHERE created_at < ?1", params![now - SESSION_TTL_SECS])?;
        tx.commit()?;
        Ok(n)
    }

    /// Keep an app that registered itself. Of those nobody ever allowed there
    /// are `most_unused` at most: the oldest make room, so that however many
    /// register, a person's own app can.
    pub fn add_oauth_client(&self, client_id: &str, name: &str, redirect_uris: &[String], most_unused: u64) -> rusqlite::Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            &format!("DELETE FROM oauth_clients WHERE client_id IN (SELECT client_id FROM oauth_clients WHERE {UNUSED} ORDER BY created_at DESC, rowid DESC LIMIT -1 OFFSET ?1)"),
            params![most_unused.saturating_sub(1) as i64],
        )?;
        tx.execute(
            "INSERT INTO oauth_clients (client_id, name, redirect_uris, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![client_id, name, serde_json::to_string(redirect_uris).unwrap_or_default(), Self::now()],
        )?;
        tx.commit()
    }
}
