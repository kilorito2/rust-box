use rusqlite::ToSql;
use rustbox_api::key;
use time::OffsetDateTime;

use crate::{Result, Store, to_limit, to_ms};

impl Store {
    /// Forgets replaced versions and deletions older than `cutoff`. Live files are never
    /// touched, and tombstones remain (without content) for the devices that haven't found
    /// out yet. Contents that may no longer be used by anyone are listed in `garbage`;
    /// returns how many there are.
    pub fn purge_older(&self, cutoff: OffsetDateTime) -> Result<i64> {
        self.purge(
            "seq NOT IN (SELECT seq FROM files)
            AND (SELECT modified_at FROM versions n WHERE n.key=versions.key AND n.version>versions.version ORDER BY n.version LIMIT 1) < ?",
            "deleted=1 AND purged=0 AND modified_at < ? AND seq IN (SELECT seq FROM files)",
            &to_ms(cutoff),
        )
    }

    /// Permanently removes one deleted file, or all of them if `path` is "".
    pub fn empty_trash(&self, path: &str) -> Result<i64> {
        if path.is_empty() {
            return self.purge(
                "seq NOT IN (SELECT seq FROM files) AND ?=0 AND key IN (SELECT key FROM files WHERE deleted=1)",
                "deleted=1 AND purged=0 AND ?=0 AND seq IN (SELECT seq FROM files)",
                &0,
            );
        }
        self.purge(
            "seq NOT IN (SELECT seq FROM files) AND key=(SELECT key FROM files WHERE key=? AND deleted=1)",
            "purged=0 AND seq=(SELECT seq FROM files WHERE key=? AND deleted=1)",
            &key(path),
        )
    }

    /// Deletes the rows matching `old` and empties the tombstones matching `tomb`. Both
    /// conditions take a single parameter.
    fn purge(&self, old: &str, tomb: &str, arg: &dyn ToSql) -> Result<i64> {
        self.tx(|tx| {
            for sql in [
                format!("INSERT OR IGNORE INTO garbage SELECT sha256 FROM versions WHERE sha256<>'' AND {old}"),
                format!("INSERT OR IGNORE INTO garbage SELECT sha256 FROM versions WHERE sha256<>'' AND {tomb}"),
                // Tombstones first: `old` needs to see the following rows intact.
                format!("UPDATE versions SET purged=1 WHERE {tomb}"),
                format!("DELETE FROM versions WHERE {old}"),
            ] {
                tx.execute(&sql, [arg])?;
            }
            Ok(tx.query_row("SELECT COUNT(*) FROM garbage", [], |r| r.get(0))?)
        })
    }

    /// Contents that are candidates for removal, following `after`.
    pub fn garbage(&self, after: &str, limit: usize) -> Result<Vec<String>> {
        let db = self.db();
        let mut query = db.prepare_cached("SELECT sha256 FROM garbage WHERE sha256 > ? ORDER BY sha256 LIMIT ?")?;
        Ok(query.query_map((after, to_limit(limit)), |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Lists a content that was stored but may not have been recorded, so the cleanup
    /// looks at it. Listing one that is in use does no harm.
    pub fn discard(&self, sha: &str) -> Result<()> {
        self.tx(|tx| Ok(tx.execute("INSERT OR IGNORE INTO garbage VALUES (?)", [sha]).map(drop)?))
    }

    /// Tells whether any recoverable version uses that content.
    pub fn in_use(&self, sha: &str) -> Result<bool> {
        Ok(self.db().query_row("SELECT EXISTS (SELECT 1 FROM versions WHERE sha256=? AND purged=0)", [sha], |r| r.get(0))?)
    }

    /// Takes a content out of `garbage`, because it was removed or is in use.
    pub fn collected(&self, sha: &str) -> Result<()> {
        self.tx(|tx| Ok(tx.execute("DELETE FROM garbage WHERE sha256=?", [sha]).map(drop)?))
    }
}
