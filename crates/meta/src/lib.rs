//! Keeps the server's metadata in SQLite. Every operation blocks: call it from
//! `spawn_blocking`.

use std::path::Path;
use std::time::Duration;

use rustbox_api::{Changes, Device, Entry, FileList, History, Status};
use time::OffsetDateTime;

/// What can go wrong; the HTTP layer tells the variants apart.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotFound,
    #[error("the file changed on the server")]
    VersionConflict,
    #[error("the path clashes with an existing file or folder")]
    PathCollision,
    #[error("the data belongs to a newer version of the program: update it")]
    NewerDatabase,
    /// The invitation doesn't exist, was used or has expired.
    #[error("that code was already used or has expired: create a new one")]
    BadInvite,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A write requested by a device. `base` is the version that device believed to be
/// current (0 = didn't exist).
#[derive(Clone, Debug, Default)]
pub struct Write {
    pub path: String,
    pub base: i64,
    pub is_dir: bool,
    pub sha256: String,
    pub size: i64,
    pub mtime: i64,
    pub client: String,
}

/// The file catalog. It can be used from several threads.
pub struct Store {}

#[allow(unused_variables)]
impl Store {
    /// Opens or creates the database, and upgrades it if it comes from an older version.
    pub fn open(path: &Path) -> Result<Store> {
        todo!()
    }
    /// Identifies this database; if it changes, clients discard their history.
    pub fn id(&self) -> &str {
        todo!()
    }
    /// The current version, which may be a tombstone.
    pub fn get(&self, path: &str) -> Result<Entry> {
        todo!()
    }
    /// A version from the history that still has its content.
    pub fn get_version(&self, path: &str, version: i64) -> Result<Entry> {
        todo!()
    }
    /// The history of a path, newest first.
    pub fn versions(&self, path: &str, limit: usize) -> Result<Vec<Entry>> {
        todo!()
    }
    /// Predicts whether `put` would accept the write.
    pub fn check_put(&self, w: &Write) -> Result<()> {
        todo!()
    }
    pub fn put(&self, w: &Write) -> Result<Entry> {
        todo!()
    }
    pub fn delete(&self, path: &str, base: i64, client: &str) -> Result<Entry> {
        todo!()
    }
    pub fn children(&self, folder: &str, limit: usize) -> Result<FileList> {
        todo!()
    }
    pub fn search(&self, text: &str, limit: usize) -> Result<FileList> {
        todo!()
    }
    pub fn trash(&self, limit: usize) -> Result<FileList> {
        todo!()
    }
    pub fn changes(&self, since: i64, limit: usize) -> Result<Changes> {
        todo!()
    }
    pub fn summary(&self, limit: usize) -> Result<Status> {
        todo!()
    }
    /// Changes per day and device since day `from`. `offset` (seconds) shifts the days
    /// to the asker's local time.
    pub fn history(&self, from: i64, offset: i64) -> Result<History> {
        todo!()
    }
    /// Forgets replaced versions and deletions older than `cutoff`.
    pub fn purge_older(&self, cutoff: OffsetDateTime) -> Result<i64> {
        todo!()
    }
    /// Permanently removes one deleted file, or all of them if `path` is "".
    pub fn empty_trash(&self, path: &str) -> Result<i64> {
        todo!()
    }
    /// Contents that are candidates for removal, following `after`.
    pub fn garbage(&self, after: &str, limit: usize) -> Result<Vec<String>> {
        todo!()
    }
    pub fn in_use(&self, sha: &str) -> Result<bool> {
        todo!()
    }
    pub fn collected(&self, sha: &str) -> Result<()> {
        todo!()
    }
    pub fn add_invite(&self, secret: &str, ttl: Duration) -> Result<()> {
        todo!()
    }
    /// Trades an invitation for a new device's key.
    pub fn redeem(&self, secret: &str, name: &str) -> Result<(Device, String)> {
        todo!()
    }
    /// Registers a device without an invitation: only for the server itself.
    pub fn add_device(&self, name: &str) -> Result<(Device, String)> {
        todo!()
    }
    pub fn authenticate(&self, token: &str) -> Result<Device> {
        todo!()
    }
    pub fn devices(&self) -> Result<Vec<Device>> {
        todo!()
    }
    pub fn remove_device(&self, id: i64) -> Result<()> {
        todo!()
    }
}
