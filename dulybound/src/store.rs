//! SQLite store.
//!
//! Stage 0 has nothing to keep: the store opens, creates its schema and
//! answers a health check. Later stages add their tables to [`SCHEMA`] and,
//! for databases that already exist, a line to [`MIGRATIONS`].

use std::path::Path;
use std::sync::Mutex;

use rusqlite::Connection;

pub struct Store {
    conn: Mutex<Connection>,
}

/// Schema, shared by `open()` and the in-memory test constructor. Every
/// statement is `CREATE … IF NOT EXISTS`, so it runs on every open.
const SCHEMA: &str = r#"
    CREATE TABLE IF NOT EXISTS meta (
        key    TEXT PRIMARY KEY,
        value  TEXT NOT NULL
    );
"#;

/// Changes to tables that may already exist (SQLite has no ADD COLUMN IF NOT
/// EXISTS). Each runs on every open and its error is ignored, so each must be
/// safe to repeat: an `ALTER TABLE … ADD COLUMN` fails harmlessly the second
/// time. Append only; never edit or reorder a line that has shipped.
const MIGRATIONS: &[&str] = &[];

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

    /// The database answers a query (the health check).
    pub fn ping(&self) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT count(*) FROM meta", [], |r| r.get::<_, i64>(0))?;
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
        Store::open(&path).unwrap().ping().unwrap();
        Store::open(&path).unwrap().ping().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }
}
