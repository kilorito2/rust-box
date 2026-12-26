use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::{panic, thread};

use rusqlite::types::Type;
use rustbox_api::{Entry, Totals};
use rustbox_testutil::dir;

use super::*;

const HOUR: Duration = Duration::from_secs(60 * 60);

fn sha(c: &str) -> String {
    c.repeat(64)
}

fn w(path: &str, base: i64, c: &str, client: &str) -> Write {
    Write { path: path.into(), base, sha256: sha(c), size: 1, client: client.into(), ..Write::default() }
}

fn folder(path: &str, base: i64) -> Write {
    Write { path: path.into(), base, is_dir: true, client: "pc".into(), ..Write::default() }
}

fn paths(l: &[Entry]) -> String {
    l.iter().map(|e| e.path.as_str()).collect::<Vec<_>>().join(" ")
}

fn file(dir: &Path) -> PathBuf {
    dir.join("with spaces and %20#.db")
}

fn open(dir: &Path) -> Store {
    Store::open(&file(dir)).unwrap()
}

/// Replaces the clock with one that the test moves.
fn stop_clock(s: &mut Store, at: OffsetDateTime) -> Arc<AtomicI64> {
    let clock = Arc::new(AtomicI64::new(to_ms(at)));
    let now = clock.clone();
    s.now = Box::new(move || from_ms(now.load(Ordering::Relaxed)));
    clock
}

fn advance(clock: &AtomicI64, by: Duration) {
    clock.fetch_add(by.as_millis() as i64, Ordering::Relaxed);
}

#[test]
fn versions_and_history() {
    let dir = dir();
    let s = open(&dir);
    let e = s.put(&w("Docs/A.txt", 0, "a", "pc1")).unwrap();
    assert_eq!(e.version, 1);
    assert_eq!(s.get("docs/a.txt").unwrap(), e, "what put returns is what is stored");
    let again = s.put(&w("Docs/A.txt", 0, "a", "pc1")).unwrap(); // retry
    assert_eq!(again.seq, e.seq, "the retry created another version");
    let other = w("docs/a.TXT", 0, "b", "pc2"); // same path on Windows
    assert!(matches!(s.put(&other), Err(Error::VersionConflict)));
    assert!(matches!(s.check_put(&other), Err(Error::VersionConflict)));
    s.put(&w("Docs/A.txt", 1, "b", "pc2")).unwrap();
    assert!(matches!(s.delete("Docs/A.txt", 1, "pc1"), Err(Error::VersionConflict)));
    let d = s.delete("Docs/A.txt", 2, "pc1").unwrap();
    let d2 = s.delete("Docs/A.txt", 2, "pc1").unwrap();
    assert!(d.deleted && d2.seq == d.seq, "deleting twice wasn't idempotent");
    assert!(matches!(s.delete("nothing", 0, "pc1"), Err(Error::NotFound)));
    let id = s.id().to_owned();
    drop(s);

    let s = open(&dir); // restart
    assert_eq!(s.id(), id, "the identity changed");
    assert_eq!(s.get_version("Docs/A.txt", 1).unwrap().sha256, sha("a"), "version 1 was lost");
    let e = s.put(&w("Docs/A.txt", 3, "c", "pc1")).unwrap(); // recreate over the tombstone
    assert_eq!(e.version, 4);
}

#[test]
fn path_collision() {
    let dir = dir();
    let s = open(&dir);
    s.put(&w("x", 0, "a", "a")).unwrap();
    assert!(matches!(s.put(&w("X/y/z", 0, "b", "a")), Err(Error::PathCollision)));
    s.put(&w("xx/z", 0, "b", "a")).unwrap();
    assert!(matches!(s.put(&w("XX", 1, "b", "a")), Err(Error::PathCollision)));
    s.delete("x", 1, "a").unwrap();
    s.put(&w("x/y", 0, "b", "a")).unwrap();
}

#[test]
fn changes_paging() {
    let dir = dir();
    let s = open(&dir);
    for p in ["a", "b", "c"] {
        s.put(&w(p, 0, "a", "pc")).unwrap();
    }
    s.delete("a", 1, "pc").unwrap();
    let (mut got, mut since) = (String::new(), 0);
    loop {
        let c = s.changes(since, 2).unwrap();
        assert_eq!((c.server_id.as_str(), c.latest_seq), (s.id(), 4));
        for e in &c.changes {
            got += &e.path;
            since = e.seq;
        }
        if !c.has_more {
            break;
        }
    }
    assert_eq!(got, "bca");
}

