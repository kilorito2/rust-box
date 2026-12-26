//! Gathers the progress so that others can follow it.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use time::OffsetDateTime;
use tokio::sync::Notify;

use crate::decide::Action;
use crate::fault::Fault;
use crate::{Answer, Held, Phase, Problem, Status};

const MAX_PROBLEMS: usize = 200;

/// What a [`crate::Handle`] shares with its syncer.
#[derive(Default)]
pub struct Shared {
    board: Mutex<Board>,
    pub kick: Notify,
    answer: Mutex<Option<Answer>>,
}

#[derive(Default)]
struct Board {
    now: Status,
    /// From this cycle, by key.
    problems: HashMap<String, Problem>,
    /// From the previous one, to avoid repeating warnings in the log.
    previous: HashMap<String, Problem>,
    /// Files are being read and sent little by little: the next cycle goes on with the count.
    unfinished: bool,
}

impl Shared {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leaves what a person decided about what is being held.
    pub fn answer(&self, answer: Answer) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
        self.kick.notify_one();
    }

    pub fn take_answer(&self) -> Option<Answer> {
        self.answer.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    pub fn set_held(&self, held: Option<Held>) {
        self.board().now.held = held;
    }

    pub fn new_round(&self) {
        let mut b = self.board();
        b.previous = std::mem::take(&mut b.problems);
    }

    /// Records a problem and says whether it's new.
    fn problem(&self, key: &str, path: &str, reason: String) -> bool {
        let mut b = self.board();
        let problem = Problem { path: path.to_owned(), reason };
        let is_new = b.previous.get(key) != Some(&problem);
        b.problems.insert(key.to_owned(), problem);
        is_new
    }

    /// Puts a file that couldn't be synced in plain sight.
    pub fn report(&self, key: &str, path: &str, err: &Fault) {
        if self.problem(key, path, err.reason()) {
            tracing::warn!(path, %err, "couldn't sync, will retry");
        }
    }

    /// `later` is how many files are left for the next cycles.
    pub fn start(&self, actions: impl Iterator<Item = Action>, later: usize) {
        let mut b = self.board();
        let done = if b.unfinished { b.now.done } else { 0 };
        let total = done + actions.filter(|a| counts(*a)).count() + later;
        (b.now.total, b.now.done, b.now.current) = (total, done, String::new());
        b.unfinished = later > 0;
        if total > 0 && b.now.phase != Phase::Starting {
            b.now.phase = Phase::Syncing;
        }
    }

    pub fn working(&self, path: &str) {
        self.board().now.current = path.to_owned();
    }

    pub fn done(&self, action: Action) {
        if counts(action) {
            self.board().now.done += 1;
        }
    }

    pub fn finish(&self) {
        self.board().now.current.clear();
    }

    pub fn set(&self, phase: Phase, error: String) {
        let mut b = self.board();
        (b.now.phase, b.now.error) = (phase, error);
        if phase == Phase::Ok {
            b.now.last_ok = Some(OffsetDateTime::now_utc());
        }
    }

    pub fn status(&self) -> Status {
        let b = self.board();
        // During a cycle the problems from the previous one are still shown.
        let before = matches!(b.now.phase, Phase::Syncing | Phase::Starting).then_some(&b.previous);
        let all: BTreeMap<&String, &Problem> = before.into_iter().flatten().chain(&b.problems).collect();
        let mut problems: Vec<Problem> = all.into_values().cloned().collect();
        problems.sort_by(|a, b| a.path.cmp(&b.path));
        problems.truncate(MAX_PROBLEMS);
        Status { problems, ..b.now.clone() }
    }
}

/// Bookkeeping isn't work worth showing.
fn counts(a: Action) -> bool {
    !matches!(a, Action::Forget | Action::Adopt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds() {
        let s = Shared::default();
        assert_eq!(s.status(), Status::default());
        assert!(s.problem("a", "A", "x".into()));
        s.new_round();
        assert_eq!(s.status().problems.len(), 1, "still shown while syncing");
        assert!(!s.problem("a", "A", "x".into()), "already reported");
        assert!(s.problem("b", "B", "x".into()));
        s.start([Action::Forget, Action::Upload, Action::Download].into_iter(), 0);
        assert_eq!((s.status().phase, s.status().total), (Phase::Starting, 2));
        s.set(Phase::Ok, String::new());
        s.new_round();
        assert_eq!(s.status().problems, []);
        assert!(s.status().last_ok.is_some());
        s.start([Action::Upload].into_iter(), 3);
        s.working("c");
        s.done(Action::Upload);
        s.done(Action::Adopt);
        let now = s.status();
        assert_eq!((now.phase, now.done, now.current.as_str(), now.problems.len()), (Phase::Syncing, 1, "c", 2));
        assert_eq!(now.total, 4);
        s.start([Action::Upload, Action::Upload].into_iter(), 0);
        assert_eq!((s.status().total, s.status().done), (3, 1), "it goes on with the count");
        s.start([Action::Upload].into_iter(), 0);
        assert_eq!((s.status().total, s.status().done), (1, 0));
    }

    #[test]
    fn as_the_panel_reads_it() {
        let mut s = Status { phase: Phase::Offline, ..Status::default() };
        assert_eq!(
            serde_json::to_string(&s).unwrap(),
            r#"{"phase":"offline","total":0,"done":0,"current":"","problems":[],"error":"","held":null,"lastOk":null}"#
        );
        s.last_ok = Some(OffsetDateTime::UNIX_EPOCH);
        assert!(serde_json::to_string(&s).unwrap().contains(r#""lastOk":"1970-01-01T00:00:00Z""#));
    }
}
