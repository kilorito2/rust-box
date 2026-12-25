//! The whole program: it stores the configuration, runs the server and the syncing, and
//! serves the local panel.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustbox_syncer::Phase;

/// The panel's preferred port.
pub const DEFAULT_PANEL_PORT: u16 = 47610;

type Call<A, R> = Option<Box<dyn Fn(A) -> anyhow::Result<R> + Send + Sync>>;

/// The functions that depend on the operating system. Any of them may be missing: the
/// panel hides what isn't available. They may block.
#[derive(Default)]
pub struct Desktop {
    /// Opens a folder.
    pub open: Call<PathBuf, ()>,
    /// Lets the person choose a folder, starting at one; `None` if canceled.
    pub pick_folder: Call<PathBuf, Option<PathBuf>>,
    /// Free bytes on the disk of a folder.
    pub free_space: Call<PathBuf, u64>,
    /// Whether it starts with the system.
    pub autostart: Call<(), bool>,
    pub set_autostart: Call<bool, ()>,
    /// Whether the firewall is stopping the other devices.
    pub blocked: Call<(), bool>,
    /// Asks the person for permission to fix it.
    pub unblock: Call<(), ()>,
}

/// The startup options.
#[derive(Default)]
pub struct Options {
    /// Configuration folder.
    pub home: PathBuf,
    /// Panel address; empty = a free port starting at [`DEFAULT_PANEL_PORT`].
    pub panel: String,
    /// Own address where other devices are accepted; empty = all.
    pub lan_host: String,
    pub version: String,
    pub desktop: Desktop,
}

/// The running program. It has its own async runtime: call it from ordinary threads.
/// Dropping it stops everything and releases the data.
pub struct App {}

#[allow(unused_variables)]
impl App {
    /// Prepares the program. Fails with [`rustbox_lock::Error::Held`] among its causes if
    /// it's already open.
    pub fn new(options: Options) -> anyhow::Result<App> {
        todo!()
    }
    /// An address that opens the panel, valid only once.
    pub fn enter_url(&self) -> String {
        todo!()
    }
    /// Sums up the state in one phrase, for the tray icon. There is no phase when paused
    /// or not set up.
    pub fn summary(&self) -> (Option<Phase>, &'static str) {
        todo!()
    }
    pub fn paused(&self) -> bool {
        todo!()
    }
    pub fn set_paused(&self, on: bool) -> anyhow::Result<()> {
        todo!()
    }
    /// Opens the synced folder.
    pub fn open_folder(&self) -> anyhow::Result<()> {
        todo!()
    }
    /// Something that can ask the program to finish from any thread.
    pub fn quitter(&self) -> Arc<dyn Fn() + Send + Sync> {
        todo!()
    }
    /// Tells whether someone asked to finish.
    pub fn quitting(&self) -> bool {
        todo!()
    }
    /// Waits until someone asks to finish.
    pub fn wait(&self) {
        todo!()
    }
}

/// Talks to a program that is already open.
pub struct Remote {}

impl Remote {
    /// Looks for an open program with that configuration.
    #[allow(unused_variables)]
    pub fn find(home: &Path) -> anyhow::Result<Remote> {
        todo!()
    }
    pub fn enter_url(&self) -> anyhow::Result<String> {
        todo!()
    }
    pub fn quit(&self) -> anyhow::Result<()> {
        todo!()
    }
}

/// Where the configuration is stored.
pub fn default_home() -> anyhow::Result<PathBuf> {
    todo!()
}

/// Suggests a name for this device.
pub fn device_name() -> String {
    todo!()
}

/// Writes the log to `home/logs` and splits it at 5 MB: it never takes more than two
/// files. Clones share it.
#[derive(Clone)]
pub struct LogFile {}

impl LogFile {
    /// Opens this device's log. From then on, panics are also written to `crashes.log`:
    /// with no console they would be lost.
    #[allow(unused_variables)]
    pub fn open(home: &Path) -> io::Result<LogFile> {
        todo!()
    }
}

#[allow(unused_variables)]
impl io::Write for LogFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        todo!()
    }
    fn flush(&mut self) -> io::Result<()> {
        todo!()
    }
}
