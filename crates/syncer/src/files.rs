//! Every operation on the synced folder. They all block.

use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::anyhow;
use bytes::Bytes;
use data_encoding::{BASE32_NOPAD, HEXLOWER};
use rustbox_api::{META_DIR, key};
use sha2::{Digest, Sha256};
use time::format_description::BorrowedFormatItem;
use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::decide::Base;
use crate::fault::Fault;
use crate::os::{hide, is_missing};
use crate::parts::{Proof, Recipe};
use crate::root::{Kind, Meta, Root, from_unix_millis, unix_nanos};
use crate::scan::{Found, ignored};

pub const TMP_DIR: &str = ".rustbox/tmp";
pub const TRASH_DIR: &str = ".rustbox/trash";
/// Versions that another device replaced. The server has them, so these are only at hand
/// for a while, unlike what goes to the trash.
pub const REPLACED_DIR: &str = ".rustbox/replaced";
pub const STATE_FILE: &str = ".rustbox/state.db";

/// What the replaced versions may take, and how many there may be.
const REPLACED_MAX: u64 = 1 << 30;
const REPLACED_COUNT: usize = 5000;

const TRASH_STAMP: &[BorrowedFormatItem] = format_description!("[year]-[month]-[day] [hour].[minute].[second]");
const STAMP_LEN: usize = "2006-01-02 15.04.05".len();

/// The synced folder. Whoever works inside it keeps an `Arc` to it.
pub struct Folder {
    pub root: Root,
    /// Name of this device.
    client: String,
    /// Dropped after `root`: it tells the other end that nothing uses the folder anymore.
    _released: oneshot::Sender<()>,
}

/// What the server declares about what it sends.
#[derive(Clone, Debug)]
pub struct Content {
    pub base: Base,
    /// Unix milliseconds; 0 = unknown.
    pub mtime: i64,
}

/// A complete, verified file, ready to be published. Dropping it removes the temporary
/// one if it's still there.
pub struct Staged {
    tmp: String,
    pub base: Base,
    pub info: Found,
    /// What was found out about the file it replaces.
    pub old: Option<Proof>,
    folder: Arc<Folder>,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = self.folder.root.remove(&self.tmp);
    }
}

impl Folder {
    /// Also returns what resolves when the last user of the folder is gone.
    pub fn open(dir: &Path, client: String, must_exist: bool) -> Result<(Folder, oneshot::Receiver<()>), Fault> {
        if !must_exist {
            std::fs::create_dir_all(dir)?;
        } else if let Err(err) = std::fs::metadata(dir.join(STATE_FILE)) {
            tracing::warn!(dir = %dir.display(), %err, "the synced folder is missing");
            return Err(Fault::Fatal(Error::FolderMissing));
        }
        let root = Root::open(dir)?;
        for d in [TMP_DIR, TRASH_DIR, REPLACED_DIR] {
            root.mkdir_all(d, true)?;
        }
        hide(&dir.join(META_DIR));
        let (released, gone) = oneshot::channel();
        Ok((Folder { root, client, _released: released }, gone))
    }

    /// Discards half-finished downloads. Only called with the state locked.
    pub fn clean_temp(&self) {
        for entry in self.root.read_dir(TMP_DIR).unwrap_or_default() {
            let _ = self.root.remove(inside(TMP_DIR, &entry.name.to_string_lossy()));
        }
    }

    /// `None` if there's nothing with that name.
    pub fn look(&self, p: &str) -> io::Result<Option<Meta>> {
        match self.root.lstat(p) {
            Ok(meta) => Ok(Some(meta)),
            Err(e) if is_missing(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Tells whether `a` and `b` are two different things that exist at once. On Windows,
    /// two names that differ only in case are always the same one.
    pub fn twin(&self, a: &str, b: &str) -> io::Result<bool> {
        match self.root.lstat(b) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
            Ok(_) => Ok(!self.root.same(a, b)?),
        }
    }

    /// Reads the file and confirms it didn't change while being read.
    pub fn hash(&self, p: &str, stop: &CancellationToken) -> Result<(String, Found), Fault> {
        let mut file = self.root.open_file(p)?;
        let before = file.metadata()?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 256 << 10];
        let mut size = 0;
        loop {
            if stop.is_cancelled() {
                return Err(Fault::Canceled);
            }
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hash.update(&buf[..n]);
                    size += n as u64;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        let after = file.metadata()?;
        let mtime = before.modified()?;
        if size != before.len() || after.len() != size || after.modified()? != mtime {
            return Err(Fault::Changing);
        }
        Ok((HEXLOWER.encode(&hash.finalize()), Found { path: p.to_owned(), is_dir: false, size: size as i64, mtime: unix_nanos(mtime) }))
    }

    /// Retries for a moment: antivirus and indexers hold on to freshly written files.
    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.root.rename(from, to) {
                Err(e) if e.kind() != ErrorKind::NotFound && attempt < 6 => thread::sleep(Duration::from_millis(attempt * 20)),
                done => return done,
            }
        }
    }

