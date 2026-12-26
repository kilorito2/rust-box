//! The part of a cycle that touches the folder and the state. Everything here blocks.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use rustbox_api::{Changes, Entry, key, valid_sha256, validate_path};
use rustbox_vault::Cutter;
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::brake::{Answer, Brake, Held, Loss};
use crate::decide::{Action, Base, DIR_HASH, Remote as Seen, decide};
use crate::fault::Fault;
use crate::files::{Folder, STATE_FILE, Staged, base_name, inside, now, parent};
use crate::os::is_missing;
use crate::parts::{Cut, Proof};
use crate::remote::{Cached, PARTS_ABOVE};
use crate::root::{Kind, stamp};
use crate::scan::{Found, Snapshot, ignored, scan};
use crate::state::{Record, State};
use crate::status::Shared;

/// From this size up, always ask whether the server already has it.
const LINK_ABOVE: i64 = 1 << 20;

/// How long new files are read before starting to send the first ones.
const READ_FOR: Duration = Duration::from_secs(5);
/// How many are read at once, at most.
const READERS: usize = 6;
/// Larger ones are read one at a time: several at once would only make the disk jump
/// between them.
const LARGE: i64 = 16 << 20;

/// How often every file is looked at, instead of trusting what its folder says.
const THOROUGH_EVERY: Duration = Duration::from_secs(5 * 60);
/// The same as a fraction of the time, for when there are many files.
const THOROUGH_SHARE: u32 = 50;

/// A replaced version larger than this isn't kept if the server has just shown that it has
/// it: with files of many gigabytes, each change would leave another copy behind.
const KEEP_UP_TO: i64 = if cfg!(test) { 20 << 20 } else { 128 << 20 };
/// How much is replaced before looking again at what the replaced versions take.
const TRIM_AFTER: i64 = 128 << 20;
const TRIM_AFTER_COUNT: i64 = 500;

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
    /// How much was replaced since the last time the limit was checked.
    replaced: i64,
    /// The last thorough walk and how long it took.
    thorough: Option<(Instant, Duration)>,
    /// How long the last quick one took.
    quick: Duration,
    quiet: Duration,
    /// `None` if nobody could answer.
    brake: Option<Brake>,
    /// Folders that this device doesn't keep, by key.
    skip: HashSet<String>,
    /// Those that still have to be taken out. While they are, nothing missing in them counts
    /// as deleted.
    leaving: HashSet<String>,
    /// Those of them with no files left the last time.
    empty: HashSet<String>,
    /// How much was left to take out the last time.
    left: (usize, usize),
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
    /// The version of the server that has the same content as the local file.
    synced: Option<i64>,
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

    /// How much content it moves.
    pub fn size(&self) -> i64 {
        match self.action {
            Action::Upload => self.local.as_ref().map_or(0, |l| l.found.size),
            _ => self.remote.as_ref().map_or(0, |r| r.size),
        }
    }

    /// The local file, and the version of the server that it is.
    pub fn old(&self) -> Option<(&Cached, Option<i64>)> {
        self.local.as_ref().map(|l| (l, self.synced))
    }

    pub fn base_version(&self) -> i64 {
        self.remote.as_ref().map_or(0, |r| r.version)
    }
}

/// What has to be done in a cycle.
pub struct Plan {
    pub tasks: Vec<Task>,
    pub again: bool,
    /// New files that weren't read yet.
    pub later: usize,
    /// How long walking the folder and comparing takes.
    pub took: Duration,
    /// None of it may be done until somebody answers.
    pub held: Option<Held>,
}

/// What to do after a page of changes.
pub struct Learned {
    pub changed: bool,
    pub cursor: i64,
    pub more: bool,
}

fn parent_key(key: &str) -> Option<&str> {
    key.rsplit_once('/').map(|(up, _)| up)
}

/// Which of those folders has that path inside, or is it.
fn within<'a>(key: &str, folders: &'a HashSet<String>) -> Option<&'a str> {
    if folders.is_empty() {
        return None;
    }
    std::iter::successors(Some(key), |k| parent_key(k)).find_map(|k| folders.get(k)).map(String::as_str)
}

fn hash_of(e: &Entry) -> &str {
    if e.is_dir { DIR_HASH } else { &e.sha256 }
}

