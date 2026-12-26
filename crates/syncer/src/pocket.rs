//! What a phone needs: it doesn't keep the whole folder, it brings and sends one file at a
//! time, and remembers those it was asked to keep.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{fs, io};

use anyhow::{Context, anyhow, bail};
use rustbox_api::{Entry, code, key, numbered, validate_path};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as Turn;
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use crate::decide::DIR_HASH;
use crate::fault::Fault;
use crate::files::{Folder, inside, now};
use crate::remote::{Cached, panicked};
use crate::scan::Found;
use crate::view::{View, explain};

/// Files that were opened, named by their hash.
const FILES: &str = "files";
/// Files to send.
const OUT: &str = "out";
const INDEX: &str = "index.json";
/// What the files that were only opened may take up, all together.
const ROOM: i64 = 512 << 20;
/// How many `name (2)` to try before giving up.
const NAMES: usize = 50;

/// A file that is on this device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Kept {
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub version: i64,
    #[serde(rename = "mtimeMs")]
    pub mtime: i64,
    /// The person asked to have it without a connection. The rest go when room is needed.
    #[serde(rename = "isPinned")]
    pub pinned: bool,
    /// Last time it was opened, in Unix nanoseconds.
    pub used: i64,
}

/// A file on its way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transfer {
    pub path: String,
    pub is_upload: bool,
    pub done: u64,
    pub total: i64,
}

struct Live {
    path: String,
    upload: bool,
    total: i64,
    moved: Arc<AtomicU64>,
}

/// Forgets a transfer however it ends.
struct Going<'a>(&'a Pocket, u64);

impl Drop for Going<'_> {
    fn drop(&mut self) {
        lock(&self.0.going).remove(&self.1);
    }
}

/// Single files of a server.
pub struct Pocket {
    pub view: View,
    dir: PathBuf,
    folder: Arc<Folder>,
    index: Mutex<HashMap<String, Kept>>,
    /// One turn per path: opening a file twice brings it only once.
    turns: Mutex<HashMap<String, Arc<Turn<()>>>>,
    going: Mutex<BTreeMap<u64, Live>>,
    next: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pocket {
    /// `dir` belongs only to this. It blocks.
    pub fn open(view: View, dir: &Path) -> anyhow::Result<Pocket> {
        let (folder, _) = Folder::open(dir, "Phone".into(), false)?;
        folder.clean_temp();
        for d in [FILES, OUT] {
            folder.root.mkdir_all(d, true)?;
        }
        // Damaged is the same as empty: everything can be brought again.
        let index: Vec<Kept> = fs::read(dir.join(INDEX)).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default();
        let index: HashMap<_, _> = index.into_iter().map(|k| (key(&k.path), k)).collect();
        for entry in folder.root.read_dir(FILES)? {
            if !index.values().any(|k| *k.sha256 == *entry.name) {
                let _ = folder.root.remove(inside(FILES, &entry.name.to_string_lossy()));
            }
        }
        Ok(Pocket {
            view,
            dir: dir.to_owned(),
            folder: Arc::new(folder),
            index: Mutex::new(index),
            turns: Mutex::default(),
            going: Mutex::default(),
            next: AtomicU64::new(1),
        })
    }

    /// The files that are on this device, by name.
    pub fn kept(&self) -> Vec<Kept> {
        let mut all: Vec<_> = lock(&self.index).values().cloned().collect();
        all.sort_by_cached_key(|k| key(&k.path));
        all
    }

    pub fn going(&self) -> Vec<Transfer> {
        let show = |l: &Live| Transfer { path: l.path.clone(), is_upload: l.upload, done: l.moved.load(Ordering::Relaxed), total: l.total };
        lock(&self.going).values().map(show).collect()
    }

    fn begin(&self, path: &str, upload: bool, total: i64) -> (Going<'_>, crate::remote::Remote) {
        let mut remote = self.view.remote.clone();
        remote.moved = Arc::default();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.going).insert(id, Live { path: path.to_owned(), upload, total, moved: remote.moved.clone() });
        (Going(self, id), remote)
    }