    /// Publishes a temporary file at its destination without overwriting anything that
    /// showed up there: then it fails with `AlreadyExists`.
    pub fn place(&self, staged: &Staged, dst: &str) -> io::Result<()> {
        self.place_file(&staged.tmp, dst)
    }

    fn place_file(&self, tmp: &str, dst: &str) -> io::Result<()> {
        match self.root.link(tmp, dst) {
            Ok(()) => {
                let _ = self.root.remove(tmp); // if it's left over, it gets cleaned up at startup
                Ok(())
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(e),
            // FAT and exFAT have no hard links.
            Err(_) if self.look(dst)?.is_some() => Err(ErrorKind::AlreadyExists.into()),
            Err(_) => self.rename(tmp, dst),
        }
    }

    /// Moves a file to the local trash, keeping its path. Returns where it is now.
    pub fn to_trash(&self, p: &str) -> io::Result<String> {
        self.keep_in(TRASH_DIR, p, local_now())
    }

    /// The same for a version that another device replaced.
    pub fn to_replaced(&self, p: &str) -> io::Result<String> {
        self.keep_in(REPLACED_DIR, p, local_now())
    }

    fn keep_in(&self, dir: &str, p: &str, at: OffsetDateTime) -> io::Result<String> {
        let dst = format!("{dir}/{}-{}/{p}", stamp(at), &random()[..6]);
        self.root.mkdir_all(parent(&dst), true)?;
        self.rename(p, &dst)?;
        Ok(dst)
    }

    /// Renames `from` as a conflict copy of `p` and returns the name.
    pub fn to_conflict(&self, from: &str, p: &str) -> Result<String, Fault> {
        let now = local_now();
        for n in 1..1000 {
            let dst = conflict_name(p, &self.client, now, n);
            if !self.taken(&dst)? {
                if let Some((dir, _)) = dst.rsplit_once('/') {
                    self.root.mkdir_all(dir, false)?;
                }
                self.rename(from, &dst)?;
                return Ok(dst);
            }
        }
        Err(anyhow!("too many conflict copies").into())
    }

    /// Whether there is something with that name, or with one that differs only in case:
    /// Linux allows both at once, but they couldn't be synced.
    fn taken(&self, p: &str) -> Result<bool, Fault> {
        if self.look(p)?.is_some() {
            return Ok(true);
        }
        let dir = p.rsplit_once('/').map_or(".", |(dir, _)| dir);
        let entries = match self.root.read_dir(dir) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            entries => entries?,
        };
        let name = key(base_name(p));
        Ok(entries.iter().any(|e| e.name.to_str().is_some_and(|n| key(n) == name)))
    }

    /// Sets aside whatever prevents creating `p`: a file where a folder is needed, or a
    /// folder where the file goes. Returns the name of the conflict copy, if one was made.
    pub fn clear_way(&self, p: &str) -> Result<Option<String>, Fault> {
        let missing = |e: &io::Error| e.kind() == ErrorKind::NotFound;
        for (i, _) in p.match_indices('/') {
            match self.root.lstat(&p[..i]) {
                Err(e) if missing(&e) => return Ok(None),
                Err(e) => return Err(e.into()),
                Ok(m) if m.kind == Kind::File => return self.to_conflict(&p[..i], &p[..i]).map(Some),
                Ok(_) => {}
            }
        }
        match self.root.lstat(p) {
            Err(e) if missing(&e) => Ok(None),
            Err(e) => Err(e.into()),
            // Removing it only works if it's empty.
            Ok(m) if m.kind == Kind::Dir && self.root.remove(p).is_err() => self.to_conflict(p, p).map(Some),
            Ok(_) => Ok(None),
        }
    }