#[test]
fn folders() {
    let dir = dir();
    let s = open(&dir);
    s.put(&folder("Émpty", 0)).unwrap();
    s.put(&w("Año/photos/1.jpg", 0, "a", "pc")).unwrap();
    s.put(&w("Año/readme.txt", 0, "b", "pc")).unwrap();
    s.put(&w("róot.txt", 0, "c", "pc")).unwrap();
    let lists = [("", "Año Émpty róot.txt"), ("año", "Año/photos Año/readme.txt"), ("Año/photos", "Año/photos/1.jpg"), ("Émpty", ""), ("nothing", "")];
    for (folder, want) in lists {
        assert_eq!(paths(&s.children(folder, 10).unwrap().files), want, "{folder:?}");
    }
    let l = s.search("PHOTOS", 1).unwrap();
    assert!(paths(&l.files) == "Año/photos" && l.more, "search: {l:?}");
    assert!(matches!(s.delete("Año", 1, "pc"), Err(Error::PathCollision)), "it has things inside");
    s.delete("Émpty", 1, "pc").unwrap();
    s.put(&w("Émpty/x", 0, "a", "pc")).unwrap(); // the folder exists again
    let d = s.get("Émpty").unwrap();
    assert!(!d.deleted && d.version == 3, "folder: {d:?}");
    let e = s.put(&w("RÓOT.txt", 1, "c", "pc")).unwrap(); // same content, different name
    assert!(e.version == 2 && e.path == "RÓOT.txt", "case change: {e:?}");
}

#[test]
fn retention() {
    let dir = dir();
    let mut s = open(&dir);
    let clock = stop_clock(&mut s, from_ms(1_767_225_600_000));
    let garbage = |s: &Store| {
        let all = s.garbage("", 10).unwrap();
        all.into_iter().filter(|sha| !s.in_use(sha).unwrap()).collect::<Vec<_>>()
    };
    s.put(&w("a", 0, "a", "pc")).unwrap();
    s.put(&w("b", 0, "b", "pc")).unwrap();
    advance(&clock, 10 * 24 * HOUR);
    s.put(&w("a", 1, "c", "pc")).unwrap(); // replaces "a" on day 10
    s.delete("b", 1, "pc").unwrap();

    let now = (s.now)();
    s.purge_older(now).unwrap(); // day 10 hasn't expired yet
    assert!(garbage(&s).is_empty());
    assert_eq!(paths(&s.trash(10).unwrap().files), "b");
    s.purge_older(now + HOUR).unwrap();
    assert_eq!(garbage(&s), [sha("a"), sha("b")]);
    assert_eq!(s.garbage(&sha("a"), 10).unwrap(), [sha("b")]);
    assert_eq!(paths(&s.trash(10).unwrap().files), "");
    assert_eq!(s.get("a").unwrap().sha256, sha("c"), "a live file was touched");
    assert_eq!(paths(&s.changes(0, 10).unwrap().changes), "a b", "the tombstone was lost");
    assert!(matches!(s.get_version("b", 2), Err(Error::NotFound)));
    s.put(&w("b", 2, "b", "pc")).unwrap(); // the content is used again before the cleanup
    assert_eq!(garbage(&s), [sha("a")]);
    s.collected(&sha("a")).unwrap();
    assert!(garbage(&s).is_empty());
}

#[test]
fn empty_trash() {
    let dir = dir();
    let s = open(&dir);
    for x in [w("a", 0, "a", "pc"), w("b", 0, "b", "pc"), w("alive", 0, "c", "pc"), w("alive", 1, "a", "pc")] {
        s.put(&x).unwrap();
    }
    for p in ["a", "b"] {
        s.delete(p, 1, "pc").unwrap();
    }
    assert_eq!(paths(&s.trash(10).unwrap().files), "b"); // the content of "a" is still in "alive"
    s.empty_trash("alive").unwrap();
    assert_eq!(s.versions("alive", 10).unwrap().len(), 2, "the history of a live file was deleted");
    s.empty_trash("b").unwrap();
    assert!(!s.in_use(&sha("b")).unwrap(), "b still takes up space");
    s.empty_trash("").unwrap();
    assert!(s.in_use(&sha("a")).unwrap(), "content used by another file was marked");
}

