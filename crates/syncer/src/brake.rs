//! Stops when a large part of the folder is about to be deleted or overwritten on every
//! device at once: that is what ransomware does, and also a slip of the hand.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;

/// Fewer than this are never too many.
const FEW: usize = 40;
/// This many are always too many, even in a huge folder.
const MANY: usize = 2000;
/// Otherwise, one out of this many.
const SHARE: usize = 3;
/// Something that works slowly also counts: whatever happened in this time adds up.
const WINDOW: Duration = Duration::from_secs(10 * 60);
/// How long files that keep changing can put off the decision.
const PATIENCE: Duration = Duration::from_secs(30);
const EXAMPLES: usize = 8;

/// What is waiting for an answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Held {
    pub changed: usize,
    pub deleted: usize,
    /// How many were sent before noticing.
    pub sent: usize,
    /// Where the server's history was before the first one of those.
    pub before: i64,
    pub examples: Vec<String>,
}

/// What a person decides about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It was on purpose.
    Send,
    /// Bring back what the server has.
    Undo,
}

/// A file whose next version, or its deletion, is about to reach every device.
pub struct Loss<'a> {
    pub key: &'a str,
    pub path: &'a str,
    pub deleted: bool,
}

#[derive(Default)]
pub struct Brake {
    /// What was let through, by key.
    sent: HashMap<String, Instant>,
    before: i64,
    /// Since when it's waiting for files that keep changing.
    waiting: Option<Instant>,
    /// The person said that it's all right, until everything has been sent.
    allowed: bool,
    /// It stopped and nobody has answered yet.
    pub stopped: bool,
}

impl Brake {
    /// `stopped` tells whether it was when the program closed.
    pub fn new(stopped: bool) -> Brake {
        Brake { stopped, ..Brake::default() }
    }

    pub fn answer(&mut self, answer: Answer) {
        self.stopped = false;
        self.allowed = answer == Answer::Send;
        self.sent.clear();
    }

    /// Whether it's too soon to decide: what seems lost may be among the files that are
    /// left to read, if somebody moved them.
    pub fn waits(&mut self, losses: &[Loss], unread: bool, restless: bool, now: Instant) -> bool {
        if losses.len() < FEW || self.stopped || self.allowed || !(unread || restless) {
            self.waiting = None;
            return false;
        }
        unread || now.duration_since(*self.waiting.get_or_insert(now)) < PATIENCE
    }

    /// Decides whether to let some losses through, in a folder with `total` files. `cursor`
    /// is where the server's history is.
    pub fn check(&mut self, losses: &[Loss], total: usize, cursor: i64, now: Instant) -> Option<Held> {
        if losses.is_empty() {
            (self.stopped, self.allowed) = (false, false);
            return None;
        }
        if self.allowed {
            return None;
        }
        self.sent.retain(|_, at| now.duration_since(*at) < WINDOW);
        if self.sent.is_empty() {
            self.before = cursor;
        }
        let sent = self.sent.keys().filter(|key| losses.iter().all(|l| l.key != **key)).count();
        let count = sent + losses.len();
        if self.stopped || count >= MANY || (count >= FEW && count * SHARE >= total.max(count)) {
            self.stopped = true;
            let deleted = losses.iter().filter(|l| l.deleted).count();
            let mut examples: Vec<_> = losses.iter().map(|l| l.path.to_owned()).collect();
            examples.sort_unstable(); // always the same ones, however they were found
            examples.truncate(EXAMPLES);
            return Some(Held { changed: losses.len() - deleted, deleted, sent, before: self.before, examples });
        }
        self.sent.extend(losses.iter().map(|l| (l.key.to_owned(), now)));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(brake: &mut Brake, keys: std::ops::Range<usize>, total: usize, now: Instant) -> Option<Held> {
        let keys: Vec<String> = keys.map(|n| n.to_string()).collect();
        let losses: Vec<_> = keys.iter().map(|k| Loss { key: k, path: k, deleted: k.len() == 1 }).collect();
        brake.check(&losses, total, 7, now)
    }

    #[test]
    fn how_many_are_too_many() {
        let now = Instant::now();
        for (losses, total, stops) in [(39, 39, false), (40, 40, true), (40, 120, true), (40, 121, false), (1999, 9000, false), (2000, 100_000, true)] {
            assert_eq!(check(&mut Brake::default(), 0..losses, total, now).is_some(), stops, "{losses} of {total}");
        }
    }

    #[test]
    fn little_by_little_adds_up() {
        let (mut brake, now) = (Brake::default(), Instant::now());
        for i in 0..3 {
            assert_eq!(check(&mut brake, i * 10..i * 10 + 10, 120, now + i as u32 * Duration::from_secs(60)), None);
        }
        assert_eq!(check(&mut brake, 20..30, 120, now + Duration::from_secs(180)), None, "the same files again");
        let held = check(&mut brake, 25..40, 120, now + Duration::from_secs(200)).unwrap();
        assert_eq!((held.sent, held.changed, held.deleted, held.before, held.examples.len()), (25, 15, 0, 7, EXAMPLES));

        let mut brake = Brake::default();
        check(&mut brake, 0..30, 120, now);
        assert_eq!(check(&mut brake, 30..60, 120, now + WINDOW), None, "too long ago");
    }

    #[test]
    fn waits_for_what_is_unread() {
        let (mut brake, now) = (Brake::default(), Instant::now());
        let many: Vec<_> = (0..FEW).map(|_| Loss { key: "k", path: "k", deleted: true }).collect();
        assert!(!brake.waits(&many[1..], true, true, now), "a few don't have to wait");
        assert!(!brake.waits(&many, false, false, now));
        assert!(brake.waits(&many, false, true, now) && brake.waits(&many, false, true, now + PATIENCE / 2));
        assert!(!brake.waits(&many, false, true, now + PATIENCE), "a file that never rests can't keep it waiting");
        assert!(brake.waits(&many, true, false, now + 2 * PATIENCE), "reading always ends");
        brake.stopped = true;
        assert!(!brake.waits(&many, true, true, now));
    }

    #[test]
    fn answers() {
        let (mut brake, now) = (Brake::default(), Instant::now());
        assert_eq!(check(&mut brake, 0..50, 60, now).unwrap().deleted, 10);
        assert!(check(&mut brake, 0..5, 60, now).is_some(), "it doesn't let go on its own");
        brake.answer(Answer::Send);
        for _ in 0..2 {
            assert_eq!(check(&mut brake, 0..50, 60, now), None, "all of it goes");
        }
        assert_eq!(check(&mut brake, 0..0, 60, now), None);
        assert!(check(&mut brake, 0..50, 60, now).is_some(), "the permission was for that time only");
        assert_eq!(check(&mut brake, 0..0, 60, now), None, "whoever did it put it back");
        assert!(!brake.stopped);
    }
}