    /// Removes an empty folder. If all that is left are files that aren't synced
    /// (Thumbs.db and the like), it goes to the trash whole. `false` if it holds anything
    /// else.
    pub fn remove_dir(&self, p: &str) -> io::Result<bool> {
        match self.root.remove(p) {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
            Err(_) => {}
        }
        if !self.only_junk(p)? {
            return Ok(false);
        }
        self.to_trash(p)?;
        Ok(true)
    }

    fn only_junk(&self, dir: &str) -> io::Result<bool> {
        for entry in self.root.read_dir(dir)? {
            if !ignored(&inside(dir, &entry.name.to_string_lossy())) {
                return Ok(false);
            }
        }
        Ok(true) // inside something ignored, everything is
    }

    /// Receives content into a temporary file, checks the hash and leaves it ready, with
    /// its original time. `chunks` ends in `None`; if it's cut before that, whoever was
    /// sending gave up.
    pub fn stage(self: &Arc<Self>, content: Content, chunks: mpsc::Receiver<Option<Bytes>>) -> Result<Staged, Fault> {
        self.write_temp(content, |_, each| {
            let mut chunks = chunks;
            while let Some(chunk) = chunks.blocking_recv().ok_or(Fault::Canceled)? {
                each(&chunk)?;
            }
            Ok(())
        })
    }

    /// The same for content in chunks: `chunks` only brings those `recipe` lacks.
    pub fn stage_parts(self: &Arc<Self>, content: Content, recipe: Recipe, chunks: mpsc::Receiver<Option<Bytes>>) -> Result<Staged, Fault> {
        let mut proof = None;
        let mut staged = self.write_temp(content, |tmp, each| {
            proof = recipe.follow(&self.root.open_file(tmp)?, chunks, each)?;
            Ok(())
        })?;
        staged.old = proof;
        Ok(staged)
    }

    /// Writes the whole content and makes sure it's on the disk before closing the file.
    fn write_temp(
        self: &Arc<Self>,
        content: Content,
        write: impl FnOnce(&str, &mut dyn FnMut(&[u8]) -> Result<(), Fault>) -> Result<(), Fault>,
    ) -> Result<Staged, Fault> {
        let tmp = temp_name();
        let mut file = self.root.create_new(&tmp)?;
        let mut staged = Staged { tmp, base: content.base, info: Found::default(), old: None, folder: self.clone() };
        let mut hash = Sha256::new();
        write(&staged.tmp, &mut |data| {
            hash.update(data);
            Ok(file.write_all(data)?)
        })?;
        if HEXLOWER.encode(&hash.finalize()) != staged.base.hash {
            return Err(anyhow!("the downloaded content arrived damaged").into());
        }
        file.sync_all()?;
        drop(file);
        staged.finish(content.mtime)?;
        Ok(staged)
    }

    /// Takes out of the trash content that is needed elsewhere: that way moving a large
    /// file on one device doesn't force the others to download it again.
    pub fn reuse(self: &Arc<Self>, trashed: &str, content: &Content, stop: &CancellationToken) -> Option<Staged> {
        let (hash, _) = self.hash(trashed, stop).ok()?;
        let tmp = temp_name();
        if hash != content.base.hash || self.rename(trashed, &tmp).is_err() {
            return None;
        }
        let mut staged = Staged { tmp, base: content.base.clone(), info: Found::default(), old: None, folder: self.clone() };
        staged.finish(content.mtime).ok()?;
        Some(staged)
    }

    /// Removes from the trash, and from the replaced versions, whatever went in more than
    /// `days` days ago.
    pub fn purge_trash(&self, days: u32) -> io::Result<()> {
        let now = local_now();
        let cutoff = PrimitiveDateTime::new(now.date(), now.time()).checked_sub(time::Duration::days(days.into()));
        let mut result = Ok(());
        for dir in [TRASH_DIR, REPLACED_DIR] {
            for name in self.kept(dir)? {
                if stamped(&name).is_some_and(|at| Some(at) < cutoff) {
                    result = self.root.remove_all(inside(dir, &name)).and(result); // the others still have to go
                }
            }
        }
        result
    }

    /// Removes the oldest replaced versions, if they take too much. The last one stays, no
    /// matter how large it is.
    pub fn trim_replaced(&self) -> io::Result<()> {
        self.trim_replaced_to(REPLACED_MAX, REPLACED_COUNT)
    }