/// Finds out the hash of a file.
fn read(folder: &Arc<Folder>, f: &Found, cutter: Option<&Cutter>, stop: &CancellationToken) -> Result<Cached, Fault> {
    let Some(cutter) = cutter.filter(|_| f.size > PARTS_ABOVE) else {
        let (hash, found) = folder.hash(&f.path, stop)?;
        return Ok(Cached { found, hash, cuts: None });
    };
    // It's likely to be sent: finding out how it's cut at the same time saves reading it again.
    let cut = Cut::new(folder.clone(), &f.path, cutter.clone(), stop)?;
    let now = folder.root.lstat(&f.path)?;
    let (hash, cuts) = cut.confirm()?;
    if (now.size, now.mtime) != (f.size, f.mtime) {
        return Err(Fault::Changing);
    }
    Ok(Cached { found: f.clone(), hash, cuts: Some(cuts) })
}

impl Core {
    pub fn new(mut state: State, folder: Arc<Folder>, quiet: Duration, brake: bool, skip: &[String], shared: Arc<Shared>) -> Result<Core, Fault> {
        let brake = if brake { Some(Brake::new(state.is_held()?)) } else { None };
        let (entries, known, hashes) = (HashMap::new(), HashSet::new(), HashMap::new());
        let (dirs, trashed) = (HashMap::new(), HashMap::new());
        // The first replacement checks the limit.
        let replaced = TRIM_AFTER;
        let (thorough, quick) = (None, Duration::ZERO);
        let mut skip: HashSet<String> = skip.iter().map(|p| key(p)).collect();
        let all = skip.clone();
        skip.retain(|k| parent_key(k).is_none_or(|up| within(up, &all).is_none())); // the outer one is enough
        let (leaving, empty) = (state.use_skipped(skip.clone())?, HashSet::new());
        let left = (usize::MAX, 0);
        Ok(Core {
            state,
            entries,
            known,
            cursor: 0,
            hashes,
            dirs,
            trashed,
            replaced,
            thorough,
            quick,
            quiet,
            brake,
            skip,
            leaving,
            empty,
            left,
            shared,
            folder,
        })
    }

    pub fn cursor(&self) -> i64 {
        self.cursor
    }

