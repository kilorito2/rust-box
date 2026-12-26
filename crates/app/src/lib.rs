//! The whole program: it stores the configuration, runs the server and the syncing, and
//! serves the local panel.

mod config;
mod core;
mod log;
mod panel;
mod remote;
mod share;
mod state;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Context;
use rustbox_lock::Lock;
use rustbox_syncer::Phase;
use tokio::runtime::{Builder, Runtime};

pub use crate::config::{default_home, device_name};
pub use crate::log::LogFile;
pub use crate::remote::Remote;

use crate::core::Core;
use crate::panel::Panel;

/// The panel's preferred port.
pub const DEFAULT_PANEL_PORT: u16 = 47610;

/// How long to wait at the end for calls to the system, such as a dialog left open.
const LAST_CALLS: Duration = Duration::from_secs(1);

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
    /// Replaces the program with a newer one that was just downloaded: it closes this one.
    pub update: Call<PathBuf, ()>,
    /// Where the newer versions are.
    pub versions: rustbox_update::Source,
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
pub struct App {
    core: Arc<Core>,
    panel: Arc<Panel>,
    serving: Option<panel::Serving>,
    runtime: Option<Runtime>,
    /// Released last, when nothing touches the data anymore.
    _lock: Lock,
}

impl App {
    /// Prepares the program. Fails with [`rustbox_lock::Error::Held`] among its causes if
    /// it's already open.
    pub fn new(options: Options) -> anyhow::Result<App> {
        let home = config::clean(&std::path::absolute(&options.home)?); // the configuration stores paths derived from this one
        log::private_dir(&home).with_context(|| format!("couldn't create {}", home.display()))?;
        let lock = rustbox_lock::acquire(&home.join("program.lock"))?;
        let _ = std::fs::remove_dir_all(home.join(core::UPDATE_DIR)); // what the last update left
        let core = Arc::new(Core::new(home, options.lan_host, options.version, options.desktop)?);
        let (panel, listener) = Panel::open(core.clone(), &options.panel)?;
        // It sits in the background all day: two threads are plenty.
        let runtime = Builder::new_multi_thread().worker_threads(2).thread_name("rust-box").enable_all().build()?;
        let serving = {
            let _inside = runtime.enter();
            core.start();
            panel.serve(listener)
        };
        // From here on, dropping it takes care of stopping what was started.
        let mut app = App { core, panel, serving: None, runtime: Some(runtime), _lock: lock };
        app.serving = Some(serving?);
        Ok(app)
    }

    /// An address that opens the panel, valid only once.
    pub fn enter_url(&self) -> String {
        self.panel.enter_url()
    }

    /// Sums up the state in one phrase, for the tray icon. There is no phase when paused
    /// or not set up.
    pub fn summary(&self) -> (Option<Phase>, &'static str) {
        self.core.summary()
    }

    pub fn paused(&self) -> bool {
        self.core.config().paused
    }

    pub fn set_paused(&self, on: bool) -> anyhow::Result<()> {
        self.core.set_paused(on)
    }

    /// Opens the synced folder.
    pub fn open_folder(&self) -> anyhow::Result<()> {
        self.core.open_folder("sync", "")
    }

    /// Something that can ask the program to finish from any thread.
    pub fn quitter(&self) -> Arc<dyn Fn() + Send + Sync> {
        let quit = self.core.quit.clone();
        Arc::new(move || quit.ask())
    }

    /// Tells whether someone asked to finish.
    pub fn quitting(&self) -> bool {
        *lock(&self.core.quit.asked)
    }

    /// Waits until someone asks to finish.
    pub fn wait(&self) {
        let asked = lock(&self.core.quit.asked);
        drop(self.core.quit.bell.wait_while(asked, |asked| !*asked));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.core.quit.ask();
        let Some(runtime) = self.runtime.take() else { return };
        let serving = self.serving.take();
        // Whoever was waiting for their turn to change the configuration never gets it.
        let turn = runtime.block_on(async {
            let turn = self.core.close().await;
            if let Some(serving) = serving {
                serving.close().await;
            }
            turn
        });
        runtime.shutdown_timeout(LAST_CALLS);
        drop(turn);
    }
}

/// The request to finish.
#[derive(Default)]
struct Quit {
    asked: Mutex<bool>,
    bell: Condvar,
}

impl Quit {
    fn ask(&self) {
        *lock(&self.asked) = true;
        self.bell.notify_all();
    }
}

/// A panic in one part doesn't take down the others.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
