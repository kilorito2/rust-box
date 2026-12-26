//! The loop that keeps the folder up to date.

use std::future::pending;
use std::time::Duration;

use rustbox_api::{META_DIR, key};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep_until};

use crate::fault::Fault;
use crate::scan::ignored;
use crate::watch::Watcher;
use crate::{Error, Phase, Syncer};

const DEBOUNCE: Duration = Duration::from_millis(300);
const PURGE_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_BACKOFF: Duration = Duration::from_secs(15);
/// Limits walking the folder to a fraction of the time: with a huge number of files,
/// frequent notifications must not hog the processor.
const SCAN_SHARE: u32 = 5;

impl Syncer {
    /// System notifications only bring the next cycle forward; correctness depends on the
    /// periodic rescan.
    pub(crate) async fn follow(&mut self) -> Result<(), Error> {
        let mut rescan = self.rescan;
        let (dir, folder) = (self.dir.clone(), self.folder.clone());
        let mut watcher = match spawn_blocking(move || Watcher::new(&dir, folder)).await {
            Ok(Ok(w)) => {
                w.refresh().await;
                Some(w)
            }
            failed => {
                let err = failed.map_or_else(|e| e.to_string(), |r| r.err().map(|e| e.to_string()).unwrap_or_default());
                tracing::warn!(err, "no change notifications: rescanning only");
                rescan = rescan.min(Duration::from_secs(5));
                None
            }
        };

        let mut next = Instant::now();
        let mut backoff = Duration::ZERO;
        let mut took = Duration::ZERO;
        let mut last_scan: Option<Instant> = None;
        let mut last_purge: Option<Instant> = None;
        let mut dirty = true; // there is something local to look at
        let mut held = false;
        loop {
            let event = async {
                match &mut watcher {
                    Some(w) => w.events.recv().await,
                    None => pending().await,
                }
            };
            tokio::select! {
                Some(p) = event => {
                    if !dirty && relevant(&p) {
                        dirty = true; // more notifications don't postpone the cycle
                        if backoff.is_zero() {
                            let rest = (SCAN_SHARE * took).saturating_sub(last_scan.map_or(Duration::MAX, |t| t.elapsed()));
                            next = Instant::now() + DEBOUNCE.max(rest);
                        }
                    }
                    continue;
                }
                () = self.shared.kick.notified() => {
                    dirty = true;
                    backoff = Duration::ZERO;
                }
                () = sleep_until(next) => {}
            }

            let (cycle, _guard) = self.start();
            let result = async {
                let changed = cycle.pull().await?;
                if !dirty && !changed && last_scan.is_some_and(|t| t.elapsed() < rescan.max(SCAN_SHARE * took)) {
                    return Ok(false);
                }
                dirty = false;
                let done = cycle.reconcile().await;
                last_scan = Some(Instant::now());
                if let Some(w) = &watcher {
                    w.refresh().await;
                }
                done.map(|r| {
                    (took, held) = (r.took, r.held);
                    r.again
                })
            };
            let again = match result.await {
                Ok(again) => again,
                Err(Fault::Fatal(e)) => {
                    self.shared.set(if matches!(e, Error::Unlinked) { Phase::Unlinked } else { Phase::Error }, e.to_string());
                    return Err(e);
                }
                Err(err) => {
                    dirty = true;
                    if backoff.is_zero() {
                        tracing::warn!(%err, "not syncing, will retry");
                    }
                    self.shared.set(if matches!(err, Fault::Unreachable(_)) { Phase::Offline } else { Phase::Error }, err.to_string());
                    backoff = (2 * backoff).clamp(Duration::from_secs(1), MAX_BACKOFF);
                    next = Instant::now() + backoff;
                    continue;
                }
            };
            if !backoff.is_zero() {
                tracing::info!("connection restored");
                backoff = Duration::ZERO;
            }
            if again {
                dirty = true;
                if held {
                    self.shared.set(Phase::Held, String::new());
                }
                next = Instant::now() + DEBOUNCE.min(self.poll).max(SCAN_SHARE * took);
                continue;
            }
            if !dirty {
                self.shared.set(if held { Phase::Held } else { Phase::Ok }, String::new());
            }
            if self.trash_days > 0 && last_purge.is_none_or(|t| t.elapsed() > PURGE_EVERY) {
                last_purge = Some(Instant::now());
                let (folder, days) = (self.folder.clone(), self.trash_days);
                if let Ok(Err(err)) = spawn_blocking(move || folder.purge_trash(days)).await {
                    tracing::warn!(%err, "couldn't clean the local trash");
                }
            }
            next = Instant::now() + self.poll;
        }
    }
}

fn relevant(p: &str) -> bool {
    // Empty means that notifications were lost: it could be anything.
    p.is_empty() || (key(p.split('/').next().unwrap_or(p)) != META_DIR && !ignored(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relevant_changes() {
        for p in ["", "a.txt", "a/b", "x/.rustbox"] {
            assert!(relevant(p), "{p}");
        }
        for p in [".rustbox", ".RustBox/state.db", "a.tmp", "x/~$a.docx"] {
            assert!(!relevant(p), "{p}");
        }
    }
}