    /// Changes the list of what is here, saves it and removes what is no longer needed.
    fn note(&self, change: impl FnOnce(&mut HashMap<String, Kept>)) -> io::Result<()> {
        let mut index = lock(&self.index);
        let before: Vec<_> = index.values().map(|k| k.sha256.clone()).collect();
        change(&mut index);
        let mut loose: Vec<_> = index.values().filter(|k| !k.pinned).map(|k| (k.used, k.size, key(&k.path))).collect();
        loose.sort_by(|a, b| b.cmp(a));
        let mut room = ROOM;
        for (i, (_, size, path)) in loose.iter().enumerate() {
            room -= size;
            // The latest one is being used, whatever its size.
            if room < 0 && i > 0 {
                index.remove(path);
            }
        }
        let list: Vec<_> = index.values().collect();
        let temp = self.dir.join(format!("{INDEX}.new"));
        fs::write(&temp, serde_json::to_vec(&list)?)?;
        fs::rename(&temp, self.dir.join(INDEX))?;
        for sha in before {
            if !index.values().any(|k| k.sha256 == sha) {
                let _ = self.folder.root.remove(inside(FILES, &sha));
            }
        }
        Ok(())
    }

    fn local(&self, sha256: &str) -> PathBuf {
        self.dir.join(FILES).join(sha256)
    }

    fn known(&self, path: &str) -> Option<Kept> {
        let known = lock(&self.index).get(&key(path)).cloned()?;
        self.local(&known.sha256).exists().then_some(known)
    }

    /// Brings the current version of a file, unless it's already here, and tells where it
    /// is. Without a connection, the one that was here is good enough: `false` says that it
    /// may be an old one.
    pub async fn fetch(&self, path: &str) -> anyhow::Result<(Kept, PathBuf, bool)> {
        let turn = lock(&self.turns).entry(key(path)).or_default().clone();
        let _turn = turn.lock().await;
        let known = self.known(path);
        let result = match self.bring(path, known.as_ref()).await {
            Ok(kept) => Ok((kept, true)),
            Err(Fault::Unreachable(_)) if known.is_some() => Ok((known.unwrap_or_default(), false)),
            Err(e) => Err(explain(e)),
        };
        let (mut kept, fresh) = result?;
        kept.used = now();
        kept.pinned = lock(&self.index).get(&key(path)).is_some_and(|k| k.pinned);
        let entry = kept.clone();
        self.note(|index| drop(index.insert(key(&entry.path), entry)))?;
        let at = self.local(&kept.sha256);
        Ok((kept, at, fresh))
    }

