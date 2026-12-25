//! The part of a cycle that touches the folder and the state. Everything here blocks.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use rustbox_api::{Changes, Entry, key, valid_sha256, validate_path};
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::decide::{Action, Base, DIR_HASH, Remote as Seen, decide};
use crate::fault::Fault;
use crate::files::{Folder, STATE_FILE, Staged, base_name, inside, now, parent};
use crate::os::is_missing;
use crate::remote::Cached;
use crate::root::Kind;
use crate::scan::{Found, ignored, scan};
use crate::state::{Record, State};
use crate::status::Shared;

/// From this size up, always ask whether the server already has it.
const LINK_ABOVE: i64 = 1 << 20;

pub struct Core {
    /// Closed before letting go of the folder.
    pub state: State,
    /// Last view of the server, by key.
    entries: HashMap<String, Entry>,
    /// Hashes the server ever had.
    known: HashSet<String>,
    cursor: i64,
    /// Hashes of files not synced yet.
    hashes: HashMap<String, Cached>,
    /// Folders that exist here: key → real name.
    dirs: HashMap<String, String>,
    /// Hash → where it ended up in the local trash.
    trashed: HashMap<String, String>,
    quiet: Duration,
    shared: Arc<Shared>,
    pub folder: Arc<Folder>,
}

/// Something to do with a path.
pub struct Task {
    pub key: String,
    pub action: Action,
    /// Local name if it exists, otherwise the remote one.
    pub path: String,
    local: Option<Cached>,
    remote: Option<Entry>,
}

impl Task {
    // `decide` only picks actions that have what they need.
    pub fn local(&self) -> Result<&Cached, Fault> {
        self.local.as_ref().ok_or_else(|| anyhow!("there is no local file").into())
    }

    pub fn remote(&self) -> Result<&Entry, Fault> {
        self.remote.as_ref().ok_or_else(|| anyhow!("there is no remote file").into())
    }

    /// Tells whether the task moves content over the network.
    pub fn transfers(&self) -> bool {
        match self.action {
            Action::Upload => self.local.as_ref().is_some_and(|l| !l.found.is_dir),
            Action::Download | Action::Conflict => self.remote.as_ref().is_some_and(|r| !r.is_dir),
            _ => false,
        }
    }

    pub fn base_version(&self) -> i64 {
        self.remote.as_ref().map_or(0, |r| r.version)
    }
}

/// What has to be done in a cycle.
pub struct Plan {
    pub tasks: Vec<Task>,
    pub again: bool,
    /// How long walking the folder took.
    pub took: Duration,
}

/// What to do after a page of changes.
pub struct Learned {
    pub changed: bool,
    pub cursor: i64,
    pub more: bool,
}

fn hash_of(e: &Entry) -> &str {
    if e.is_dir { DIR_HASH } else { &e.sha256 }
}

impl Core {
    pub fn new(state: State, folder: Arc<Folder>, quiet: Duration, shared: Arc<Shared>) -> Core {
        let (entries, known, hashes) = (HashMap::new(), HashSet::new(), HashMap::new());
        Core { state, entries, known, cursor: 0, hashes, dirs: HashMap::new(), trashed: HashMap::new(), quiet, shared, folder }
    }

    pub fn cursor(&self) -> i64 {
        self.cursor
    }

    /// Takes in a page of the server's changes.
    pub fn learn_page(&mut self, page: Changes) -> Result<Learned, Fault> {
        if page.server_id.is_empty() {
            return Err(anyhow!("the server didn't identify itself").into());
        }
        let other = self.state.use_server(&page.server_id)?;
        let changed = other || !page.changes.is_empty();
        // Another server, or the same one restored from an old copy: start from scratch.
        if self.cursor > 0 && (other || page.latest_seq < self.cursor) {
            tracing::warn!("the server's history changed, comparing everything again");
            self.cursor = 0;
            self.entries.clear();
            self.known.clear();
            return Ok(Learned { changed, cursor: 0, more: true });
        }
        if page.has_more && page.changes.is_empty() {
            return Err(anyhow!("the server sent an empty page").into());
        }
        for e in page.changes {
            if e.seq <= self.cursor {
                return Err(anyhow!("the server sent changes out of order").into());
            }
            self.cursor = e.seq;
            // The server isn't trusted: an invalid path never reaches the disk.
            if validate_path(&e.path).is_err() || (!e.is_dir && !valid_sha256(&e.sha256)) {
                tracing::warn!(path = e.path, "ignoring an invalid entry from the server");
            } else if !ignored(&e.path) {
                self.learn(e);
            }
        }
        Ok(Learned { changed, cursor: self.cursor, more: page.has_more })
    }

