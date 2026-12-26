use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use rustbox_api::{Changes, Entry, FileList, History, HistoryRow, Status, key};

use crate::{Error, Result, Store, from_ms, to_limit};

/// A write requested by a device. `base` is the version that device believed to be
/// current (0 = didn't exist).
#[derive(Clone, Debug, Default)]
pub struct Write {
    pub path: String,
    pub base: i64,
    pub is_dir: bool,
    pub sha256: String,
    pub size: i64,
    pub mtime: i64,
    pub client: String,
    /// See [`Entry::sealed`].
    pub sealed: String,
}

/// Limits how many changes are examined, so a huge history doesn't slow down the panel.
const HISTORY_SCAN: i64 = 200_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// A query that reads entries from `versions v`.
fn select(from: &str) -> String {
    format!("SELECT v.path, v.is_dir, v.size, v.sha256, v.version, v.seq, v.deleted, v.client, v.modified_at, v.mtime, v.sealed FROM {from}")
}

fn entry(r: &Row) -> rusqlite::Result<Entry> {
    entry_from(r, 0)
}

/// The same, for an entry that starts at another column.
pub(crate) fn entry_from(r: &Row, at: usize) -> rusqlite::Result<Entry> {
    Ok(Entry {
        path: r.get(at)?,
        is_dir: r.get(at + 1)?,
        size: r.get(at + 2)?,
        sha256: r.get(at + 3)?,
        version: r.get(at + 4)?,
        seq: r.get(at + 5)?,
        deleted: r.get(at + 6)?,
        client: r.get(at + 7)?,
        modified_at: from_ms(r.get(at + 8)?),
        mtime: r.get(at + 9)?,
        sealed: r.get(at + 10)?,
    })
}

