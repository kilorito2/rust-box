use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rustbox_vault::Name;

use crate::{Error, Result};

const SCHEMA: &str = "
CREATE TABLE settings (name TEXT PRIMARY KEY, value BLOB NOT NULL) WITHOUT ROWID;
-- A file with many sealed chunks, one after the other. Once `doomed`, only its removal is left.
CREATE TABLE packs (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT NOT NULL UNIQUE, size INTEGER NOT NULL,
	doomed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE chunks (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name BLOB NOT NULL UNIQUE,
	pack INTEGER NOT NULL REFERENCES packs(id),
	start INTEGER NOT NULL, stored INTEGER NOT NULL, size INTEGER NOT NULL,
	damaged INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX chunks_pack ON chunks(pack);
CREATE TABLE contents (id INTEGER PRIMARY KEY AUTOINCREMENT, sha256 TEXT NOT NULL UNIQUE, size INTEGER NOT NULL);
CREATE TABLE parts (
	content INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
	n INTEGER NOT NULL,
	chunk INTEGER NOT NULL REFERENCES chunks(id),
	PRIMARY KEY (content, n)
) WITHOUT ROWID;
CREATE INDEX parts_chunk ON parts(chunk);
PRAGMA user_version = 1;";

/// Where a sealed chunk is.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    pub name: Name,
    pub pack: String,
    pub start: u64,
    pub stored: usize,
    pub size: usize,
}

/// One of the pieces of a content being stored, in order.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Part {
    /// It was already stored. It's pinned.
    Stored(i64),
    /// It's in the new pack, at that position of the list.
    New(usize),
}

/// What is stored and where. What isn't committed here doesn't exist. Commits don't wait for
/// the disk: whoever makes one that matters has to.
pub(crate) struct Index {
    db: Connection,
    /// Chunks somebody is counting on, although no content may use them yet, or anymore.
    pins: HashMap<i64, usize>,
    /// Packs that somebody is still adding to. The cleanup leaves them alone.
    shelves: HashSet<String>,
}