    pub fn learn(&mut self, e: Entry) {
        if !e.is_dir {
            self.known.insert(e.sha256.clone());
        }
        self.entries.insert(key(&e.path), e);
    }

    /// Walks the folder and compares it with the server.
    pub fn plan(&mut self, stop: &CancellationToken) -> Result<Plan, Fault> {
        // If the folder vanished (unplugged disk) those aren't deletions.
        if let Err(err) = self.folder.root.lstat(STATE_FILE) {
            tracing::warn!(%err, "the synced folder is missing");
            return Err(Fault::Fatal(Error::FolderMissing));
        }
        let began = Instant::now();
        let mut snap = scan(&self.folder.root).context("read the folder")?;
        let took = began.elapsed();
        self.shared.new_round();
        for (key, o) in &snap.blocked {
            let wanted = self.entries.get(key).is_some_and(|e| !e.deleted);
            let reason = if wanted && o.reason.is_empty() { "on this device, Windows uses that name for something else" } else { &o.reason };
            if !reason.is_empty() {
                self.shared.report(key, &o.path, &anyhow!("{reason}").into());
            }
        }
        self.dirs = snap.files.iter().filter(|(_, f)| f.is_dir).map(|(k, f)| (k.clone(), f.path.clone())).collect();
        self.hashes.retain(|k, _| snap.files.contains_key(k));
        let keys: HashSet<String> = snap.files.keys().chain(self.state.files.keys()).chain(self.entries.keys()).cloned().collect();

        let (mut tasks, mut again, now) = (Vec::new(), false, now());
        for key in keys {
            if stop.is_cancelled() {
                return Err(Fault::Canceled);
            }
            if snap.is_blocked(&key) {
                continue;
            }
            let mut local = None;
            if let Some(f) = snap.files.remove(&key) {
                match self.identify(&key, &f, now, stop) {
                    Ok(c) => local = Some(c),
                    Err(Fault::Canceled) => return Err(Fault::Canceled),
                    Err(e) if matches!(e, Fault::Changing) || e.is_missing_file() => {
                        again = true; // or it was deleted during the walk
                        continue;
                    }
                    Err(e) => {
                        self.shared.report(&key, &f.path, &e);
                        continue;
                    }
                }
            }
            let (record, entry) = (self.state.files.get(&key), self.entries.get(&key));
            let seen = entry.map(|e| Seen { version: e.version, hash: hash_of(e), deleted: e.deleted });
            let mut action = decide(local.as_ref().map(|l| l.hash.as_str()), record.map(|r| &r.base), seen);
            if let (Action::None, Some(l), Some(r)) = (action, &local, record) {
                let name = base_name(&l.found.path);
                if name != base_name(&r.path) && entry.is_none_or(|e| name != base_name(&e.path)) {
                    action = Action::Upload; // only the case of the name changed
                } else if l.found.path != r.path || l.found.mtime != r.mtime {
                    let (found, base) = (l.found.clone(), r.base.clone());
                    self.synced(&key, found, base)?;
                    continue;
                }
            }
            if action != Action::None {
                let path = local.as_ref().map(|l| &l.found.path).or(entry.map(|e| &e.path)).or(record.map(|r| &r.path));
                tasks.push(Task { action, path: path.cloned().unwrap_or_default(), local, remote: entry.cloned(), key });
            }
        }
        // When deleting, what's inside goes before the folder.
        let backwards = |t: &Task| matches!(t.action, Action::DeleteRemote | Action::TrashLocal);
        tasks.sort_by(|a, b| {
            let keys = if backwards(a) { Reverse(&a.key).cmp(&Reverse(&b.key)) } else { a.key.cmp(&b.key) };
            a.action.cmp(&b.action).then(keys)
        });
        Ok(Plan { tasks, again, took })
    }

    /// Returns a file's hash, without rereading it if size and time haven't changed.
    fn identify(&mut self, key: &str, f: &Found, now: i64, stop: &CancellationToken) -> Result<Cached, Fault> {
        if f.is_dir {
            return Ok(Cached { found: f.clone(), hash: DIR_HASH.into() });
        }
        if let Some(r) = self.state.files.get(key).filter(|r| r.base.hash != DIR_HASH && (r.size, r.mtime) == (f.size, f.mtime)) {
            return Ok(Cached { found: f.clone(), hash: r.base.hash.clone() });
        }
        if let Some(c) = self.hashes.get(key).filter(|c| (c.found.size, c.found.mtime) == (f.size, f.mtime)) {
            return Ok(Cached { found: f.clone(), hash: c.hash.clone() });
        }
        if f.settling(now, self.quiet) {
            return Err(Fault::Changing);
        }
        let (hash, found) = self.folder.hash(&f.path, stop)?;
        let c = Cached { found, hash };
        self.hashes.insert(key.to_owned(), c.clone());
        Ok(c)
    }