    #[cfg(test)]
    pub fn leaving(&self) -> &HashSet<String> {
        &self.leaving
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

    /// Whether the file had that size and time when it was last read.
    fn had(&self, key: &str, seen: (i64, i64)) -> bool {
        self.state.files.get(key).is_some_and(|r| r.base.hash != DIR_HASH && (r.size, r.mtime) == seen)
            || self.hashes.get(key).is_some_and(|c| (c.found.size, c.found.mtime) == seen)
    }

    /// Walks the folder. Most times it trusts what the folders say about files that didn't
    /// change, which is a lot quicker; now and then it looks at every one.
    fn walk(&mut self) -> Result<Snapshot, Fault> {
        let began = Instant::now();
        let quick = self.thorough.is_some_and(|(at, took)| at.elapsed() < THOROUGH_EVERY.max(THOROUGH_SHARE * took));
        let snap = scan(&self.folder.root, &|key, seen| quick && self.had(key, seen)).context("read the folder")?;
        if !quick {
            self.thorough = Some((Instant::now(), began.elapsed()));
        }
        Ok(snap)
    }

    /// Whether nothing has to be done about a file or folder, not even writing it down.
    fn settled(&self, key: &str, f: &Found) -> bool {
        self.state.files.get(key).zip(self.entries.get(key)).is_some_and(|(r, e)| {
            let same_file = (f.is_dir, f.mtime) == (r.base.hash == DIR_HASH, r.mtime) && (f.is_dir || f.size == r.size) && f.path == r.path;
            same_file && !e.deleted && e.version == r.base.version && hash_of(e) == r.base.hash
        })
    }

    /// The folders that have nothing left to take out stop being special: whatever is put in
    /// them from now on is synced like the rest. Tells whether it's worth going on right
    /// away: something that can't be taken out waits like any other problem.
    fn finish_leaving(&mut self, snap: &Snapshot) -> Result<bool, Fault> {
        if self.leaving.is_empty() {
            return Ok(false);
        }
        let here = snap.files.iter().filter(|(_, f)| !f.is_dir).filter_map(|(key, _)| within(key, &self.leaving));
        let noted = self.state.files.iter().filter(|(_, r)| r.base.hash != DIR_HASH).filter_map(|(key, _)| within(key, &self.leaving));
        let (here, noted): (Vec<&str>, Vec<&str>) = (here.collect(), noted.collect());
        let left = (here.len(), noted.len());
        let busy: HashSet<&str> = here.into_iter().chain(noted).collect();
        let empty: HashSet<String> = self.leaving.iter().filter(|key| !busy.contains(key.as_str())).cloned().collect();
        // Once without files, it takes another turn to remove the folders.
        for key in empty.intersection(&self.empty) {
            self.state.set_skipped(key)?;
            self.leaving.remove(key);
        }
        let moves = left != self.left || empty != self.empty;
        (self.empty, self.left) = (empty, left);
        Ok(moves && !self.leaving.is_empty())
    }

    /// What a folder that this device doesn't keep changes about what has to be done.
    fn skipping(&self, key: &str, action: Action, local: Option<&Cached>, record: Option<&Record>, entry: Option<&Entry>) -> Action {
        let was_dir = record.is_some_and(|r| r.base.hash == DIR_HASH);
        if within(key, &self.leaving).is_some() {
            return match (local, action) {
                (None, _) if record.is_some() => Action::Forget,
                (None, _) => Action::None,
                // The server has it, or a later one.
                (Some(_), Action::None | Action::Adopt | Action::Download) if entry.is_some() => Action::Evict,
                _ => action, // first it has to be sent
            };
        }
        if action != Action::DeleteRemote || !was_dir {
            return action;
        }
        if within(key, &self.skip).is_some() {
            return Action::Forget; // the others may have more inside than what was here
        }
        // It comes back, because inside it there is something that wasn't here to be deleted.
        let inside = format!("{key}/");
        let holds = self.skip.iter().any(|k| k.starts_with(&inside) && self.entries.get(k).is_some_and(|e| !e.deleted));
        if holds { Action::Download } else { action }
    }

    /// Reads the files that are new or changed, several at once, for a while. Returns what
    /// couldn't be read.
    fn read_new(&mut self, snap: &Snapshot, now: i64, cutter: Option<&Cutter>, stop: &CancellationToken) -> HashMap<String, Fault> {
        let is_new = |key: &str, f: &Found| !f.is_dir && !self.had(key, (f.size, f.mtime)) && !f.settling(now, self.quiet) && !snap.is_blocked(key);
        let mut new: Vec<(&String, &Found)> = snap.files.iter().filter(|(key, f)| is_new(key, f)).collect();
        new.sort_by(|a, b| a.1.path.cmp(&b.1.path));
        let (next, large, done, began) = (AtomicUsize::new(0), Mutex::new(()), Mutex::new(Vec::new()), Instant::now());
        let folder = &self.folder;
        let work = || {
            while !stop.is_cancelled() && (began.elapsed() < READ_FOR || next.load(Ordering::Relaxed) == 0) {
                let Some((key, f)) = new.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                let _turn = (f.size > LARGE).then(|| large.lock().unwrap_or_else(PoisonError::into_inner));
                let result = read(folder, f, cutter, stop);
                done.lock().unwrap_or_else(PoisonError::into_inner).push(((*key).clone(), result));
            }
        };
        let readers = thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, READERS).min(new.len());
        if readers > 1 {
            thread::scope(|s| (0..readers).for_each(|_| drop(s.spawn(work))));
        } else {
            work();
        }
        let mut failed = HashMap::new();
        for (key, result) in done.into_inner().unwrap_or_else(PoisonError::into_inner) {
            match result {
                Ok(c) => drop(self.hashes.insert(key, c)),
                Err(e) => drop(failed.insert(key, e)),
            }
        }
        failed
    }

