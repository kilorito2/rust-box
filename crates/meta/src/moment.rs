//! Going back to how everything was at an earlier moment.

use rusqlite::{Connection, Row, named_params};
use rustbox_api::{Difference, Entry, Moment, Rewound, Totals, key};
use time::OffsetDateTime;

use crate::files::{Check, check_put, current, entry_from};
use crate::{Error, Result, Store, Write, to_limit, to_ms};

/// The paths that changed between two points of the history, as they were at the first
/// and as they are now. `known` is false when what there was can't be told anymore: the
/// version that followed it was removed with the old ones, so it may have existed or not.
const DIFFERENCES: &str = "
    SELECT v.path, v.is_dir, v.size, v.sha256, v.version, v.seq, v.deleted, v.client, v.modified_at, v.mtime, v.sealed,
        w.path, w.is_dir, w.size, w.sha256, w.version, w.seq, w.deleted, w.client, w.modified_at, w.mtime, w.sealed,
        w.purged, EXISTS (SELECT 1 FROM versions n WHERE n.key=f.key AND n.version=COALESCE(w.version, 0)+1 AND n.seq > :to) AS known
    FROM files f JOIN versions v ON v.seq=f.seq
    LEFT JOIN versions w ON w.key=f.key AND w.version=(SELECT MAX(o.version) FROM versions o WHERE o.key=f.key AND o.seq <= :to)
    WHERE f.seq > MAX(:to, :after) AND f.seq <= :upto AND (:key='' OR f.key=:key OR (f.key > :key||'/' AND f.key < :key||'0'))
        AND NOT (f.deleted AND COALESCE(w.deleted, 1) AND known)
        AND NOT (NOT f.deleted AND COALESCE(w.deleted, 1)=0 AND w.is_dir=v.is_dir AND w.sha256=v.sha256 AND w.path=v.path)
    ORDER BY f.seq LIMIT :limit";

fn difference(r: &Row) -> rusqlite::Result<Difference> {
    let was = if r.get::<_, Option<i64>>(15)?.is_some() { Some(entry_from(r, 11)?) } else { None };
    let (purged, known) = (r.get::<_, Option<bool>>(22)?.unwrap_or(false), r.get::<_, bool>(23)?);
    let was = was.filter(|w| !w.deleted);
    Ok(Difference { now: entry_from(r, 0)?, lost: !known || (purged && was.is_some()), was })
}

/// How far to go back: to `to`, leaving alone what changed after `upto`, and only inside
/// `folder` ("" = everything). They are positions in the history, like [`Entry::seq`].
#[derive(Clone, Debug, Default)]
pub struct Span {
    pub to: i64,
    pub upto: i64,
    pub folder: String,
}

fn differences(db: &Connection, span: &Span, after: i64, limit: i64) -> Result<Vec<Difference>> {
    let params = named_params! { ":to": span.to, ":after": after, ":upto": span.upto, ":key": key(&span.folder), ":limit": limit };
    Ok(db.prepare_cached(DIFFERENCES)?.query_map(params, difference)?.collect::<rusqlite::Result<_>>()?)
}

fn latest(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT COALESCE(MAX(seq), 0) FROM versions", [], |r| r.get(0))?)
}

impl Store {
    /// The last change that had already happened at some moment.
    pub fn point(&self, at: OffsetDateTime) -> Result<i64> {
        Ok(self.db().query_row("SELECT COALESCE(MAX(seq), 0) FROM versions WHERE modified_at <= ?", [to_ms(at)], |r| r.get(0))?)
    }

    /// What going back would do, page by page. The totals only come with the first one.
    /// With `span.upto` at 0, up to the latest change.
    pub fn moment(&self, span: &Span, after: i64, limit: usize) -> Result<Moment> {
        let db = self.db();
        let upto = if span.upto > 0 { span.upto } else { latest(&db)? };
        let span = Span { upto, ..span.clone() };
        let mut totals = Totals::default();
        if after == 0 {
            // The whole list isn't kept: with a long history it could be large.
            let params = named_params! { ":to": span.to, ":after": 0, ":upto": upto, ":key": key(&span.folder), ":limit": i64::MAX };
            let mut query = db.prepare_cached(DIFFERENCES)?;
            for d in query.query_map(params, difference)? {
                totals.count(&d?);
            }
        }
        let mut differences = differences(&db, &span, after, to_limit(limit).saturating_add(1))?;
        let has_more = differences.len() > limit;
        differences.truncate(limit);
        Ok(Moment { to: span.to, upto, totals, differences, has_more })
    }

    /// Goes back, all at once or not at all. It only adds versions, so the way back is the
    /// same: going to `Rewound::before`. `has` tells whether a content is stored.
    pub fn go_back(&self, span: &Span, client: &str, has: impl Fn(&str) -> bool) -> Result<Rewound> {
        if self.sealed() {
            return Err(Error::Outdated); // only the devices can write there
        }
        self.tx(|tx| {
            let before = latest(tx)?;
            let mut all = differences(tx, span, 0, i64::MAX)?;
            for d in &mut all {
                d.lost |= d.was.as_ref().is_some_and(|w| !w.is_dir && !has(&w.sha256));
            }
            let mut totals = Totals::default();
            all.retain(|d| {
                if d.lost {
                    totals.count(d);
                }
                !d.lost
            });
            // First goes what makes room, from the inside out.
            all.sort_by_cached_key(|d| (d.now.is_dir, std::cmp::Reverse(key(&d.now.path))));
            for d in all.iter().filter(|d| !d.now.deleted && d.was.as_ref().is_none_or(|w| w.is_dir != d.now.is_dir)) {
                match self.bury(tx, &d.now.path, d.now.version, client, "") {
                    // Something newer is inside, and it stays.
                    Err(Error::PathCollision) => totals.kept += 1,
                    done => {
                        done?;
                        if d.was.is_none() {
                            totals.count(d);
                        }
                    }
                }
            }
            all.sort_by_cached_key(|d| (!d.was.as_ref().is_some_and(|w| w.is_dir), key(&d.now.path)));
            for d in &all {
                let Some(was) = &d.was else { continue };
                let base = current(tx, &key(&was.path))?.map_or(0, |e| e.version);
                let Entry { path, is_dir, sha256, size, mtime, .. } = was.clone();
                let write = Write { path, base, is_dir, sha256, size, mtime, client: client.to_owned(), sealed: String::new() };
                match check_put(tx, &write, false) {
                    Err(Error::PathCollision) => totals.kept += 1,
                    Ok(Check::Done(_)) => {}
                    Ok(Check::Over(_)) => {
                        self.put_in(tx, &write)?;
                        totals.count(d);
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(Rewound { before, after: latest(tx)?, totals })
        })
    }
}