    fn synced(&mut self, key: &str, f: Found, base: Base) -> Result<(), Fault> {
        self.hashes.remove(key);
        Ok(self.state.set(key, Record { base, path: f.path, size: f.size, mtime: f.mtime })?)
    }

    /// Executes the tasks that don't need the server. `true` asks for another cycle.
    pub fn run(&mut self, t: &Task) -> Result<bool, Fault> {
        match t.action {
            Action::Forget => self.forget(&t.key).map(|()| false),
            Action::Adopt => self.adopt(t),
            Action::TrashLocal => self.trash_local(t),
            Action::Download | Action::Conflict => self.make_dir(t),
            Action::None | Action::DeleteRemote | Action::Upload => Err(anyhow!("unknown action: {:?}", t.action).into()),
        }
    }

    fn forget(&mut self, key: &str) -> Result<(), Fault> {
        Ok(self.state.forget(key)?)
    }

    /// Records that both ends already match. If another device changed the case of the
    /// name, it changes it here too.
    fn adopt(&mut self, t: &Task) -> Result<bool, Fault> {
        let (remote, mut f) = (t.remote()?, t.local()?.found.clone());
        let name = base_name(&remote.path);
        let renamed = base_name(&f.path) != name;
        if renamed {
            let to = inside(parent(&f.path), name);
            // Where case tells files apart, the name may be taken by another one that just
            // showed up, and renaming would overwrite it.
            if self.folder.twin(&f.path, &to)? {
                return Ok(true);
            }
            self.folder.rename(&f.path, &to)?;
            f.path = to;
        }
        let is_dir = f.is_dir;
        self.synced(&t.key, f, Base { version: remote.version, hash: hash_of(remote).into() })?;
        if renamed && is_dir { Err(Fault::Replan) } else { Ok(false) }
    }