#[test]
fn devices() {
    let dir = dir();
    let mut s = open(&dir);
    let clock = stop_clock(&mut s, OffsetDateTime::now_utc());
    s.add_invite("secret", HOUR).unwrap();
    assert!(matches!(s.redeem("other", "pc1", ""), Err(Error::BadInvite)));
    assert!(s.redeem("secret", "../x", "").is_err());
    let (d, token) = s.redeem("secret", "Laptop", "").unwrap(); // the failed attempt didn't use it up
    assert!(matches!(s.redeem("secret", "pc2", ""), Err(Error::BadInvite)), "single use");
    s.add_invite("old", HOUR).unwrap();
    advance(&clock, 2 * HOUR);
    assert!(matches!(s.redeem("old", "pc2", ""), Err(Error::BadInvite)));

    let (d2, token2) = s.add_device("LAPTOP").unwrap();
    assert!(d2.name == "LAPTOP 2" && token != token2, "second device: {d2:?}");
    assert_eq!((token.len(), s.authenticate(&token).unwrap().id), (52, d.id));
    let seen = s.authenticate(&token).unwrap().last_seen;
    assert_eq!(seen, d.last_seen + 2 * HOUR, "the last connection wasn't saved");
    advance(&clock, Duration::from_secs(60));
    s.authenticate(&token).unwrap();
    assert_eq!(s.authenticate(&token).unwrap().last_seen, seen, "saved too often");
    s.remove_device(d.id).unwrap();
    assert!(matches!(s.authenticate(&token), Err(Error::NotFound)));
    assert!(matches!(s.remove_device(d.id), Err(Error::NotFound)));
    assert_eq!(s.devices().unwrap(), [d2]);
    assert!(s.add_device("../x").is_err(), "accepted an invalid name");
}

#[test]
fn long_repeated_names() {
    let dir = dir();
    let s = open(&dir);
    let name = format!("{} {}", "ñ".repeat(37), "b".repeat(2));
    assert_eq!(s.add_device(&name).unwrap().0.name, name);
    assert_eq!(s.add_device(&name).unwrap().0.name, format!("{} 2", "ñ".repeat(37)), "a space was left before the number");
    assert_eq!(s.add_device(&name).unwrap().0.name, format!("{} 3", "ñ".repeat(37)));
}

#[test]
fn history_by_day() {
    let dir = dir();
    let mut s = open(&dir);
    let clock = stop_clock(&mut s, OffsetDateTime::UNIX_EPOCH + 10 * 24 * HOUR + HOUR * 47 / 2);
    s.put(&w("folder/a", 0, "a", "pc1")).unwrap(); // the folder doesn't count
    advance(&clock, HOUR);
    s.delete("folder/a", 1, "pc2").unwrap();
    let rows = |from, offset| {
        let rows = s.history(from, offset).unwrap().rows;
        rows.into_iter().map(|r| (r.day, r.client, r.changed, r.deleted)).collect::<Vec<_>>()
    };
    let (one, two) = (("pc1".to_owned(), 1, 0), ("pc2".to_owned(), 0, 1));
    let row = |day, (client, changed, deleted): &(String, i64, i64)| (day, client.clone(), *changed, *deleted);
    assert_eq!(rows(10, 0), [row(10, &one), row(11, &two)]);
    assert_eq!(rows(11, 0), [row(11, &two)]);
    assert_eq!(rows(11, 3600), [row(11, &one), row(11, &two)]);
    assert_eq!(rows(10, -3600), [row(10, &one), row(10, &two)]);
}

/// Creates a database as the Go program left it: with its schema of each version and its
/// way of storing each value.
fn left_by_go(path: &Path, schema: usize, user_version: i64) {
    let db = Connection::open(path).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    for sql in &MIGRATIONS[..schema] {
        db.execute_batch(sql).unwrap();
    }
    let extra = if schema > 1 { ", 0, 1700000000000, 0" } else { "" };
    db.execute_batch(&format!(
        "INSERT INTO settings VALUES ('server_id', 'ORIGINAL');
        INSERT INTO versions VALUES (1, 'a.txt', 'A.txt', 5, '{}', 1, 0, 'pc1', 1000{extra});
        INSERT INTO files VALUES ('a.txt', 1, 0);",
        sha("a")
    ))
    .unwrap();
    if schema > 1 {
        let hash = "2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b"; // of "secret"
        db.execute_batch(&format!(
            "INSERT INTO devices VALUES (1, 'Pc1', 'pc1', x'{hash}', 1000, 2000);
            INSERT INTO invites VALUES (x'{hash}', 4102444800000);"
        ))
        .unwrap();
    }
    db.pragma_update(None, "user_version", user_version).unwrap();
}