    fn trim_replaced_to(&self, max: u64, count: usize) -> io::Result<()> {
        let mut names: Vec<_> = self.kept(REPLACED_DIR)?.into_iter().filter(|n| stamped(n).is_some()).collect();
        names.sort_by(|a, b| b.cmp(a)); // the newest first
        let (mut total, mut result) = (0, Ok(()));
        for (i, name) in names.iter().enumerate() {
            let path = inside(REPLACED_DIR, name);
            if total <= max && i < count {
                total += self.size_of(&path).unwrap_or(0);
            }
            if i > 0 && (total > max || i >= count) {
                result = self.root.remove_all(path).and(result);
            }
        }
        result
    }

    fn size_of(&self, dir: &str) -> io::Result<u64> {
        let mut total = 0;
        for entry in self.root.read_dir(dir)? {
            let path = inside(dir, &entry.name.to_string_lossy());
            total += match entry.kind {
                Kind::Dir => self.size_of(&path)?,
                Kind::File => self.root.lstat(&path)?.size.unsigned_abs(),
                Kind::Other => 0,
            };
        }
        Ok(total)
    }

    /// The names of what is in the trash or among the replaced versions.
    fn kept(&self, dir: &str) -> io::Result<Vec<String>> {
        Ok(self.root.read_dir(dir)?.into_iter().filter_map(|e| e.name.into_string().ok()).collect())
    }
}

impl Staged {
    fn finish(&mut self, mtime: i64) -> io::Result<()> {
        if let Some(t) = from_unix_millis(mtime).filter(|_| mtime > 0) {
            let _ = self.folder.root.set_mtime(&self.tmp, t); // without the original time the file is just as good
        }
        let meta = self.folder.root.lstat(&self.tmp)?;
        self.info = Found { size: meta.size, mtime: meta.mtime, ..Found::default() };
        Ok(())
    }
}

fn temp_name() -> String {
    format!("{TMP_DIR}/download-{}", random())
}

fn random() -> String {
    BASE32_NOPAD.encode(&rand::random::<[u8; 16]>())
}

pub fn now() -> i64 {
    unix_nanos(SystemTime::now())
}

fn local_now() -> OffsetDateTime {
    OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc())
}

/// When something went into the trash. `None` if the program didn't put it there.
fn stamped(name: &str) -> Option<PrimitiveDateTime> {
    PrimitiveDateTime::parse(name.get(..STAMP_LEN)?, TRASH_STAMP).ok()
}

fn stamp(at: OffsetDateTime) -> String {
    at.format(TRASH_STAMP).unwrap_or_default()
}

#[cfg(test)]
pub fn sha256(data: &[u8]) -> String {
    HEXLOWER.encode(&Sha256::digest(data))
}

/// The folder that contains `p`; "." is the root.
pub fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or(".", |(dir, _)| dir)
}

pub fn base_name(p: &str) -> &str {
    p.rsplit_once('/').map_or(p, |(_, name)| name)
}

/// The path of something inside a folder.
pub fn inside(dir: &str, name: &str) -> String {
    if dir == "." { name.to_owned() } else { format!("{dir}/{name}") }
}