    /// Some editors delete and recreate when saving: confirms that something is still
    /// gone before spreading it. Something of the other type with that name doesn't count:
    /// what was there is gone.
    pub fn still_gone(&self, t: &Task) -> Result<bool, Fault> {
        match self.folder.root.lstat(&t.path) {
            Ok(m) => Ok((m.kind == Kind::Dir) != t.remote()?.is_dir),
            Err(e) if is_missing(&e) => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    pub fn deleted(&mut self, t: &Task, e: Entry) -> Result<(), Fault> {
        self.learn(e);
        tracing::info!(path = t.path, "deleted here, sent to the server");
        self.forget(&t.key)
    }

    fn trash_local(&mut self, t: &Task) -> Result<bool, Fault> {
        let local = t.local()?;
        if local.found.is_dir {
            let gone = self.folder.remove_dir(&local.found.path)?;
            let prefix = format!("{}/", t.key);
            if !gone && self.state.files.keys().any(|k| k.starts_with(&prefix)) {
                return Ok(false); // something inside still has to go: retried later
            }
            // If something that's only here remains, forgetting the folder uploads it again with that.
            self.forget(&t.key)?;
            return Ok(!gone);
        }
        let kept = self.set_aside(&t.path, &local.hash)?;
        match &kept {
            Some(copy) => tracing::warn!(path = t.path, copy, "edited while being deleted, keeping it"),
            None => tracing::info!(path = t.path, "deleted on another device, sent to the local trash"),
        }
        self.forget(&t.key)?;
        Ok(kept.is_some())
    }

    /// Sends a file to the local trash. If it no longer has the expected content, it was
    /// just edited: it becomes a conflict copy instead of going to the trash, and this
    /// returns its name.
    fn set_aside(&mut self, p: &str, want: &str) -> Result<Option<String>, Fault> {
        let trashed = self.folder.to_trash(p)?;
        // It can't be canceled: halfway, an edit would be left in the trash.
        if self.folder.hash(&trashed, &CancellationToken::new()).is_ok_and(|(hash, _)| hash == want) {
            self.trashed.insert(want.to_owned(), trashed);
            return Ok(None);
        }
        self.folder.to_conflict(&trashed, p).map(Some)
    }

    /// Translates a server path to this device's: folders that already exist keep the
    /// case they have here.
    fn local_path(&self, p: &str) -> String {
        match p.rsplit_once('/') {
            None => p.to_owned(),
            Some((dir, name)) => match self.dirs.get(&key(dir)) {
                Some(have) => format!("{have}/{name}"),
                None => format!("{}/{name}", self.local_path(dir)),
            },
        }
    }

    /// Sets aside whatever takes the place of a path coming from the server and gets its
    /// parent folder ready. Returns the local path and whether a conflict copy was made.
    fn make_room(&mut self, t: &Task) -> Result<(String, bool), Fault> {
        let dst = self.local_path(&t.remote()?.path);
        let aside = match &t.local {
            None => self.folder.clear_way(&dst)?,
            Some(l) if l.found.is_dir => {
                self.dirs.remove(&t.key);
                if self.folder.remove_dir(&l.found.path)? { None } else { Some(self.folder.to_conflict(&l.found.path, &l.found.path)?) }
            }
            Some(l) if t.action == Action::Conflict => Some(self.folder.to_conflict(&l.found.path, &l.found.path)?),
            Some(l) => self.set_aside(&l.found.path, &l.hash)?,
        };
        if let Some(copy) = &aside {
            tracing::warn!(path = dst, copy, "conflict: keeping both versions");
        }
        self.mkdirs(parent(&dst))?;
        Ok((dst, aside.is_some()))
    }

    fn mkdirs(&mut self, dir: &str) -> Result<(), Fault> {
        if dir == "." {
            return Ok(());
        }
        self.folder.root.mkdir_all(dir, false)?;
        for d in std::iter::successors(Some(dir), |d| d.rsplit_once('/').map(|(up, _)| up)) {
            self.dirs.entry(key(d)).or_insert_with(|| d.to_owned());
        }
        Ok(())
    }

    fn make_dir(&mut self, t: &Task) -> Result<bool, Fault> {
        let (dst, aside) = self.make_room(t)?;
        self.mkdirs(&dst)?;
        let found = Found { path: dst, is_dir: true, ..Found::default() };
        self.synced(&t.key, found, Base { version: t.remote()?.version, hash: DIR_HASH.into() })?;
        Ok(aside)
    }

    /// The folders above `path` that the server doesn't have, from the outside in, and the
    /// version to write each one over.
    pub fn missing_parents(&self, path: &str) -> Vec<(Cached, i64)> {
        let folders = path.match_indices('/').map(|(i, _)| &path[..i]);
        let missing = folders.filter_map(|dir| {
            let entry = self.entries.get(&key(dir));
            let found = Found { path: dir.to_owned(), is_dir: true, ..Found::default() };
            entry.is_none_or(|e| e.deleted).then(|| (Cached { found, hash: DIR_HASH.into() }, entry.map_or(0, |e| e.version)))
        });
        missing.collect()
    }

    /// Tells whether it's worth asking if the server already has the content.
    pub fn try_link(&self, l: &Cached) -> bool {
        self.known.contains(&l.hash) || l.found.size >= LINK_ABOVE
    }

    pub fn in_trash(&self, hash: &str) -> Option<String> {
        self.trashed.get(hash).cloned()
    }

    pub fn uploaded(&mut self, t: &Task, e: Entry) -> Result<(), Fault> {
        let local = t.local()?;
        if hash_of(&e) != local.hash || e.version < 1 || key(&e.path) != t.key {
            return Err(anyhow!("the server confirmed different content").into());
        }
        tracing::info!(path = e.path, version = e.version, "uploaded");
        let base = Base { version: e.version, hash: local.hash.clone() };
        self.learn(e);
        self.synced(&t.key, local.found.clone(), base)
    }

    /// The file changed while it was being uploaded.
    pub fn changed(&mut self, t: &Task) {
        self.hashes.remove(&t.key);
    }

    /// Puts an already downloaded file where it belongs. On a conflict, the local one is
    /// kept under another name and uploads as a new file in the next cycle.
    pub fn place(&mut self, t: &Task, staged: &Staged) -> Result<bool, Fault> {
        let (dst, aside) = self.make_room(t)?;
        match self.folder.place(staged, &dst) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(true), // another file showed up in between: compare again
            placed => placed?,
        }
        tracing::info!(path = dst, version = staged.base.version, "downloaded");
        self.synced(&t.key, Found { path: dst, ..staged.info.clone() }, staged.base.clone())?;
        Ok(aside)
    }
}