fn entries(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<Entry>> {
    Ok(db.prepare_cached(sql)?.query_map(args, entry)?.collect::<rusqlite::Result<_>>()?)
}

/// The current version of a path, which may be a tombstone.
pub(crate) fn current(db: &Connection, key: &str) -> Result<Option<Entry>> {
    Ok(db.prepare_cached(&select("files f JOIN versions v ON v.seq=f.seq WHERE f.key=?"))?.query_row([key], entry).optional()?)
}

/// The folders that contain `p`, from the outside in.
fn ancestors(p: &str) -> impl Iterator<Item = &str> {
    p.match_indices('/').map(|(i, _)| &p[..i])
}

/// What a write would find.
pub(crate) enum Check {
    /// It's already recorded: the retry of an upload whose response was lost.
    Done(Entry),
    /// It can go ahead, over this version (0 = there is none).
    Over(i64),
}

pub(crate) fn check_put(db: &Connection, w: &Write, sealed: bool) -> Result<Check> {
    let key = key(&w.path);
    let cur = current(db, &key)?;
    let version = cur.as_ref().map_or(0, |e| e.version);
    if let Some(e) = cur
        && !e.deleted
        && e.is_dir == w.is_dir
        && e.sha256 == w.sha256
        && e.path == w.path
        // The real name isn't visible: a write on top of this version may be changing it.
        && !(sealed && version == w.base)
    {
        return Ok(Check::Done(e));
    }
    if version != w.base {
        return Err(Error::VersionConflict);
    }
    for a in ancestors(&key) {
        match current(db, a)? {
            Some(e) if !e.deleted && !e.is_dir => return Err(Error::PathCollision),
            Some(e) if !e.deleted => {}
            _ if sealed => return Err(Error::FolderMissing),
            _ => {}
        }
    }
    if !w.is_dir {
        no_children(db, &key)?;
    }
    Ok(Check::Over(version))
}

/// Fails if there is anything live inside `key`.
fn no_children(db: &Connection, key: &str) -> Result<()> {
    // '0' is the character after '/': the range covers everything underneath.
    let sql = "SELECT EXISTS (SELECT 1 FROM files WHERE key > ? AND key < ? AND deleted=0)";
    let any: bool = db.prepare_cached(sql)?.query_row([format!("{key}/"), format!("{key}0")], |r| r.get(0))?;
    if any { Err(Error::PathCollision) } else { Ok(()) }
}

/// Trims a query made with `limit + 1`.
fn trim(mut files: Vec<Entry>, limit: usize) -> FileList {
    let more = files.len() > limit;
    files.truncate(limit);
    FileList { files, more }
}

fn one_more(limit: usize) -> i64 {
    to_limit(limit).saturating_add(1)
}

impl Store {
    /// The current version, which may be a tombstone.
    pub fn get(&self, path: &str) -> Result<Entry> {
        current(&self.db(), &key(path))?.ok_or(Error::NotFound)
    }

    /// A version from the history that still has its content.
    pub fn get_version(&self, path: &str, version: i64) -> Result<Entry> {
        let sql = &select("versions v WHERE v.key=? AND v.version=? AND v.purged=0");
        self.db().prepare_cached(sql)?.query_row(params![key(path), version], entry).optional()?.ok_or(Error::NotFound)
    }

    /// The history of a path, newest first.
    pub fn versions(&self, path: &str, limit: usize) -> Result<Vec<Entry>> {
        let sql = &select("versions v WHERE v.key=? AND v.purged=0 ORDER BY v.version DESC LIMIT ?");
        entries(&self.db(), sql, params![key(path), to_limit(limit)])
    }

    /// Predicts whether `put` would accept the write, to avoid receiving a large file for
    /// nothing. The decision that counts is `put`'s, inside the transaction.
    pub fn check_put(&self, w: &Write) -> Result<()> {
        check_put(&self.db(), w, self.sealed).map(drop)
    }

    /// Records a new version if the current one is still `base`. Repeating the same upload
    /// returns the version already recorded. It creates missing folders, so everything
    /// live has a live folder. With end-to-end encryption it can't: then it fails with
    /// [`Error::FolderMissing`].
    pub fn put(&self, w: &Write) -> Result<Entry> {
        self.tx(|tx| self.put_in(tx, w))
    }

    pub(crate) fn put_in(&self, tx: &Connection, w: &Write) -> Result<Entry> {
        let version = match check_put(tx, w, self.sealed)? {
            Check::Done(e) => return Ok(e),
            Check::Over(version) => version,
        };
        for a in ancestors(&w.path) {
            let dir = current(tx, &key(a))?;
            if dir.as_ref().is_some_and(|d| !d.deleted) {
                continue;
            }
            let base = dir.map_or(0, |d| d.version);
            self.insert(tx, &Write { path: a.to_owned(), base, is_dir: true, client: w.client.clone(), ..Write::default() }, false)?;
        }
        self.insert(tx, &Write { base: version, ..w.clone() }, false)
    }

    /// Leaves a tombstone if the current version is `base`. The content and the history
    /// are kept. Deleting something already deleted does nothing; a folder can only be
    /// deleted when empty.
    pub fn delete(&self, path: &str, base: i64, client: &str) -> Result<Entry> {
        self.delete_sealed(path, base, client, "")
    }

    /// The same, with what the devices will read about the deletion.
    pub fn delete_sealed(&self, path: &str, base: i64, client: &str, sealed: &str) -> Result<Entry> {
        self.tx(|tx| self.bury(tx, path, base, client, sealed))
    }

    pub(crate) fn bury(&self, tx: &Connection, path: &str, base: i64, client: &str, sealed: &str) -> Result<Entry> {
        let e = current(tx, &key(path))?.ok_or(Error::NotFound)?;
        if e.deleted {
            return Ok(e);
        }
        if e.version != base {
            return Err(Error::VersionConflict);
        }
        no_children(tx, &key(path))?;
        let (client, sealed) = (client.to_owned(), sealed.to_owned());
        let w = Write { path: e.path, base, is_dir: e.is_dir, sha256: e.sha256, size: e.size, mtime: e.mtime, client, sealed };
        self.insert(tx, &w, true)
    }

    /// Records the version that follows `w.base` and makes it the current one.
    fn insert(&self, tx: &Connection, w: &Write, deleted: bool) -> Result<Entry> {
        let (now, key, version) = (self.now(), key(&w.path), w.base + 1);
        tx.prepare_cached(
            "INSERT INTO versions (key, path, is_dir, size, sha256, version, deleted, client, modified_at, mtime, sealed)
            VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        )?
        .execute(params![key, w.path, w.is_dir, w.size, w.sha256, version, deleted, w.client, now, w.mtime, w.sealed])?;
        let seq = tx.last_insert_rowid();
        tx.prepare_cached(
            "INSERT INTO files (key, seq, deleted) VALUES (?,?,?)
            ON CONFLICT(key) DO UPDATE SET seq=excluded.seq, deleted=excluded.deleted",
        )?
        .execute(params![key, seq, deleted])?;
        Ok(Entry {
            path: w.path.clone(),
            is_dir: w.is_dir,
            size: w.size,
            sha256: w.sha256.clone(),
            version,
            seq,
            deleted,
            client: w.client.clone(),
            modified_at: from_ms(now),
            mtime: w.mtime,
            sealed: w.sealed.clone(),
        })
    }

    /// What is directly inside a folder ("" = root), folders first.
    pub fn children(&self, folder: &str, limit: usize) -> Result<FileList> {
        let (from, to, skip) = if folder.is_empty() {
            (String::new(), "\u{10FFFF}".to_owned(), 0)
        } else {
            let k = key(folder);
            (format!("{k}/"), format!("{k}0"), to_limit(k.chars().count()) + 1)
        };
        let sql = &select(
            "files f JOIN versions v ON v.seq=f.seq
            WHERE f.deleted=0 AND f.key > ? AND f.key < ? AND instr(substr(f.key, ?), '/')=0
            ORDER BY v.is_dir DESC, f.key LIMIT ?",
        );
        Ok(trim(entries(&self.db(), sql, params![from, to, skip + 1, one_more(limit)])?, limit))
    }

    /// Live files and folders whose path contains `text`.
    pub fn search(&self, text: &str, limit: usize) -> Result<FileList> {
        let sql = &select(
            "files f JOIN versions v ON v.seq=f.seq
            WHERE f.deleted=0 AND instr(f.key, ?) > 0 ORDER BY f.key LIMIT ?",
        );
        Ok(trim(entries(&self.db(), sql, params![key(text), one_more(limit)])?, limit))
    }

    /// Deleted files that can be recovered. It leaves out moved ones: their content is
    /// still live at another path.
    pub fn trash(&self, limit: usize) -> Result<FileList> {
        let sql = &select(
            "files f JOIN versions v ON v.seq=f.seq
            WHERE f.deleted=1 AND v.purged=0 AND v.is_dir=0
            AND NOT EXISTS (SELECT 1 FROM versions o JOIN files g ON g.seq=o.seq WHERE o.sha256=v.sha256 AND o.deleted=0)
            ORDER BY f.seq DESC LIMIT ?",
        );
        Ok(trim(entries(&self.db(), sql, [one_more(limit)])?, limit))
    }

    /// The current state of the paths that changed after `since`.
    pub fn changes(&self, since: i64, limit: usize) -> Result<Changes> {
        let db = self.db();
        // The maximum first: if something comes in between, latest_seq falls short, not long.
        let latest: i64 = db.query_row("SELECT COALESCE(MAX(seq), 0) FROM versions", [], |r| r.get(0))?;
        let sql = &select(
            "files f JOIN versions v ON v.seq=f.seq
            WHERE f.seq > ? ORDER BY f.seq LIMIT ?",
        );
        let page = trim(entries(&db, sql, [since, one_more(limit)])?, limit);
        let latest_seq = page.files.last().map_or(latest, |e| latest.max(e.seq));
        // A device that learned of a change wouldn't notice if a power cut undid it and
        // another one took its number.
        let commit = self.log.last();
        drop(db);
        self.log.wait(commit).context("write the database")?;
        Ok(Changes { server_id: self.id.clone(), latest_seq, changes: page.files, has_more: page.more })
    }

    /// The totals and the recent activity; `devices` is left empty.
    pub fn summary(&self, limit: usize) -> Result<Status> {
        let db = self.db();
        let sql = "SELECT COUNT(*), COALESCE(SUM(v.size), 0) FROM files f JOIN versions v ON v.seq=f.seq
            WHERE f.deleted=0 AND v.is_dir=0";
        let (file_count, total_bytes) = db.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let activity = entries(&db, &select("versions v WHERE v.is_dir=0 ORDER BY v.seq DESC LIMIT ?"), [to_limit(limit)])?;
        Ok(Status { file_count, total_bytes, devices: Vec::new(), activity })
    }

    /// Changes per day and device since day `from`. `offset` (seconds) shifts the days
    /// to the asker's local time.
    pub fn history(&self, from: i64, offset: i64) -> Result<History> {
        let shift = offset.saturating_mul(1000);
        let since = from.saturating_mul(DAY_MS).saturating_sub(shift);
        let db = self.db();
        let mut query = db.prepare_cached(
            "SELECT (modified_at + ?) / ? AS day, client, SUM(deleted=0), SUM(deleted<>0) FROM versions
            WHERE seq > (SELECT COALESCE(MAX(seq), 0) FROM versions) - ? AND modified_at >= ? AND is_dir=0
            GROUP BY day, client ORDER BY day, client",
        )?;
        let rows = query.query_map([shift, DAY_MS, HISTORY_SCAN, since], |r| {
            Ok(HistoryRow { day: r.get(0)?, client: r.get(1)?, changed: r.get(2)?, deleted: r.get(3)? })
        })?;
        Ok(History { rows: rows.collect::<rusqlite::Result<_>>()? })
    }
}