    /// Walks the folder and compares it with the server. `cutter` is how the files to send
    /// are cut, if it's already known.
    pub fn plan(&mut self, cutter: Option<&Cutter>, stop: &CancellationToken) -> Result<Plan, Fault> {
        // If the folder vanished (unplugged disk) those aren't deletions.
        if let Err(err) = self.folder.root.lstat(STATE_FILE) {
            tracing::warn!(%err, "the synced folder is missing");
            return Err(Fault::Fatal(Error::FolderMissing));
        }
        let (start, began) = (Instant::now(), Instant::now());
        let mut snap = self.walk()?;
        let walked = began.elapsed();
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
        let now = now();
        let mut failed = self.read_new(&snap, now, cutter, stop);
        let began = Instant::now();
        // With many files, almost all of them are just as they were.
        let leaving = self.finish_leaving(&snap)?;
        let stays = |key: &str, f: &Found| self.settled(key, f) && within(key, &self.leaving).is_none();
        let here = snap.files.iter().filter(|(key, f)| !stays(key, f)).map(|(key, _)| key);
        let gone = self.state.files.keys().filter(|key| !snap.files.contains_key(*key));
        let there = self.entries.iter().filter(|(key, e)| !e.deleted && !snap.files.contains_key(*key) && !self.state.files.contains_key(*key));
        let there = there.filter(|(key, _)| within(key, &self.skip).is_none());
        let keys: Vec<String> = here.chain(gone).chain(there.map(|(key, _)| key)).cloned().collect();

        let (mut tasks, mut again, mut later, mut restless) = (Vec::new(), leaving, 0, false);
        for key in keys {
            if stop.is_cancelled() {
                return Err(Fault::Canceled);
            }
            if snap.is_blocked(&key) {
                continue;
            }
            let mut local = None;
            if let Some(f) = snap.files.remove(&key) {
                match self.identify(&key, &f, failed.remove(&key)) {
                    Ok(Some(c)) => local = Some(c),
                    Ok(None) => {
                        again = true;
                        let settling = f.settling(now, self.quiet);
                        later += usize::from(!settling);
                        restless |= settling;
                        continue;
                    }
                    Err(Fault::Canceled) => return Err(Fault::Canceled),
                    Err(e) if matches!(e, Fault::Changing) || e.is_missing_file() => {
                        (again, restless) = (true, true); // or it was deleted during the walk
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
            if !self.skip.is_empty() {
                action = self.skipping(&key, action, local.as_ref(), record, entry);
            }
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
                let path = path.cloned().unwrap_or_default();
                let synced = record.filter(|r| local.as_ref().is_some_and(|l| l.hash == r.base.hash)).map(|r| r.base.version);
                tasks.push(Task { action, path, local, remote: entry.cloned(), synced, key });
            }
        }
        let held = self.weigh(&mut tasks, &mut again, later, restless)?;
        // When deleting, what's inside goes before the folder.
        let backwards = |t: &Task| matches!(t.action, Action::DeleteRemote | Action::TrashLocal | Action::Evict);
        tasks.sort_by(|a, b| {
            let keys = if backwards(a) { Reverse(&a.key).cmp(&Reverse(&b.key)) } else { a.key.cmp(&b.key) };
            a.action.cmp(&b.action).then(keys)
        });
        // A thorough walk is an exception, and shouldn't make the next one wait.
        if self.thorough.is_none_or(|(at, _)| at < start) {
            self.quick = walked + began.elapsed();
        }
        Ok(Plan { tasks, again, later, took: self.quick, held })
    }

    /// Looks at how much the other devices would lose, and stops if it's too much.
    fn weigh(&mut self, tasks: &mut Vec<Task>, again: &mut bool, later: usize, restless: bool) -> Result<Option<Held>, Fault> {
        // It has to be about everything, not only about what was read so far.
        let answer = if later == 0 { self.shared.take_answer() } else { None };
        let Some(brake) = &mut self.brake else { return Ok(None) };
        let was_stopped = brake.stopped;
        if let Some(answer) = answer.filter(|_| was_stopped) {
            brake.answer(answer);
            if answer == Answer::Undo {
                self.state.set_held(false)?;
                self.undo(tasks)?;
                tasks.clear();
                *again = true;
                return Ok(None);
            }
        }
        let overwrites = |t: &Task| {
            t.action == Action::Upload && t.remote.as_ref().is_some_and(|r| !r.deleted && !r.is_dir && t.local.as_ref().is_some_and(|l| l.hash != r.sha256))
        };
        let deletes = |t: &Task| t.action == Action::DeleteRemote && t.remote.as_ref().is_some_and(|r| !r.is_dir);
        // What was moved is still here under another name.
        let mut here: HashSet<&str> = HashSet::new();
        if tasks.iter().any(deletes) {
            let deleted: HashSet<&str> = tasks.iter().filter(|t| deletes(t)).map(|t| t.key.as_str()).collect();
            here.extend(self.state.files.iter().filter(|(key, _)| !deleted.contains(key.as_str())).map(|(_, r)| r.base.hash.as_str()));
            here.extend(self.hashes.values().map(|c| c.hash.as_str()));
        }
        let lost = |t: &Task| overwrites(t) || (deletes(t) && t.remote.as_ref().is_some_and(|r| !here.contains(r.sha256.as_str())));
        let losses: Vec<Loss> =
            tasks.iter().filter(|t| lost(t)).map(|t| Loss { key: &t.key, path: &t.path, deleted: t.action == Action::DeleteRemote }).collect();
        if brake.waits(&losses, later > 0, restless, Instant::now()) {
            // Among what wasn't read yet there may be what seems to be missing: until that's
            // known, nothing is taken away from the others.
            drop(losses);
            tasks.retain(|t| !overwrites(t) && t.action != Action::DeleteRemote);
            *again = true;
            return Ok(None);
        }
        let total = self.state.files.values().filter(|r| r.base.hash != DIR_HASH).count();
        let held = brake.check(&losses, total, self.cursor, Instant::now());
        if brake.stopped != was_stopped {
            self.state.set_held(brake.stopped)?;
        }
        if let Some(held) = held.as_ref().filter(|_| !was_stopped) {
            tracing::warn!(changed = held.changed, deleted = held.deleted, sent = held.sent, "too much changed at once: waiting for an answer");
        }
        Ok(held)
    }

    /// Leaves things as if what is here had never been changed: the next cycle brings the
    /// files back. The ones that were changed go to the trash.
    fn undo(&mut self, tasks: &[Task]) -> Result<(), Fault> {
        for t in tasks {
            let Some(remote) = t.remote.as_ref().filter(|r| !r.deleted) else { continue };
            match (&t.local, t.action) {
                (None, Action::DeleteRemote) => {}
                (Some(l), Action::Upload) if !l.found.is_dir && !remote.is_dir => drop(self.folder.to_trash(&l.found.path)?),
                _ => continue,
            }
            self.hashes.remove(&t.key);
            self.state.forget(&t.key)?;
        }
        Ok(())
    }

    /// Returns a file's hash, which was found out before if size and time haven't changed.
    /// `None` if it hasn't been read yet.
    fn identify(&self, key: &str, f: &Found, failed: Option<Fault>) -> Result<Option<Cached>, Fault> {
        if f.is_dir {
            return Ok(Some(Cached { found: f.clone(), hash: DIR_HASH.into(), cuts: None }));
        }
        if let Some(e) = failed {
            return Err(e);
        }
        if let Some(r) = self.state.files.get(key).filter(|r| r.base.hash != DIR_HASH && (r.size, r.mtime) == (f.size, f.mtime)) {
            return Ok(Some(Cached { found: f.clone(), hash: r.base.hash.clone(), cuts: None }));
        }
        let known = self.hashes.get(key).filter(|c| (c.found.size, c.found.mtime) == (f.size, f.mtime));
        Ok(known.map(|c| Cached { found: f.clone(), ..c.clone() }))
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
            Action::Evict => self.evict(t),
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
        let trashed = self.folder.to_trash(&t.path)?;
        let kept = self.set_aside(&t.path, trashed, &local.hash, false)?;
        match &kept {
            Some(copy) => tracing::warn!(path = t.path, copy, "edited while being deleted, keeping it"),
            None => tracing::info!(path = t.path, "deleted on another device, sent to the local trash"),
        }
        self.forget(&t.key)?;
        Ok(kept.is_some())
    }

    /// Takes out something that this device doesn't keep anymore.
    fn evict(&mut self, t: &Task) -> Result<bool, Fault> {
        let l = t.local()?;
        // First of all: if this was cut short, a missing file that was still on record would
        // be taken for a deletion.
        self.forget(&t.key)?;
        if l.found.is_dir {
            // If there is something else inside, it stays.
            return self.folder.remove_dir(&l.found.path).map(|_| false).map_err(Into::into);
        }
        self.hashes.insert(t.key.clone(), l.clone()); // if it's in use, it doesn't have to be read again
        let taken = self.folder.to_replaced(&l.found.path)?;
        self.hashes.remove(&t.key);
        let same = self.folder.root.lstat(&taken).is_ok_and(|m| (m.size, m.mtime) == (l.found.size, l.found.mtime));
        let kept = self.set_aside(&l.found.path, taken, &l.hash, same)?;
        match &kept {
            Some(copy) => tracing::warn!(path = t.path, copy, "edited while being taken out, keeping it"),
            None => tracing::info!(path = t.path, "not kept on this device anymore"),
        }
        self.trim(l, None);
        Ok(kept.is_some())
    }

    /// Decides about a file that was just taken out of `p`. If it no longer has the expected
    /// content, it was edited in the last moment: it becomes a conflict copy, and this
    /// returns its name. `sure` means that it's known to have it.
    fn set_aside(&mut self, p: &str, trashed: String, want: &str, sure: bool) -> Result<Option<String>, Fault> {
        // It can't be canceled: halfway, an edit would be left in the trash.
        if sure || self.folder.hash(&trashed, &CancellationToken::new()).is_ok_and(|(hash, _)| hash == want) {
            self.trashed.insert(want.to_owned(), trashed);
            return Ok(None);
        }
        self.folder.to_conflict(&trashed, p).map(Some)
    }

    /// Takes out of the way a file whose next version arrived.
    fn replace(&mut self, p: &str, want: &str, proof: Option<&Proof>) -> Result<Option<String>, Fault> {
        // While this is open, no program can start writing to it.
        let quiet = proof.and_then(|proof| {
            let file = self.folder.root.open_quiet(p).ok()?;
            (stamp(&file).ok()? == proof.stamp).then_some(file)
        });
        let replaced = self.folder.to_replaced(p)?;
        self.set_aside(p, replaced, want, quiet.is_some())
    }

    /// Lets go of a replaced version if it's too large to keep, and the oldest ones if they
    /// add up to too much.
    fn trim(&mut self, old: &Cached, proof: Option<&Proof>) {
        if old.found.size > KEEP_UP_TO
            && proof.is_some_and(|p| p.on_server)
            && let Some(replaced) = self.trashed.remove(&old.hash)
        {
            if let Err(err) = self.folder.root.remove(&replaced) {
                tracing::warn!(%err, "couldn't remove a replaced version");
            }
            return;
        }
        self.replaced += old.found.size.max(TRIM_AFTER / TRIM_AFTER_COUNT);
        if self.replaced >= TRIM_AFTER {
            self.replaced = 0;
            if let Err(err) = self.folder.trim_replaced() {
                tracing::warn!(%err, "couldn't limit the replaced versions");
            }
        }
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
    fn make_room(&mut self, t: &Task, proof: Option<&Proof>) -> Result<(String, bool), Fault> {
        let dst = self.local_path(&t.remote()?.path);
        let aside = match &t.local {
            None => self.folder.clear_way(&dst)?,
            Some(l) if l.found.is_dir => {
                self.dirs.remove(&t.key);
                if self.folder.remove_dir(&l.found.path)? { None } else { Some(self.folder.to_conflict(&l.found.path, &l.found.path)?) }
            }
            Some(l) if t.action == Action::Conflict => Some(self.folder.to_conflict(&l.found.path, &l.found.path)?),
            Some(l) if t.remote()?.is_dir => {
                let trashed = self.folder.to_trash(&l.found.path)?;
                self.set_aside(&l.found.path, trashed, &l.hash, false)?
            }
            Some(l) => self.replace(&l.found.path, &l.hash, proof)?,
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
        let (dst, aside) = self.make_room(t, None)?;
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
            entry.is_none_or(|e| e.deleted).then(|| (Cached { found, hash: DIR_HASH.into(), cuts: None }, entry.map_or(0, |e| e.version)))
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
        let (dst, aside) = self.make_room(t, staged.old.as_ref())?;
        match self.folder.place(staged, &dst) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(true), // another file showed up in between: compare again
            placed => placed?,
        }
        tracing::info!(path = dst, version = staged.base.version, "downloaded");
        self.synced(&t.key, Found { path: dst, ..staged.info.clone() }, staged.base.clone())?;
        if let Some(old) = t.local.as_ref().filter(|l| !aside && !l.found.is_dir) {
            self.trim(old, staged.old.as_ref());
        }
        Ok(aside)
    }
}
