//! Remembers what was synced. It is loaded whole in memory, and every change is written
//! to SQLite before being taken as done.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use rusqlite::{Connection, ErrorCode, TransactionBehavior, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::decide::Base;

/// The base of a path plus the data that avoids recomputing its hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub base: Base,
    pub path: String,
    pub size: i64,
    /// Unix nanoseconds.
    pub mtime: i64,
}

pub struct State {
    db: Connection,
    server_id: String,
    /// By `rustbox_api::key`.
    pub files: HashMap<String, Record>,
}

impl State {
    pub fn open(path: &Path) -> anyhow::Result<State> {
        State::load(path)
            .map_err(|e| match e.sqlite_error_code() {
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => anyhow::Error::new(rustbox_lock::Error::Held),
                _ => e.into(),
            })
            .context("open the state (is another client using this folder?)")
    }

    fn load(path: &Path) -> rusqlite::Result<State> {
        let db = Connection::open(path)?;
        // The exclusive lock keeps two clients from using the same folder. NORMAL is
        // enough: if a power cut loses the last notes, they are worked out again by
        // comparing the disk with the server.
        db.busy_timeout(Duration::from_millis(500))?;
        db.query_row("PRAGMA locking_mode=EXCLUSIVE", [], |_| Ok(()))?;
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        db.execute_batch(
            "PRAGMA synchronous=NORMAL;
            CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS files (key TEXT PRIMARY KEY, path TEXT NOT NULL, version INTEGER NOT NULL,
                sha256 TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS skipped (key TEXT PRIMARY KEY) WITHOUT ROWID;",
        )?;
        let now = OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default();
        db.execute("INSERT OR REPLACE INTO settings VALUES ('opened_at', ?)", [now])?;
        let server_id = db.query_row("SELECT COALESCE((SELECT value FROM settings WHERE name='server_id'), '')", [], |r| r.get(0))?;
        let files = db
            .prepare("SELECT key, path, version, sha256, size, mtime FROM files")?
            .query_map([], |r| {
                let base = Base { version: r.get(2)?, hash: r.get(3)? };
                Ok((r.get(0)?, Record { base, path: r.get(1)?, size: r.get(4)?, mtime: r.get(5)? }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(State { db, server_id, files })
    }

    pub fn set(&mut self, key: &str, r: Record) -> rusqlite::Result<()> {
        self.db.prepare_cached("INSERT OR REPLACE INTO files VALUES (?,?,?,?,?,?)")?.execute(params![
            key,
            r.path,
            r.base.version,
            r.base.hash,
            r.size,
            r.mtime
        ])?;
        self.files.insert(key.to_owned(), r);
        Ok(())
    }

    /// Whether the last time it stopped to ask before sending, and nobody answered.
    pub fn is_held(&self) -> rusqlite::Result<bool> {
        self.db.query_row("SELECT EXISTS (SELECT 1 FROM settings WHERE name='held')", [], |r| r.get(0))
    }

    pub fn set_held(&mut self, on: bool) -> rusqlite::Result<()> {
        let sql = if on { "INSERT OR REPLACE INTO settings VALUES ('held', '1')" } else { "DELETE FROM settings WHERE name='held'" };
        self.db.execute(sql, []).map(drop)
    }

    /// Out of the folders that this device doesn't keep, those that weren't taken out yet.
    pub fn use_skipped(&mut self, keys: HashSet<String>) -> rusqlite::Result<HashSet<String>> {
        let done: Vec<String> = self.db.prepare("SELECT key FROM skipped")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut left = keys;
        for key in done {
            if !left.remove(&key) {
                self.db.execute("DELETE FROM skipped WHERE key=?", [key])?; // it's kept again
            }
        }
        Ok(left)
    }

    /// From now on, what is missing in that folder was deleted by somebody.
    pub fn set_skipped(&mut self, key: &str) -> rusqlite::Result<()> {
        self.db.execute("INSERT OR REPLACE INTO skipped VALUES (?)", [key]).map(drop)
    }

    pub fn forget(&mut self, key: &str) -> rusqlite::Result<()> {
        self.db.prepare_cached("DELETE FROM files WHERE key=?")?.execute([key])?;
        self.files.remove(key);
        Ok(())
    }

    /// Forgets the history if this is a different server: comparing versions from two
    /// different databases could be mistaken for deletions. Tells whether it was.
    pub fn use_server(&mut self, id: &str) -> rusqlite::Result<bool> {
        if id == self.server_id {
            return Ok(false);
        }
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM files", [])?;
        tx.execute("INSERT OR REPLACE INTO settings VALUES ('server_id', ?)", [id])?;
        tx.commit()?;
        id.clone_into(&mut self.server_id);
        self.files.clear();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(version: i64) -> Record {
        Record { base: Base { version, hash: "h".into() }, path: "Año/A.txt".into(), size: 3, mtime: 1_700_000_000_123_456_700 }
    }

    #[test]
    fn remembers() {
        let dir = rustbox_testutil::dir();
        let file = dir.join("state.db");
        let mut s = State::open(&file).unwrap();
        assert!(s.use_server("one").unwrap() && !s.use_server("one").unwrap());
        s.set("año/a.txt", record(1)).unwrap();
        s.set("año/a.txt", record(2)).unwrap();
        s.set("b", record(3)).unwrap();
        s.forget("b").unwrap();
        drop(s);

        let mut s = State::open(&file).unwrap();
        assert_eq!(s.files, HashMap::from([("año/a.txt".to_owned(), record(2))]));
        assert!(!s.use_server("one").unwrap());
        assert!(s.use_server("two").unwrap() && s.files.is_empty());
        drop(s);
        assert!(State::open(&file).unwrap().files.is_empty());
    }

    #[test]
    fn only_one_at_a_time() {
        let dir = rustbox_testutil::dir();
        let file = dir.join("state.db");
        let first = State::open(&file).unwrap();
        let Err(e) = State::open(&file) else { panic!("opened twice") };
        assert!(e.chain().any(|c| matches!(c.downcast_ref(), Some(rustbox_lock::Error::Held))), "{e:#}");
        drop(first);
        State::open(&file).unwrap();
    }
}