    async fn bring(&self, path: &str, known: Option<&Kept>) -> Result<Kept, Fault> {
        let e = self.stat(path).await?.filter(|e| !e.deleted && !e.is_dir).ok_or_else(|| anyhow!("that file is no longer there"))?;
        let kept = Kept { path: e.path.clone(), sha256: e.sha256.clone(), size: e.size, version: e.version, mtime: e.mtime, pinned: false, used: 0 };
        let dst = inside(FILES, &e.sha256);
        if self.folder.look(&dst)?.is_some_and(|m| m.size == e.size) {
            return Ok(kept);
        }
        let (_going, remote) = self.begin(&e.path, false, e.size);
        let old = known.map(|k| {
            let found = Found { path: inside(FILES, &k.sha256), is_dir: false, size: k.size, mtime: 0 };
            (Cached { found, hash: k.sha256.clone(), cuts: None }, (k.version > 0).then_some(k.version))
        });
        let staged = remote.download(self.folder.clone(), &e, old.as_ref().map(|(c, v)| (c, *v)), &CancellationToken::new()).await?;
        if staged.base.hash != e.sha256 {
            return Err(Fault::Changing); // somebody has just changed it: trying again gets the new one
        }
        let folder = self.folder.clone();
        spawn_blocking(move || match folder.place(&staged, &dst) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            done => done,
        })
        .await
        .map_err(panicked)??;
        Ok(kept)
    }

    /// Keeps a file here to have it without a connection, or stops doing it.
    pub async fn pin(&self, path: &str, on: bool) -> anyhow::Result<()> {
        if on {
            self.fetch(path).await?;
        }
        self.note(|index| {
            if let Some(k) = index.get_mut(&key(path)) {
                k.pinned = on;
            }
        })?;
        Ok(())
    }

    /// Brings the latest version of what is kept. Returns how many changed.
    pub async fn refresh(&self) -> anyhow::Result<usize> {
        let mut changed = 0;
        for old in self.kept().into_iter().filter(|k| k.pinned) {
            match self.stat(&old.path).await {
                Ok(Some(e)) if !e.deleted && e.sha256 == old.sha256 => {}
                Ok(Some(e)) if !e.deleted => {
                    self.fetch(&old.path).await?;
                    changed += 1;
                }
                Ok(_) => {
                    self.note(|index| drop(index.remove(&key(&old.path))))?;
                    changed += 1;
                }
                Err(e) => return Err(explain(e)),
            }
        }
        Ok(changed)
    }

    /// Removes from this device everything that was only opened.
    pub fn clear(&self) -> anyhow::Result<()> {
        Ok(self.note(|index| index.retain(|_, k| k.pinned))?)
    }

    /// The latest version of a path, deleted or not. `None` if there was never one, or
    /// nothing is left of it.
    async fn stat(&self, path: &str) -> Result<Option<Entry>, Fault> {
        match self.view.versions_now(path).await {
            Ok(list) => Ok(list.files.into_iter().max_by_key(|e| e.version)),
            Err(e) if e.has_code(code::NOT_FOUND) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The version to write on top of so that `path` exists. `None` if it's taken.
    async fn base(&self, path: &str) -> Result<Option<i64>, Fault> {
        if let Some(e) = self.stat(path).await? {
            return Ok(e.deleted.then_some(e.version));
        }
        // A deletion whose versions were all removed is only seen among the changes. Asking
        // for them takes longer, but it happens only the first time.
        if self.view.remote.vault.is_none() {
            return Ok(Some(0));
        }
        self.base_from_changes(path).await
    }

    async fn base_from_changes(&self, path: &str) -> Result<Option<i64>, Fault> {
        let mut catalog = self.view.catalog.lock().await;
        self.view.update(&mut catalog).await?;
        Ok(match catalog.entries.get(&key(path)) {
            None => Some(0),
            Some(e) => e.deleted.then_some(e.version),
        })
    }

    /// Where to leave the files to send. Nobody removes them from there but whoever left
    /// them: that way, none is lost if the app is closed halfway.
    pub fn outbox(&self) -> PathBuf {
        self.dir.join(OUT)
    }

    /// Sends a file of the outbox. It only replaces version `over`: if there is something
    /// else with that name, it gets a number. `mtime` in Unix milliseconds.
    pub async fn send(&self, name: &str, path: &str, mtime: i64, over: i64) -> anyhow::Result<Entry> {
        validate_path(path)?;
        let from = inside(OUT, name);
        validate_path(&from)?;
        self.send_now(&from, path, mtime, over).await.map_err(explain)
    }

    async fn send_now(&self, from: &str, path: &str, mtime: i64, over: i64) -> Result<Entry, Fault> {
        let stop = CancellationToken::new();
        let (folder, name, halt) = (self.folder.clone(), from.to_owned(), stop.clone());
        let (hash, found) = spawn_blocking(move || folder.hash(&name, &halt)).await.map_err(panicked)??;
        let mtime = if mtime > 0 { mtime.saturating_mul(1_000_000) } else { now() };
        let (_going, remote) = self.begin(path, true, found.size);
        let (mut n, mut path, first) = (1, path.to_owned(), path);
        let mut known = (over > 0).then_some(over);
        while n <= NAMES {
            let current = self.stat(&path).await?;
            if let Some(e) = current.filter(|e| !e.deleted && !e.is_dir && e.sha256 == hash) {
                return Ok(e); // it was already sent
            }
            let base = match known.take() {
                Some(base) => Some(base),
                None => self.base(&path).await?,
            };
            let Some(base) = base else {
                n += 1;
                path = numbered(first, n);
                continue;
            };
            let file = Cached { found: Found { path: path.clone(), is_dir: false, size: found.size, mtime }, hash: hash.clone(), cuts: None };
            match remote.upload(self.folder.clone(), from, base, &file, &stop).await {
                Err(e) if e.has_code(code::FOLDER_MISSING) => {
                    self.view.make_parents(&path).await?;
                    known = Some(base);
                    n += 1; // it can't go on forever
                }
                Err(e) if e.has_code(code::VERSION_CONFLICT) || e.has_code(code::PATH_COLLISION) => {
                    n += 1;
                    match self.base_from_changes(&path).await? {
                        Some(other) if other != base => known = Some(other),
                        _ => path = numbered(first, n),
                    }
                }
                result => return result,
            }
        }
        Err(anyhow!("there is no free name for that file").into())
    }

    pub async fn make_folder(&self, path: &str) -> anyhow::Result<()> {
        validate_path(path)?;
        let make = async {
            let Some(base) = self.base_from_changes(path).await? else {
                return Err(anyhow!("there is already something with that name").into());
            };
            self.view.make_parents(path).await?;
            self.put(base, path, true, DIR_HASH.into(), 0, 0).await
        };
        make.await.map_err(explain)
    }

    async fn put(&self, base: i64, path: &str, is_dir: bool, hash: String, size: i64, mtime: i64) -> Result<(), Fault> {
        let found = Found { path: path.to_owned(), is_dir, size, mtime: mtime.saturating_mul(1_000_000) };
        self.view.remote.put(base, &Cached { found, hash, cuts: None }).await.map(drop)
    }

    /// Something and all that is inside it, from the outside in.
    async fn walk(&self, path: &str) -> Result<Vec<Entry>, Fault> {
        let mut catalog = self.view.catalog.lock().await;
        self.view.update(&mut catalog).await?;
        let (at, within) = (key(path), format!("{}/", key(path)));
        let mut all: Vec<_> = catalog.entries.iter().filter(|(k, e)| !e.deleted && (**k == at || k.starts_with(&within))).map(|(_, e)| e.clone()).collect();
        drop(catalog);
        if all.is_empty() {
            return Err(anyhow!("that is no longer there").into());
        }
        all.sort_by_cached_key(|e| key(&e.path));
        for e in all.iter_mut().filter(|e| !e.is_dir) {
            // The catalog doesn't keep the hashes.
            *e = self.stat(&e.path).await?.filter(|now| !now.deleted).ok_or(Fault::Changing)?;
        }
        Ok(all)
    }

    /// Moves something to the trash, with everything inside.
    pub async fn remove(&self, path: &str) -> anyhow::Result<()> {
        let remove = async {
            let all = self.walk(path).await?;
            self.bury(&all).await
        };
        remove.await.map_err(explain)?;
        let (at, within) = (key(path), format!("{}/", key(path)));
        Ok(self.note(|index| index.retain(|k, _| *k != at && !k.starts_with(&within)))?)
    }

    async fn bury(&self, all: &[Entry]) -> Result<(), Fault> {
        for e in all.iter().rev() {
            self.view.remote.delete(e).await?;
        }
        Ok(())
    }

    /// Moves or renames something, with everything inside. The contents don't travel again.
    pub async fn rename(&self, from: &str, to: &str) -> anyhow::Result<()> {
        validate_path(to)?;
        if from == to {
            return Ok(());
        }
        if key(to).starts_with(&format!("{}/", key(from))) {
            bail!("a folder can't go inside itself");
        }
        if key(from) == key(to) {
            // Only the case changes, and both can't exist at once.
            let between = numbered(to, 2 + usize::try_from(now() % 100_000).unwrap_or(0));
            self.rename_now(from, &between).await.map_err(explain)?;
            return self.rename_now(&between, to).await.map_err(explain);
        }
        self.rename_now(from, to).await.map_err(explain)?;
        let (at, within) = (key(from), format!("{}/", key(from)));
        Ok(self.note(|index| {
            let moved: Vec<_> = index.keys().filter(|k| **k == at || k.starts_with(&within)).cloned().collect();
            for k in moved {
                if let Some(mut kept) = index.remove(&k) {
                    kept.path = format!("{to}{}", kept.path.get(from.len()..).unwrap_or_default());
                    kept.version = 0; // it's another history
                    index.insert(key(&kept.path), kept);
                }
            }
        })?)
    }

    async fn rename_now(&self, from: &str, to: &str) -> Result<(), Fault> {
        let all = self.walk(from).await?;
        if self.base_from_changes(to).await?.is_none() {
            return Err(anyhow!("there is already something with that name").into());
        }
        self.view.make_parents(to).await?;
        let cut = all.first().map_or(0, |e| e.path.len()); // `from` may have another case
        for e in &all {
            let path = format!("{to}{}", e.path.get(cut..).context("a name changed its length")?);
            let base = self.base_from_changes(&path).await?.ok_or(Fault::Changing)?;
            let hash = if e.is_dir { DIR_HASH.into() } else { e.sha256.clone() };
            self.put(base, &path, e.is_dir, hash, e.size, e.mtime).await?;
        }
        // Only now: if it's cut before this, there are two copies, never none.
        self.bury(&all).await
    }
}
