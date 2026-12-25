//! Makes sure that what was written survives a power cut, once for everybody who is
//! waiting. Flushing takes the disk about the same with one write pending as with twenty.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Takes turns to flush a file.
#[derive(Default)]
pub struct Flusher {
    state: Mutex<State>,
    turn: Condvar,
}

#[derive(Default)]
struct State {
    written: u64,
    flushed: u64,
    running: bool,
    /// After a failure the system may have dropped what it couldn't write, and flushing
    /// again would seem to work.
    failed: bool,
}

impl Flusher {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that something was just written. The number is for [`Flusher::wait`].
    pub fn wrote(&self) -> u64 {
        let mut s = self.state();
        s.written += 1;
        s.written
    }

    /// The number of the last write.
    pub fn last(&self) -> u64 {
        self.state().written
    }

    /// Returns once everything up to that write is safe. Whoever finds nobody flushing
    /// does it, for all those that wrote before.
    pub fn wait(&self, write: u64, flush: impl Fn() -> io::Result<()>) -> io::Result<()> {
        let mut s = self.state();
        loop {
            if s.flushed >= write {
                return Ok(());
            }
            if s.failed {
                return Err(io::Error::other("the disk failed to keep an earlier write"));
            }
            if s.running {
                s = self.turn.wait(s).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            s.running = true;
            let upto = s.written;
            drop(s);
            let done = flush();
            s = self.state();
            s.running = false;
            match &done {
                Ok(()) => s.flushed = s.flushed.max(upto),
                Err(_) => s.failed = true,
            }
            self.turn.notify_all();
            done?;
        }
    }
}

/// The log of a SQLite database in WAL mode with `synchronous=NORMAL`: SQLite writes each
/// commit to it without waiting for the disk, and this waits. The result is the same as
/// with `synchronous=FULL`, but several commits can share the wait.
pub struct Wal {
    path: PathBuf,
    file: Mutex<Option<File>>,
    flusher: Flusher,
}

impl Wal {
    /// `db` is the path of the database.
    pub fn new(db: &Path) -> Wal {
        let mut path = db.as_os_str().to_owned();
        path.push("-wal");
        Wal { path: path.into(), file: Mutex::new(None), flusher: Flusher::default() }
    }

    /// To be called after a commit and before letting go of the connection.
    pub fn wrote(&self) -> u64 {
        self.flusher.wrote()
    }

    pub fn last(&self) -> u64 {
        self.flusher.last()
    }

    /// Returns once that commit, and those before it, are safe.
    pub fn wait(&self, commit: u64) -> io::Result<()> {
        self.flusher.wait(commit, || {
            let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
            // SQLite creates it with the first commit, and it stays until the database is closed.
            let file = match &mut *file {
                Some(file) => file,
                none => none.insert(OpenOptions::new().write(true).open(&self.path)?),
            };
            file.sync_all()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::*;

    #[test]
    fn shares_the_wait() {
        let (flusher, data, disk, flushes) = (Flusher::default(), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
        thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    for _ in 0..20 {
                        let mine = data.fetch_add(1, Ordering::SeqCst) + 1;
                        let write = flusher.wrote();
                        let flush = || {
                            let now = data.load(Ordering::SeqCst);
                            thread::sleep(Duration::from_millis(1));
                            disk.fetch_max(now, Ordering::SeqCst);
                            flushes.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        };
                        flusher.wait(write, flush).unwrap();
                        assert!(disk.load(Ordering::SeqCst) >= mine, "it returned before being safe");
                    }
                });
            }
        });
        assert!(flushes.load(Ordering::SeqCst) < 320, "nobody shared");
    }

    #[test]
    fn a_failure_isnt_forgotten() {
        let flusher = Flusher::default();
        let first = flusher.wrote();
        flusher.wait(first, || Ok(())).unwrap();
        let second = flusher.wrote();
        assert!(flusher.wait(second, || Err(io::Error::other("no"))).is_err());
        assert!(flusher.wait(second, || Ok(())).is_err(), "it could have been lost");
        assert!(flusher.wait(first, || Ok(())).is_ok());
    }
}
