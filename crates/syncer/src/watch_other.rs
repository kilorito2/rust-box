//! Reports changes at any level of the folder.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use notify::{Config, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher as _};
use rustbox_api::{META_DIR, key};
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;

use crate::files::{Folder, inside};
use crate::root::Kind;
use crate::scan::ignored;

pub struct Watcher {
    /// Relative paths; "" if notifications were lost.
    pub events: mpsc::Receiver<String>,
    system: Arc<Mutex<RecommendedWatcher>>,
    dir: PathBuf,
    folder: Arc<Folder>,
}

impl Watcher {
    pub fn new(dir: &Path, folder: Arc<Folder>) -> io::Result<Watcher> {
        let dir = std::path::absolute(dir)?;
        let (send, events) = mpsc::channel(256);
        let root = dir.clone();
        let handler = move |event: notify::Result<Event>| {
            // Doesn't block: with the queue full there's already a pending cycle that will see it.
            let lost = || drop(send.try_send(String::new()));
            match event {
                Ok(e) if !e.need_rescan() => {
                    for p in &e.paths {
                        match p.strip_prefix(&root) {
                            Ok(p) => drop(send.try_send(p.to_string_lossy().into_owned())),
                            Err(_) => lost(),
                        }
                    }
                }
                _ => lost(),
            }
        };
        // Without the accesses: this program's own reads would never let it rest.
        let config = Config::default().with_event_kinds(EventKindMask::CORE).with_follow_symlinks(false);
        let system = RecommendedWatcher::new(handler, config).map_err(io::Error::other)?;
        Ok(Watcher { events, system: Arc::new(Mutex::new(system)), dir, folder })
    }

    /// Watches new folders: inotify isn't recursive.
    pub async fn refresh(&self) {
        let (system, dir, folder) = (self.system.clone(), self.dir.clone(), self.folder.clone());
        let work = move || {
            let mut system = system.lock().unwrap_or_else(PoisonError::into_inner);
            let have: HashSet<PathBuf> = system.watched_paths().unwrap_or_default().into_iter().map(|w| w.path).collect();
            let mut found = HashSet::new();
            let mut pending = vec![".".to_owned()];
            while let Some(p) = pending.pop() {
                let full = if p == "." { dir.clone() } else { dir.join(&p) };
                if !have.contains(&full) {
                    let _ = system.watch(&full, RecursiveMode::NonRecursive); // if the inotify limit runs out, the rescan remains
                }
                found.insert(full);
                for e in folder.root.read_dir(&p).unwrap_or_default() {
                    let Some(name) = e.name.to_str() else { continue };
                    let path = inside(&p, name);
                    if e.kind == Kind::Dir && key(&path) != META_DIR && !ignored(&path) {
                        pending.push(path);
                    }
                }
            }
            // The ones that were moved or deleted: something else may take their name.
            for gone in have.difference(&found) {
                let _ = system.unwatch(gone);
            }
        };
        let _ = spawn_blocking(work).await;
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
