//! Keeps a local folder identical to the server's.

mod brake;
mod core;
mod decide;
mod fault;
mod files;
mod os;
mod parts;
mod pocket;
mod remote;
mod root;
mod run;
mod scan;
mod state;
mod status;
mod sync;
#[cfg(test)]
mod tests;
mod view;
#[cfg_attr(not(windows), path = "watch_other.rs")]
mod watch;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::anyhow;
use rustbox_api::valid_client_name;
use rustbox_link::Client;
use rustbox_vault::{Key, Vault};
use serde::Serialize;
use time::OffsetDateTime;
use tokio::sync::oneshot;
use tokio::task::spawn_blocking;
use tokio_util::sync::{CancellationToken, DropGuard};

pub use crate::brake::{Answer, Held};
use crate::core::Core;
use crate::fault::Fault;
use crate::files::{Folder, STATE_FILE};
pub use crate::pocket::{Kept, Pocket, Transfer};
use crate::remote::Remote;
use crate::state::State;
use crate::status::Shared;
use crate::sync::Cycle;
pub use crate::view::{OFFLINE, View};

/// The client options.
pub struct Config {
    /// Folder to sync.
    pub dir: PathBuf,
    pub client: Client,
    pub token: String,
    /// Name of this device.
    pub name: String,
    /// The key of the files, if they are encrypted end to end.
    pub vault: Option<Key>,
    /// The server is this same computer.
    pub nearby: bool,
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
    /// Asks before sending the deletion or the change of a large part of the folder. It
    /// needs somebody who can answer, with [`Handle::answer`].
    pub brake: bool,
    /// Folders that aren't brought to this device. What is put in them here is still sent.
    pub skip: Vec<String>,
}

impl Config {
    /// The usual options.
    pub fn new(dir: PathBuf, client: Client, token: String, name: String) -> Config {
        let (poll, rescan, quiet) = (Duration::from_secs(2), Duration::from_secs(30), Duration::from_millis(500));
        Config { dir, client, token, name, vault: None, nearby: false, must_exist: false, poll, rescan, quiet, trash_days: 0, brake: false, skip: Vec::new() }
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
    /// Too much changed at once: nothing is sent until somebody says what to do.
    Held,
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
    /// With [`Phase::Held`], what it's about.
    pub held: Option<Held>,
    /// Last time everything was up to date.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_ok: Option<OffsetDateTime>,
}

/// Follows and nudges a [`Syncer`] from anywhere.
#[derive(Clone)]
pub struct Handle {
    shared: Arc<Shared>,
}

impl Handle {
    pub fn status(&self) -> Status {
        self.shared.status()
    }

    /// Says what to do with what is being held.
    pub fn answer(&self, answer: Answer) {
        self.shared.answer(answer);
    }

    /// Asks for a full cycle as soon as possible.
    pub fn kick(&self) {
        self.shared.kick.notify_one();
    }
}

/// Syncs a folder.
pub struct Syncer {
    dir: PathBuf,
    poll: Duration,
    rescan: Duration,
    trash_days: u32,
    core: Arc<Mutex<Core>>,
    folder: Arc<Folder>,
    remote: Remote,
    shared: Arc<Shared>,
    /// Resolves when nothing uses the folder anymore.
    gone: oneshot::Receiver<()>,
}

impl Syncer {
    /// Opens the folder and its state. Fails with [`rustbox_lock::Error::Held`] among
    /// its causes if another client is using it.
    pub async fn open(cfg: Config) -> Result<Syncer, Error> {
        if !valid_client_name(&cfg.name) {
            return Err(anyhow!("invalid device name: {:?} (letters, numbers, space, dot and dashes; up to 40)", cfg.name).into());
        }
        if cfg.token.is_empty() {
            return Err(anyhow!("the connection to the server is missing").into());
        }
        spawn_blocking(move || Syncer::open_now(cfg)).await.map_err(|e| Error::Other(e.into()))?.map_err(Error::from)
    }

    fn open_now(cfg: Config) -> Result<Syncer, Fault> {
        let Config { dir, client, token, name, vault, nearby, must_exist, poll, rescan, quiet, trash_days, brake, skip } = cfg;
        let (folder, gone) = Folder::open(&dir, name, must_exist)?;
        let folder = Arc::new(folder);
        let state = State::open(&dir.join(STATE_FILE))?;
        folder.clean_temp();
        let shared = Arc::new(Shared::default());
        let core = Arc::new(Mutex::new(Core::new(state, folder.clone(), quiet, brake, &skip, shared.clone())?));
        let remote = Remote::new(client, token, vault.map(|key| Arc::new(Vault::new(key))), nearby);
        Ok(Syncer { dir, poll, rescan, trash_days, core, folder, remote, shared, gone })
    }

    pub fn handle(&self) -> Handle {
        Handle { shared: self.shared.clone() }
    }

    /// Prepares a cycle, which stops when the guard is dropped.
    fn start(&self) -> (Cycle, DropGuard) {
        let stop = CancellationToken::new();
        let guard = stop.clone().drop_guard();
        (Cycle { core: self.core.clone(), folder: self.folder.clone(), remote: self.remote.clone(), shared: self.shared.clone(), stop }, guard)
    }

    /// Does a full sync. `true` means there is work left that should be resumed right
    /// away. An error means the server isn't available or the folder couldn't be read;
    /// problems with a single file stay in the status and are retried in the next cycle.
    pub async fn cycle(&mut self) -> Result<bool, Error> {
        let (cycle, _guard) = self.start();
        cycle.pull().await?;
        Ok(cycle.reconcile().await?.again)
    }

    /// Syncs until `stop`. It returns an error if it can't go on: [`Error::FolderMissing`]
    /// or [`Error::Unlinked`].
    pub async fn run(&mut self, stop: CancellationToken) -> Result<(), Error> {
        stop.run_until_cancelled(self.follow()).await.unwrap_or(Ok(()))
    }

    /// Releases the folder: when it returns, another client can open it.
    pub async fn close(self) {
        let Syncer { core, folder, gone, .. } = self;
        let _ = spawn_blocking(move || drop((core, folder))).await; // closing the state writes to the disk
        let _ = gone.await; // whatever was cut short may still be finishing
    }
}
