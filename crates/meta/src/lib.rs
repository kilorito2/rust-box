//! Keeps the server's metadata in SQLite. Every operation blocks: call it from
//! `spawn_blocking`.

mod devices;
mod files;
mod moment;
mod purge;
#[cfg(test)]
mod tests;

pub use files::Write;
pub use moment::Span;

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Context;
use data_encoding::BASE32_NOPAD;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use rustbox_flush::Wal;
use time::OffsetDateTime;

/// What can go wrong; the HTTP layer tells the variants apart.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotFound,
    #[error("the file changed on the server")]
    VersionConflict,
    #[error("the path clashes with an existing file or folder")]
    PathCollision,
    #[error("the data belongs to a newer version of the program: update it")]
    NewerDatabase,
    /// The invitation doesn't exist, was used or has expired.
    #[error("that code was already used or has expired: create a new one")]
    BadInvite,
    /// The files are encrypted end to end, so names can't be made up here.
    #[error("the folder that contains it was deleted")]
    FolderMissing,
    /// The files are encrypted end to end with another key.
    #[error("these files are encrypted with a key that this device doesn't have")]
    NeedsKey,
    /// A device that doesn't know about end-to-end encryption.
    #[error("these files are encrypted end to end: update Rust Box on this device")]
    Outdated,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<rusqlite::Error> for Error {
    fn from(err: rusqlite::Error) -> Self {
        Self::Other(err.into())
    }
}

/// These take the database from one version to the next. A published one is never
/// edited: a new one is appended.
///
/// `versions` is the full history; `files` points to the current version of each path.
/// `garbage` lists contents that may no longer be used by anyone.
const MIGRATIONS: [&str; 3] = [
    "
CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS versions (
	seq INTEGER PRIMARY KEY AUTOINCREMENT,
	key TEXT NOT NULL, path TEXT NOT NULL,
	size INTEGER NOT NULL, sha256 TEXT NOT NULL,
	version INTEGER NOT NULL, deleted INTEGER NOT NULL,
	client TEXT NOT NULL, modified_at INTEGER NOT NULL,
	UNIQUE (key, version)
);
CREATE TABLE IF NOT EXISTS files (
	key TEXT PRIMARY KEY,
	seq INTEGER NOT NULL UNIQUE REFERENCES versions(seq),
	deleted INTEGER NOT NULL
) WITHOUT ROWID;",
    "
ALTER TABLE versions ADD COLUMN is_dir INTEGER NOT NULL DEFAULT 0;
ALTER TABLE versions ADD COLUMN mtime INTEGER NOT NULL DEFAULT 0;
ALTER TABLE versions ADD COLUMN purged INTEGER NOT NULL DEFAULT 0;
CREATE INDEX versions_sha ON versions(sha256);
CREATE TABLE garbage (sha256 TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE devices (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT NOT NULL, name_key TEXT NOT NULL UNIQUE,
	token_hash BLOB NOT NULL UNIQUE,
	created_at INTEGER NOT NULL, last_seen INTEGER NOT NULL
);
CREATE TABLE invites (secret_hash BLOB PRIMARY KEY, expires_at INTEGER NOT NULL) WITHOUT ROWID;",
    "ALTER TABLE versions ADD COLUMN sealed TEXT NOT NULL DEFAULT '';",
];

/// The file catalog. It can be used from several threads.
pub struct Store {
    /// SQLite has a single writer: with one connection there is no SQLITE_BUSY.
    db: Mutex<Connection>,
    /// What makes the changes survive a power cut: SQLite doesn't wait for the disk, and
    /// that way several changes can wait together.
    log: Wal,
    id: String,
    sealed: bool,
    now: Box<dyn Fn() -> OffsetDateTime + Send + Sync>,
}

impl Store {
    /// Opens or creates the database, and upgrades it if it comes from an older version.
    pub fn open(path: &Path) -> Result<Store> {
        Store::open_as(path, false)
    }

    /// The same, choosing whether the files of a new database are encrypted end to end.
    /// Whoever holds the data then can't read it, not even the names. One that already
    /// exists stays as it was created.
    pub fn open_as(path: &Path, sealed: bool) -> Result<Store> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut db = Connection::open_with_flags(path, flags)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        if sealed {
            in_tx(&mut db, mark_sealed)?;
        }
        while !migrate(&mut db)? {}
        db.execute("INSERT OR IGNORE INTO settings VALUES ('server_id', ?)", [random_text()])?;
        let id = db.query_row("SELECT value FROM settings WHERE name='server_id'", [], |r| r.get(0))?;
        let sealed = db.query_row("SELECT EXISTS (SELECT 1 FROM settings WHERE name='sealed')", [], |r| r.get(0))?;
        let log = Wal::new(path);
        log.wait(log.wrote()).context("write the database")?;
        Ok(Store { db: Mutex::new(db), log, id, sealed, now: Box::new(OffsetDateTime::now_utc) })
    }

    /// Whether the files are encrypted end to end.
    pub fn sealed(&self) -> bool {
        self.sealed
    }

    /// Identifies this database; if it changes, clients discard their history.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// A panic half way through a transaction undoes it, so the connection is still good.
    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Commits what `f` does, or undoes all of it if it fails. When it returns, the change
    /// is safe on the disk, and so is everything `f` saw.
    fn tx<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let (out, commit) = {
            let mut db = self.db();
            let before = db.total_changes();
            let out = in_tx(&mut db, f)?;
            (out, if db.total_changes() == before { self.log.last() } else { self.log.wrote() })
        };
        self.log.wait(commit).context("write the database")?;
        Ok(out)
    }

    /// The current time in Unix milliseconds, which is how times are stored.
    fn now(&self) -> i64 {
        to_ms((self.now)())
    }
}

/// Commits what `f` does, or undoes all of it if it fails.
fn in_tx<T>(db: &mut Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// Before anything else is written: if it were cut after creating the tables, the next time
/// it would pass for an ordinary database.
fn mark_sealed(tx: &Connection) -> Result<()> {
    if !tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master)", [], |r| r.get(0))? {
        tx.execute_batch("CREATE TABLE settings (name TEXT PRIMARY KEY, value TEXT NOT NULL); INSERT INTO settings VALUES ('sealed', '1');")?;
    }
    Ok(())
}

/// Applies one step and tells whether there was none left. The change and the version
/// number are committed together.
fn migrate(db: &mut Connection) -> Result<bool> {
    in_tx(db, |tx| {
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let step = usize::try_from(version).context("invalid database version")?;
        if step > MIGRATIONS.len() {
            return Err(Error::NewerDatabase);
        }
        let Some(sql) = MIGRATIONS.get(step) else { return Ok(true) };
        tx.execute_batch(sql).with_context(|| format!("upgrade the database to version {}", version + 1))?;
        tx.pragma_update(None, "user_version", version + 1)?;
        Ok(false)
    })
}

/// 26 characters nobody can guess.
fn random_text() -> String {
    BASE32_NOPAD.encode(&rand::random::<[u8; 16]>())
}

fn to_ms(t: OffsetDateTime) -> i64 {
    i64::try_from(t.unix_timestamp_nanos().div_euclid(1_000_000)).unwrap_or(i64::MAX)
}

/// A date out of range (only in a damaged database) is no reason to lose the row.
fn from_ms(ms: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

fn to_limit(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}