/// Builds "name (conflict <client> <date>).ext".
fn conflict_name(p: &str, client: &str, at: OffsetDateTime, n: u32) -> String {
    let units = |s: &str| s.encode_utf16().count();
    let name = base_name(p);
    let dir = &p[..p.len() - name.len()];
    let (stem, ext) = match name.rfind('.') {
        // ".env" has no extension, and a very long "extension" is part of the name.
        Some(dot) if dot > 0 && units(&name[dot..]) <= 40 => name.split_at(dot),
        _ => (name, ""),
    };
    let number = if n > 1 { format!(" {n}") } else { String::new() };
    let suffix = format!(" (conflict {client} {}{number})", stamp(at));
    let mut stem = stem.to_owned();
    while units(&stem) + units(&suffix) + units(ext) > 255 && stem.chars().nth(1).is_some() {
        stem.pop();
    }
    format!("{dir}{stem}{suffix}{ext}")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn open(dir: &Path) -> Arc<Folder> {
        Arc::new(Folder::open(dir, "pc1".into(), false).unwrap().0)
    }

    fn content(data: &[u8], mtime: i64) -> Content {
        Content { base: Base { version: 1, hash: sha256(data) }, mtime }
    }

    fn stage(f: &Arc<Folder>, c: Content, chunks: &[Option<&'static [u8]>]) -> Result<Staged, Fault> {
        let (tx, rx) = mpsc::channel(chunks.len().max(1));
        for chunk in chunks {
            tx.try_send(chunk.map(Bytes::from_static)).unwrap();
        }
        drop(tx);
        f.stage(c, rx)
    }

    fn temporaries(f: &Folder) -> usize {
        f.root.read_dir(TMP_DIR).unwrap().len()
    }

    #[test]
    fn conflict_names() {
        let at = time::macros::datetime!(2026-12-24 15:04:05 UTC);
        for (p, want) in [
            ("a/report.final.pdf", "a/report.final (conflict pc1 2026-12-24 15.04.05).pdf"),
            (".env", ".env (conflict pc1 2026-12-24 15.04.05)"),
            ("README", "README (conflict pc1 2026-12-24 15.04.05)"),
        ] {
            assert_eq!(conflict_name(p, "pc1", at, 1), want);
        }
        assert_eq!(conflict_name("a.b", "pc1", at, 2), "a (conflict pc1 2026-12-24 15.04.05 2).b");
        let long = conflict_name(&("ñ".repeat(251) + ".txt"), &"c".repeat(40), at, 999);
        assert!(rustbox_api::validate_path(&long).is_ok() && long.ends_with(").txt"), "{long}");
        let odd = conflict_name(&("a.".to_owned() + &"x".repeat(100)), "pc1", at, 1);
        assert!(odd.ends_with("x (conflict pc1 2026-12-24 15.04.05)"), "{odd}");
    }

    /// Not even if both are made within the same second.
    #[test]
    fn conflict_copies_never_differ_only_in_case() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        fs::create_dir(dir.join("d")).unwrap();
        for within in ["", "d/"] {
            let copies = ["a.txt", "A.TXT", "a.TXT"].map(|name| {
                fs::write(dir.join("d/new"), name).unwrap();
                f.to_conflict("d/new", &format!("{within}{name}")).unwrap()
            });
            let keys: std::collections::HashSet<_> = copies.iter().map(|c| key(c)).collect();
            assert_eq!(keys.len(), 3, "{copies:?}");
        }
    }

    #[test]
    fn purging() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        for (i, days) in [40, 2].into_iter().enumerate() {
            fs::write(dir.join("x.txt"), i.to_string()).unwrap();
            f.keep_in(TRASH_DIR, "x.txt", local_now() - time::Duration::days(days)).unwrap();
        }
        fs::create_dir(dir.join(TRASH_DIR).join("something of mine")).unwrap();
        f.purge_trash(30).unwrap();
        let mut left: Vec<_> = f.root.read_dir(TRASH_DIR).unwrap().into_iter().map(|e| e.name.into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left.len(), 2, "{left:?}");
        assert_eq!(fs::read_to_string(dir.join(TRASH_DIR).join(&left[0]).join("x.txt")).unwrap(), "1");
        assert_eq!(left[1], "something of mine", "deleted something the program didn't put there");
        f.purge_trash(u32::MAX).unwrap();
    }

    #[test]
    fn replaced_versions_have_a_limit() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        let mut kept = Vec::new();
        for days in [1, 3, 2, 4] {
            fs::create_dir_all(dir.join("a")).unwrap();
            fs::write(dir.join("a/x.txt"), "x".repeat(100)).unwrap();
            kept.push(f.keep_in(REPLACED_DIR, "a/x.txt", local_now() - time::Duration::days(days)).unwrap());
        }
        let left = || kept.iter().map(|p| dir.join(p).exists()).collect::<Vec<_>>();
        f.trim_replaced().unwrap();
        assert_eq!(left(), [true; 4]);
        f.trim_replaced_to(300, 9).unwrap();
        assert_eq!(left(), [true, true, true, false]);
        f.trim_replaced_to(1000, 2).unwrap();
        assert_eq!(left(), [true, false, true, false]);
        f.trim_replaced_to(50, 9).unwrap();
        assert_eq!(left(), [true, false, false, false]);
    }

    #[test]
    fn staging() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        let good = stage(&f, content(b"hello", 1_246_616_430_123), &[Some(b"he"), Some(b"llo"), None]).unwrap();
        assert_eq!((good.info.size, good.info.mtime), (5, 1_246_616_430_123_000_000));
        f.place(&good, "a.txt").unwrap();
        assert_eq!(f.place(&good, "a.txt").unwrap_err().kind(), ErrorKind::AlreadyExists);
        drop(good);
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"hello");

        assert!(matches!(stage(&f, content(b"hello", 0), &[Some(b"hel")]), Err(Fault::Canceled)), "it was cut");
        assert!(matches!(stage(&f, content(b"hello", 0), &[Some(b"HELLO"), None]), Err(Fault::Other(_))), "it's damaged");
        let unused = stage(&f, content(b"", i64::MAX), &[None]).unwrap();
        assert_eq!(temporaries(&f), 1);
        drop(unused);
        assert_eq!(temporaries(&f), 0);
    }

    /// Without hard links, as in FAT, it doesn't overwrite either.
    #[test]
    fn placing() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        fs::write(dir.join("new"), "new").unwrap();
        fs::write(dir.join("old"), "old").unwrap();
        assert_eq!(f.place_file("new", "old").unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert!(f.place_file("new", "missing/x").is_err());
        assert_eq!((fs::read(dir.join("new")).unwrap(), fs::read(dir.join("old")).unwrap()), (b"new".to_vec(), b"old".to_vec()));
        f.place_file("new", "other").unwrap();
        assert!(!dir.join("new").exists());
    }

    #[test]
    fn reusing() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        fs::write(dir.join("x"), "hello").unwrap();
        let trashed = f.to_trash("x").unwrap();
        let stop = CancellationToken::new();
        assert!(f.reuse(&trashed, &content(b"other", 0), &stop).is_none());
        let staged = f.reuse(&trashed, &content(b"hello", 5000), &stop).unwrap();
        assert_eq!(staged.info.mtime, 5_000_000_000);
        assert!(f.reuse(&trashed, &content(b"hello", 0), &stop).is_none(), "it's no longer there");
    }

    #[test]
    fn making_room() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        fs::write(dir.join("file"), "1").unwrap();
        assert!(f.clear_way("file").unwrap().is_none() && f.clear_way("a/b/c").unwrap().is_none());
        let copy = f.clear_way("file/x/y").unwrap().unwrap();
        assert_eq!(fs::read(dir.join(copy)).unwrap(), b"1");
        fs::create_dir_all(dir.join("full/inside")).unwrap();
        fs::create_dir_all(dir.join("empty")).unwrap();
        assert!(f.clear_way("empty").unwrap().is_none() && !dir.join("empty").exists());
        assert!(dir.join(f.clear_way("full").unwrap().unwrap()).join("inside").exists() && !dir.join("full").exists());

        fs::create_dir_all(dir.join("d/sub.tmp")).unwrap();
        fs::write(dir.join("d/Thumbs.db"), "").unwrap();
        fs::write(dir.join("d/sub.tmp/x"), "").unwrap();
        assert!(f.remove_dir("d").unwrap() && f.remove_dir("d").unwrap());
        fs::create_dir_all(dir.join("e/sub")).unwrap();
        assert!(!f.remove_dir("e").unwrap());
    }

    #[test]
    fn hashing() {
        let dir = rustbox_testutil::dir();
        let f = open(&dir);
        fs::write(dir.join("x"), vec![7; 1 << 20]).unwrap();
        let stop = CancellationToken::new();
        let (hash, found) = f.hash("x", &stop).unwrap();
        assert_eq!((hash, found.size), (sha256(&vec![7; 1 << 20]), 1 << 20));
        assert_eq!(found.mtime, f.root.lstat("x").unwrap().mtime);
        assert!(f.hash("missing", &stop).unwrap_err().is_missing_file());
        stop.cancel();
        assert!(matches!(f.hash("x", &stop), Err(Fault::Canceled)));
    }

    #[test]
    fn tells_when_nobody_uses_it() {
        let dir = rustbox_testutil::dir();
        let (f, mut gone) = Folder::open(&dir, "pc1".into(), false).unwrap();
        let f = Arc::new(f);
        let staged = stage(&f, content(b"", 0), &[None]).unwrap();
        drop(f);
        assert_eq!(gone.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        drop(staged);
        assert_eq!(gone.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert!(matches!(Folder::open(&dir, "pc1".into(), true), Err(Fault::Fatal(Error::FolderMissing))));
    }
}