impl Index {
    pub fn open(path: &Path, check: &Name) -> Result<Index> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match tx.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? {
            0 => {
                tx.execute_batch(SCHEMA)?;
                tx.execute("INSERT INTO settings VALUES ('key_check', ?)", [&check[..]])?;
            }
            1 => {}
            _ => return Err(anyhow::anyhow!("the store was created by a newer version").into()),
        }
        let known: Vec<u8> = tx.query_row("SELECT value FROM settings WHERE name='key_check'", [], |r| r.get(0))?;
        if known != check {
            return Err(Error::WrongKey);
        }
        tx.commit()?;
        Ok(Index { db, pins: HashMap::new(), shelves: HashSet::new() })
    }

    /// The size of a content, if all of it is stored and undamaged.
    pub fn size(&self, sha: &str) -> Result<Option<u64>> {
        let sql = "SELECT size FROM contents WHERE sha256=? AND NOT EXISTS
            (SELECT 1 FROM parts JOIN chunks ON chunks.id=parts.chunk WHERE content=contents.id AND damaged)";
        Ok(self.db.prepare_cached(sql)?.query_row([sha], |r| r.get(0)).optional()?)
    }

    /// The size and the chunks of a content, which are left pinned. If it's known to be
    /// damaged, it fails right away instead of half way.
    pub fn read(&mut self, sha: &str) -> Result<Option<(u64, Vec<i64>)>> {
        let found = self.db.query_row("SELECT id, size FROM contents WHERE sha256=?", [sha], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?))).optional()?;
        let Some((id, size)) = found else { return Ok(None) };
        if self.size(sha)?.is_none() {
            return Err(anyhow::anyhow!("the stored content is damaged").into());
        }
        let chunks = {
            let mut query = self.db.prepare_cached("SELECT chunk FROM parts WHERE content=? ORDER BY n")?;
            query.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?
        };
        for chunk in &chunks {
            self.pin(*chunk);
        }
        Ok(Some((size, chunks)))
    }

    /// Whether there is a chunk that can be used again.
    pub fn holds(&self, name: &Name) -> Result<bool> {
        Ok(self.db.prepare_cached("SELECT EXISTS (SELECT 1 FROM chunks WHERE name=? AND NOT damaged)")?.query_row([&name[..]], |r| r.get(0))?)
    }

    pub fn name(&self, chunk: i64) -> Result<Name> {
        Ok(self.db.prepare_cached("SELECT name FROM chunks WHERE id=?")?.query_row([chunk], |r| r.get(0))?)
    }

    /// Finds a chunk that can be used again, and pins it. Also returns its size.
    pub fn reuse(&mut self, name: &Name) -> Result<Option<(i64, u64)>> {
        let sql = "SELECT id, size FROM chunks WHERE name=? AND NOT damaged";
        let found = self.db.prepare_cached(sql)?.query_row([&name[..]], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((id, _)) = found {
            self.pin(id);
        }
        Ok(found)
    }

    fn pin(&mut self, chunk: i64) {
        *self.pins.entry(chunk).or_default() += 1;
    }

    pub fn unpin(&mut self, chunk: i64) {
        if let Some(n) = self.pins.get_mut(&chunk) {
            *n -= 1;
            if *n == 0 {
                self.pins.remove(&chunk);
            }
        }
    }

    pub fn place(&self, chunk: i64) -> Result<Place> {
        let sql = "SELECT chunks.name, packs.name, start, stored, chunks.size FROM chunks JOIN packs ON packs.id=pack WHERE chunks.id=?";
        Ok(self
            .db
            .prepare_cached(sql)?
            .query_row([chunk], |r| Ok(Place { name: r.get(0)?, pack: r.get(1)?, start: r.get(2)?, stored: r.get(3)?, size: r.get(4)? }))?)
    }

    /// From now on it isn't used for new contents, and whoever has it can send it again.
    pub fn damaged(&self, chunk: i64) -> Result<()> {
        self.db.execute("UPDATE chunks SET damaged=1 WHERE id=?", [chunk])?;
        Ok(())
    }

    /// Records new chunks and the content they are for, if there is one: all or nothing.
    /// The pack has to be safe on the disk already. Tells whether the pack is needed; a
    /// shelf stays anyway.
    pub fn commit(&mut self, new: &[Place], content: Option<(&str, u64, &[Part])>) -> Result<bool> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = Vec::with_capacity(new.len());
        let mut used = false;
        if let (Some(first), Some(last)) = (new.first(), new.last()) {
            // In a shelf, another content may have been recorded first even if it comes after.
            let sql = "INSERT INTO packs (name, size) VALUES (?, ?) ON CONFLICT (name) DO UPDATE SET size=MAX(size, excluded.size) RETURNING id";
            let pack: i64 = tx.prepare_cached(sql)?.query_row(params![first.pack, last.start + last.stored as u64], |r| r.get(0))?;
            // If another upload stored the same chunk in the meantime, that one stays,
            // unless it's damaged.
            let mut insert = tx.prepare_cached(
                "INSERT INTO chunks (name, pack, start, stored, size) VALUES (?, ?, ?, ?, ?)
                ON CONFLICT (name) DO UPDATE SET pack=excluded.pack, start=excluded.start, stored=excluded.stored, damaged=0 WHERE damaged",
            )?;
            let mut find = tx.prepare_cached("SELECT id FROM chunks WHERE name=?")?;
            for p in new {
                used |= insert.execute(params![&p.name[..], pack, p.start, p.stored, p.size])? > 0;
                ids.push(find.query_row([&p.name[..]], |r| r.get::<_, i64>(0))?);
            }
            if !used && !self.shelves.contains(&first.pack) {
                tx.execute("DELETE FROM packs WHERE id=?", [pack])?;
            }
        }
        // It may be there already: another upload got there first, or it was damaged.
        if let Some((sha, size, parts)) = content
            && tx.execute("INSERT OR IGNORE INTO contents (sha256, size) VALUES (?, ?)", params![sha, size])? > 0
        {
            let content = tx.last_insert_rowid();
            let mut insert = tx.prepare_cached("INSERT INTO parts VALUES (?, ?, ?)")?;
            for (n, part) in parts.iter().enumerate() {
                let chunk = match part {
                    Part::Stored(id) => *id,
                    Part::New(i) => ids[*i],
                };
                insert.execute(params![content, n, chunk])?;
            }
        }
        tx.commit()?;
        Ok(used)
    }

    /// Puts on record a pack that contents will share.
    pub fn start_shelf(&mut self, name: &str) -> Result<()> {
        self.db.execute("INSERT INTO packs (name, size) VALUES (?, 0)", [name])?;
        self.shelves.insert(name.to_owned());
        Ok(())
    }

    /// Nobody is going to add to it anymore.
    pub fn end_shelf(&mut self, name: &str) {
        self.shelves.remove(name);
    }

    pub fn delete(&mut self, sha: &str) -> Result<()> {
        self.db.execute("DELETE FROM contents WHERE sha256=?", [sha])?;
        Ok(())
    }

    /// Forgets the chunks nobody uses, and dooms the packs left empty.
    pub fn sweep(&mut self) -> Result<()> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let unused: Vec<i64> = {
            let mut query = tx.prepare("SELECT id FROM chunks WHERE NOT EXISTS (SELECT 1 FROM parts WHERE chunk=chunks.id)")?;
            query.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for id in unused.iter().filter(|id| !self.pins.contains_key(id)) {
            tx.prepare_cached("DELETE FROM chunks WHERE id=?")?.execute([id])?;
        }
        doom_empty(&tx, &self.shelves)?;
        tx.commit()?;
        Ok(())
    }

    /// Packs whose removal is pending: id, name and size.
    pub fn doomed(&self) -> Result<Vec<(i64, String, u64)>> {
        let mut query = self.db.prepare_cached("SELECT id, name, size FROM packs WHERE doomed")?;
        Ok(query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn removed(&self, pack: i64) -> Result<()> {
        self.db.execute("DELETE FROM packs WHERE id=? AND doomed", [pack])?;
        Ok(())
    }

    /// Packs in which more than half is waste.
    pub fn wasteful(&self) -> Result<Vec<i64>> {
        self.packs("size > 2 * (SELECT TOTAL(stored) FROM chunks WHERE pack=packs.id)", 0)
    }

    /// Packs that take less than that, without the wasteful ones.
    pub fn small(&self, size: u64) -> Result<Vec<i64>> {
        self.packs("size < ? AND size <= 2 * (SELECT TOTAL(stored) FROM chunks WHERE pack=packs.id)", size)
    }

    /// Those that meet a condition, which may take one number, and nobody is adding to.
    fn packs(&self, condition: &str, number: u64) -> Result<Vec<i64>> {
        let mut query = self.db.prepare(&format!("SELECT id, name FROM packs WHERE NOT doomed AND {condition}"))?;
        let numbers = &[number][..query.parameter_count()];
        let found = query.query_map(rusqlite::params_from_iter(numbers), |r| Ok((r.get(0)?, r.get(1)?)))?;
        let found = found.collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
        Ok(found.into_iter().filter(|(_, name)| !self.shelves.contains(name)).map(|(id, _)| id).collect())
    }

    pub fn in_pack(&self, pack: i64) -> Result<Vec<i64>> {
        Ok(self.db.prepare_cached("SELECT id FROM chunks WHERE pack=? ORDER BY start")?.query_map([pack], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Points the chunks that were copied to their new place; each one comes with the pack it
    /// was in. Those that changed place or were forgotten in the meantime stay as they are.
    pub fn moved(&mut self, new: &[(i64, i64, Place)]) -> Result<()> {
        let Some((_, _, first)) = new.first() else { return Ok(()) };
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let total = new.iter().map(|(_, _, p)| p.stored as u64).sum::<u64>();
        tx.execute("INSERT INTO packs (name, size) VALUES (?, ?)", params![first.pack, total])?;
        let pack = tx.last_insert_rowid();
        for (old, id, p) in new {
            tx.prepare_cached("UPDATE chunks SET pack=?, start=? WHERE id=? AND pack=?")?.execute(params![pack, p.start, id, old])?;
        }
        doom_empty(&tx, &self.shelves)?;
        tx.commit()?;
        Ok(())
    }

    /// What the packs take up on the disk.
    pub fn stored(&self) -> Result<u64> {
        Ok(self.db.prepare_cached("SELECT COALESCE(SUM(size), 0) FROM packs")?.query_row([], |r| r.get(0))?)
    }

    pub fn has_pack(&self, name: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS (SELECT 1 FROM packs WHERE name=?)", [name], |r| r.get(0))?)
    }
}

/// Marks for removal the packs without chunks, except those somebody is adding to.
fn doom_empty(tx: &Connection, shelves: &HashSet<String>) -> Result<()> {
    let empty: Vec<(i64, String)> = {
        let mut query = tx.prepare_cached("SELECT id, name FROM packs WHERE NOT doomed AND NOT EXISTS (SELECT 1 FROM chunks WHERE pack=packs.id)")?;
        query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    };
    for (id, _) in empty.iter().filter(|(_, name)| !shelves.contains(name)) {
        tx.prepare_cached("UPDATE packs SET doomed=1 WHERE id=?")?.execute([id])?;
    }
    Ok(())
}
