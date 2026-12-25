//! Keeps a local folder identical to the server's.

use std::path::PathBuf;
use std::time::Duration;

use rustbox_link::Client;
use serde::Serialize;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

/// The client options.
pub struct Config {
    /// Folder to sync.
    pub dir: PathBuf,
    pub client: Client,
    pub token: String,
    /// Name of this device.
    pub name: String,
    /// Avoids creating the folder if it's missing: one that was already synced and isn't
    /// there may be an unplugged disk.
    pub must_exist: bool,
    /// How often to check the server.
    pub poll: Duration,
    /// How often to walk the folder even without notifications.
    pub rescan: Duration,
    /// Wait since the last change before uploading a file.
    pub quiet: Duration,
    /// Days to keep the local trash; 0 = forever.
    pub trash_days: u32,
}

impl Config {
    /// The usual options.
    pub fn new(dir: PathBuf, client: Client, token: String, name: String) -> Config {
        let (poll, rescan, quiet) = (Duration::from_secs(2), Duration::from_secs(30), Duration::from_millis(500));
        Config { dir, client, token, name, must_exist: false, poll, rescan, quiet, trash_days: 0 }
    }
}

/// What the interface explains differently.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the synced folder can't be found")]
    FolderMissing,
    /// The server no longer recognizes this device.
    #[error("this device was unlinked")]
    Unlinked,
    #[error("{0:#}")]
    Other(#[from] anyhow::Error),
}

/// The overall situation, for the interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// The first cycle hasn't finished yet.
    #[default]
    Starting,
    Syncing,
    /// Everything up to date.
    Ok,
    /// The server can't be reached.
    Offline,
    Unlinked,
    /// The folder can't be worked with.
    Error,
}

/// A file that couldn't be synced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub path: String,
    pub reason: String,
}

/// A snapshot of the progress.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub phase: Phase,
    /// Files in this cycle.
    pub total: usize,
    pub done: usize,
    /// One of those being transferred.
    pub current: String,
    pub problems: Vec<Problem>,
    pub error: String,
    /// Last time everything was up to date.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_ok: Option<OffsetDateTime>,
}

/// Follows and nudges a [`Syncer`] from anywhere.
#[derive(Clone)]
pub struct Handle {}

impl Handle {
    pub fn status(&self) -> Status {
        todo!()
    }
    /// Asks for a full cycle as soon as possible.
    pub fn kick(&self) {
        todo!()
    }
}

/// Syncs a folder.
pub struct Syncer {}

#[allow(unused_variables)]
impl Syncer {
    /// Opens the folder and its state. Fails with [`rustbox_lock::Error::Held`] among
    /// its causes if another client is using it.
    pub async fn open(cfg: Config) -> Result<Syncer, Error> {
        todo!()
    }
    pub fn handle(&self) -> Handle {
        todo!()
    }
    /// Does a full sync. `true` means there is work left that should be resumed right
    /// away.
    pub async fn cycle(&mut self) -> Result<bool, Error> {
        todo!()
    }
    /// Syncs until `stop`. It returns an error if it can't go on: [`Error::FolderMissing`]
    /// or [`Error::Unlinked`].
    pub async fn run(&mut self, stop: CancellationToken) -> Result<(), Error> {
        todo!()
    }
    /// Releases the folder: when it returns, another client can open it.
    pub async fn close(self) {
        todo!()
    }
}