#[test]
fn upgrade() {
    // The first schema may come without a number: that's why it says IF NOT EXISTS.
    for (schema, user_version) in [(1, 0), (1, 1), (2, 2)] {
        let dir = dir();
        let path = dir.join("with spaces and old.db");
        left_by_go(&path, schema, user_version);
        let s = Store::open(&path).unwrap();
        let e = s.get("a.txt").unwrap();
        assert!(s.id() == "ORIGINAL" && e.path == "A.txt" && !e.is_dir && e.size == 5, "{} {e:?}", s.id());
        assert_eq!((e.modified_at, e.mtime), (from_ms(1000), if schema > 1 { 1_700_000_000_000 } else { 0 }));
        if schema > 1 {
            assert_eq!(s.authenticate("secret").unwrap().name, "Pc1");
            assert_eq!(s.redeem("secret", "pc1", "").unwrap().0.name, "pc1 2");
        }
        s.db().pragma_update(None, "user_version", 99).unwrap();
        drop(s);
        assert!(matches!(Store::open(&path), Err(Error::NewerDatabase)));
    }
}

/// The Go program has to be able to read what this one writes.
#[test]
fn stored_like_go() {
    let dir = dir();
    let s = open(&dir);
    s.put(&w("x/a", 0, "a", "pc")).unwrap();
    s.add_device("pc").unwrap();
    s.add_invite("secret", HOUR).unwrap();
    let db = s.db();
    let types = |sql: &str| {
        db.query_row(sql, [], |r| (0..r.as_ref().column_count()).map(|i| Ok(r.get_ref(i)?.data_type())).collect::<rusqlite::Result<Vec<_>>>()).unwrap()
    };
    use Type::{Blob, Integer as Int, Text};
    // seq, key, path, size, sha256, version, deleted, client, modified_at, is_dir, mtime, purged, sealed
    assert_eq!(types("SELECT * FROM versions"), [Int, Text, Text, Int, Text, Int, Int, Text, Int, Int, Int, Int, Text]);
    assert_eq!(types("SELECT key, seq, deleted FROM files"), [Text, Int, Int]);
    assert_eq!(types("SELECT id, name, name_key, token_hash, created_at, last_seen FROM devices"), [Int, Text, Text, Blob, Int, Int]);
    assert_eq!(types("SELECT secret_hash, expires_at FROM invites"), [Blob, Int]);
    let pragma = |name: &str| db.pragma_query_value(None, name, |r| r.get::<_, rusqlite::types::Value>(0)).unwrap();
    assert_eq!(pragma("journal_mode"), "wal".to_owned().into());
    assert_eq!((pragma("synchronous"), pragma("foreign_keys"), pragma("user_version")), (1.into(), 1.into(), 3.into()));
}

