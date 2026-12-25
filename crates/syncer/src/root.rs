//! File operations that can't leave the synced folder, not even through a link. Every
//! path is relative and uses "/".

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(not(windows))]
#[path = "root/other.rs"]
mod system;
#[cfg(windows)]
#[path = "root/windows.rs"]
mod system;

pub use system::{Root, stamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// Links and special files.
    Other,
}

/// What is known about a path, without following links.
#[derive(Clone, Copy, Debug)]
pub struct Meta {
    pub kind: Kind,
    pub size: i64,
    /// Unix nanoseconds.
    pub mtime: i64,
}

/// Something inside a folder.
#[derive(Debug)]
pub struct Entry {
    pub name: OsString,
    pub kind: Kind,
    /// One of the hidden links Windows leaves for compatibility. The ones a person
    /// creates don't have those attributes.
    pub system_link: bool,
    /// Size and time according to the folder, if it says. They may be out of date while a
    /// program has the file open, or if it has another name somewhere else.
    pub seen: Option<(i64, i64)>,
}

/// If it's the same, nobody wrote to the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    size: i64,
    mtime: i64,
    /// The last change of any kind, which programs don't usually set.
    changed: i128,
}

impl Root {
    /// Creates a folder and the ones that contain it. `private` keeps other users of the
    /// computer out, where the system works that way.
    pub fn mkdir_all(&self, p: &str, private: bool) -> io::Result<()> {
        match self.check_dir(p) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            done => return done,
        }
        if let Some((parent, _)) = p.rsplit_once('/') {
            self.mkdir_all(parent, private)?;
        }
        match self.mkdir(p, private) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => self.check_dir(p), // someone else just created it
            done => done,
        }
    }
}

/// The time as Go stores it in `state.db`, with all the precision of the disk.
pub fn unix_nanos(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i64,
        Err(e) => (e.duration().as_nanos() as i64).wrapping_neg(),
    }
}

/// `None` if the system can't represent it.
pub fn from_unix_millis(ms: i64) -> Option<SystemTime> {
    let d = Duration::from_millis(ms.unsigned_abs());
    if ms < 0 { UNIX_EPOCH.checked_sub(d) } else { UNIX_EPOCH.checked_add(d) }
}

#[cfg(test)]
#[path = "root/tests.rs"]
pub mod tests;