/// A panic with the database in hand undoes its transaction and doesn't lock out the rest.
#[test]
fn survives_a_panic() {
    let dir = dir();
    let s = open(&dir);
    let failed = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        s.tx(|tx| -> Result<()> {
            tx.execute("DELETE FROM settings", [])?;
            panic!("on purpose");
        })
    }));
    assert!(failed.is_err());
    s.put(&w("a", 0, "a", "pc")).unwrap();
    assert_eq!(s.db().query_row("SELECT COUNT(*) FROM settings", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

/// Every version has a single winner, and nobody overwrites what they haven't seen.
#[test]
fn from_several_threads() {
    let dir = dir();
    let s = open(&dir);
    let won: i64 = thread::scope(|scope| {
        let all: Vec<_> = ["a", "b", "c", "d", "e", "f"]
            .map(|c| {
                let s = &s;
                scope.spawn(move || (0..10).filter(|v| s.put(&w("x", *v, c, c)).is_ok_and(|e| e.version == v + 1)).count() as i64)
            })
            .into_iter()
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).sum()
    });
    let last = s.get("x").unwrap().version;
    assert!(last >= 1 && s.versions("x", 100).unwrap().len() as i64 == last);
    assert!(won >= last, "{won} accepted, {last} recorded");
}

#[test]
fn sealed_files() {
    let dir = dir();
    let s = Store::open_as(&file(&dir), true).unwrap();
    assert!(s.sealed());
    drop(s);
    let s = open(&dir);
    assert!(s.sealed(), "it stays as it was created");
    drop(open(&rustbox_testutil::dir()));

    let with = |w: Write, sealed: &str| Write { sealed: sealed.into(), ..w };
    assert!(matches!(s.put(&with(w("x/a", 0, "a", "pc"), "1")), Err(Error::FolderMissing)));
    assert!(matches!(s.check_put(&with(w("x/a", 0, "a", "pc"), "1")), Err(Error::FolderMissing)));
    s.put(&with(folder("x", 0), "dir")).unwrap();
    assert_eq!(s.put(&with(w("x/a", 0, "a", "pc"), "1")).unwrap().sealed, "1");
    assert_eq!(s.put(&with(w("x/a", 0, "a", "pc"), "again")).unwrap().sealed, "1", "the reply was lost");
    // The same content over the current version: another name, as far as anyone can tell here.
    let e = s.put(&with(w("x/a", 1, "a", "pc"), "2")).unwrap();
    assert_eq!((e.version, e.sealed.as_str()), (2, "2"));
    let e = s.delete_sealed("x/a", 2, "pc", "gone").unwrap();
    assert_eq!((e.version, e.sealed.as_str(), e.sha256), (3, "gone", sha("a")));
    s.delete_sealed("x", 1, "pc", "gone too").unwrap();
    assert!(matches!(s.put(&with(w("x/a", 3, "a", "pc"), "4")), Err(Error::FolderMissing)));
    let sealed = |l: &[Entry]| l.iter().map(|e| e.sealed.clone()).collect::<Vec<_>>().join(" ");
    assert_eq!(sealed(&s.changes(0, 10).unwrap().changes), "gone gone too");
    assert_eq!(sealed(&s.versions("x/a", 10).unwrap()), "gone 2 1");
    assert_eq!(sealed(&s.trash(10).unwrap().files), "gone");
}

#[test]
fn an_existing_database_never_becomes_sealed() {
    let dir = dir();
    drop(open(&dir));
    let s = Store::open_as(&file(&dir), true).unwrap();
    assert!(!s.sealed());
    s.add_invite("secret", HOUR).unwrap();
    s.redeem("secret", "pc", "whatever").unwrap();
    s.check_vault("").unwrap();
}

#[test]
fn only_devices_with_the_key() {
    let dir = dir();
    let s = Store::open_as(&file(&dir), true).unwrap();
    s.add_invite("secret", HOUR).unwrap();
    assert!(matches!(s.redeem("other", "pc", "key"), Err(Error::BadInvite)));
    assert!(matches!(s.redeem("secret", "pc", ""), Err(Error::Outdated)));
    let (_, lost) = s.redeem("secret", "pc", "lost").unwrap();
    // The first device never knew: another key can still be chosen.
    s.add_invite("secret", HOUR).unwrap();
    let (_, token) = s.redeem("secret", "pc", "key").unwrap();
    assert!(s.authenticate(&lost).is_err());
    s.authenticate(&token).unwrap();
    s.check_vault("key").unwrap();
    assert!(matches!(s.check_vault("lost"), Err(Error::NeedsKey)));
    assert!(matches!(s.check_vault(""), Err(Error::Outdated)));
    // From the first time it's used, no more.
    s.add_invite("secret", HOUR).unwrap();
    assert!(matches!(s.redeem("secret", "pc2", "mine"), Err(Error::NeedsKey)));
    assert_eq!(s.redeem("secret", "pc2", "key").unwrap().0.name, "pc2", "the failed attempts used the code up");
}

/// Every live path with its content, to compare moments.
fn picture(s: &Store) -> String {
    let all = s.search("", 100).unwrap().files;
    all.iter().map(|e| format!("{}={}", e.path, if e.is_dir { "/" } else { &e.sha256[..1] })).collect::<Vec<_>>().join(" ")
}

#[test]
fn going_back_and_undoing_it() {
    let dir = dir();
    let s = open(&dir);
    for (path, c) in [("a", "a"), ("Docs/b", "b"), ("Docs/c", "c"), ("swap", "d")] {
        s.put(&w(path, 0, c, "pc")).unwrap();
    }
    let then = picture(&s);
    let to = s.moment(&Span::default(), 0, 1).unwrap().upto;
    s.put(&w("a", 1, "e", "pc")).unwrap();
    s.delete("Docs/b", 1, "pc").unwrap();
    s.put(&w("Docs/new/x", 0, "f", "pc")).unwrap();
    s.delete("swap", 1, "pc").unwrap();
    s.put(&w("swap/inside", 0, "g", "pc")).unwrap(); // a folder where a file was
    s.put(&w("a", 2, "a", "pc")).unwrap(); // and this one is already as it was
    s.put(&w("Docs/c", 1, "h", "pc")).unwrap();
    let after = picture(&s);

    let span = Span { to, ..Span::default() };
    let first = s.moment(&span, 0, 2).unwrap();
    assert_eq!(first.totals, Totals { recovered: 2, reverted: 1, removed: 2, ..Totals::default() });
    let (mut seen, mut page) = (0, first.clone());
    loop {
        seen += page.differences.len();
        if !page.has_more {
            break;
        }
        page = s.moment(&Span { upto: first.upto, ..span.clone() }, page.differences.last().unwrap().now.seq, 2).unwrap();
    }
    assert_eq!(seen, 6, "with the new folder");

    let done = s.go_back(&Span { upto: first.upto, ..span }, "pc", |_| true).unwrap();
    assert_eq!((picture(&s), &done.totals), (then.clone(), &first.totals));
    assert_eq!(s.get("Docs/b").unwrap().version, 3, "it's one more version");
    let undone = s.go_back(&Span { to: done.before, upto: done.after, folder: String::new() }, "pc", |_| true).unwrap();
    assert_eq!(picture(&s), after);
    s.go_back(&Span { to: undone.before, upto: undone.after, folder: String::new() }, "pc", |_| true).unwrap();
    assert_eq!(picture(&s), then, "and once more");
}

#[test]
fn going_back_only_in_a_folder_and_not_past_newer_changes() {
    let dir = dir();
    let s = open(&dir);
    s.put(&w("a/x", 0, "a", "pc")).unwrap();
    s.put(&w("a b/x", 0, "a", "pc")).unwrap(); // sorts next to the folder
    let to = s.moment(&Span::default(), 0, 1).unwrap().upto;
    for path in ["a/x", "a b/x"] {
        s.put(&w(path, 1, "b", "pc")).unwrap();
    }
    s.put(&w("a/n/1", 0, "c", "pc")).unwrap();
    let upto = s.moment(&Span::default(), 0, 1).unwrap().upto;
    s.put(&w("a/n/2", 0, "d", "pc")).unwrap(); // after the person looked
    let done = s.go_back(&Span { to, upto, folder: "A".into() }, "pc", |_| true).unwrap();
    assert_eq!(done.totals, Totals { reverted: 1, removed: 1, kept: 1, ..Totals::default() });
    assert_eq!(picture(&s), "a=/ a b=/ a b/x=b a/n=/ a/n/2=d a/x=a");
}

/// Not knowing what there was isn't the same as knowing there was nothing: a live file
/// must not be deleted for that.
#[test]
fn going_back_past_what_is_kept_deletes_nothing() {
    let dir = dir();
    let mut s = open(&dir);
    let start = OffsetDateTime::UNIX_EPOCH + 100 * HOUR;
    let clock = stop_clock(&mut s, start);
    for path in ["changed", "emptied"] {
        s.put(&w(path, 0, "a", "pc")).unwrap();
    }
    s.put(&w("deleted", 0, "z", "pc")).unwrap();
    advance(&clock, HOUR);
    for path in ["changed", "emptied"] {
        s.put(&w(path, 1, "b", "pc")).unwrap();
    }
    s.delete("deleted", 1, "pc").unwrap();
    s.delete("emptied", 2, "pc").unwrap();
    s.empty_trash("emptied").unwrap();
    advance(&clock, HOUR);
    s.put(&w("emptied", 3, "c", "pc")).unwrap();
    advance(&clock, HOUR);
    s.purge_older(start + 2 * HOUR).unwrap();

    let before = picture(&s);
    let to = s.point(start).unwrap();
    let seen = s.moment(&Span { to, ..Span::default() }, 0, 10).unwrap();
    let done = s.go_back(&Span { to, upto: seen.upto, folder: String::new() }, "pc", |_| true).unwrap();
    assert_eq!((done.totals.lost, picture(&s)), (3, before), "{:?}", done.totals);
    assert_eq!(seen.totals, done.totals);

    // Without its content, a version isn't put back either.
    let to = s.moment(&Span::default(), 0, 1).unwrap().upto;
    s.put(&w("changed", 2, "d", "pc")).unwrap();
    let done = s.go_back(&Span { to, upto: i64::MAX, folder: String::new() }, "pc", |_| false).unwrap();
    assert_eq!((done.totals.lost, s.get("changed").unwrap().version), (1, 3));
}
