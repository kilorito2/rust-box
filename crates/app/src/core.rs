use std::convert::Infallible;
use std::future::{Future, pending, poll_fn};
use std::net::TcpListener;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};
use std::{fs, io};

use anyhow::{Context, anyhow, bail};
use rustbox_host::{Host, NeedsRecovery};
use rustbox_link::{Changed, Client, Paired};
use rustbox_syncer::{Answer, Error as SyncError, Handle, Phase, Syncer, View};
use rustbox_vault::Key;
use serde_json::Value;
use tokio::sync::{Notify, OwnedMutexGuard, OwnedRwLockReadGuard, RwLock};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument, error, info_span, warn};

use crate::config::{Config, Role, check_folder};
use crate::log::{LOGS_DIR, panic_text};
use crate::{DEFAULT_PANEL_PORT, Desktop, Quit, lock};

const RETRY_EVERY: Duration = Duration::from_secs(10);
const CLEAN_EVERY: Duration = Duration::from_secs(12 * 60 * 60);

const ALREADY_SET: &str = "this device is already set up";
const NOT_SET: &str = "this device isn't set up yet";
const BAD_NAME: &str = "the device name can have letters, numbers, spaces, dots and dashes, up to 40 characters";
const CLOSING: &str = "the program is closing";
const NOT_HERE: &str = "that is done from the device that stores the files";
/// The newer version, until it replaces this one.
pub const UPDATE_DIR: &str = "update";
const LOST_KEY: &str = "this account can't read the key of your files anymore: type the recovery key";

/// Everything except the panel. It doesn't own the runtime: tasks hold on to it.
pub struct Core {
    pub home: PathBuf,
    lan_host: String,
    pub version: String,
    pub desktop: Desktop,
    pub quit: Arc<Quit>,
    /// One configuration operation at a time.
    setup: Arc<tokio::sync::Mutex<()>>,
    /// Cuts what can wait too long for another device.
    closing: CancellationToken,
    config: Mutex<Config>,
    /// Held while the configuration is written; `true` once nothing else may be.
    saved: Mutex<bool>,
    run: Mutex<Option<Arc<Running>>>,
    /// The last answer about the firewall.
    pub firewall: Mutex<Option<(Instant, bool)>>,
    /// How much of a newer version is here, in hundredths, while it's on its way.
    pub updating: Mutex<Option<u8>>,
}

/// What depends on the configuration: it is rebuilt when that changes.
pub struct Running {
    stop: CancellationToken,
    tasks: TaskTracker,
    /// To talk to the server.
    pub client: Option<Client>,
    /// The same, if the files are encrypted end to end.
    pub view: Option<View>,
    wake: Notify,
    /// Reading it keeps the server from being closed meanwhile.
    pub host: Arc<RwLock<Option<Host>>>,
    pub now: Mutex<Now>,
    /// Avoids querying the server on every panel refresh.
    pub summary: Mutex<Option<(Instant, Option<Value>)>>,
}

/// How things are going right now.
#[derive(Default)]
pub struct Now {
    hosting: bool,
    pub sync: Option<Handle>,
    /// Why it isn't working.
    pub trouble: Option<Trouble>,
}

/// A failure, as the interface explains it.
#[derive(Clone)]
pub struct Trouble {
    pub phase: Phase,
    pub folder_missing: bool,
    /// The stored history, or the files that are encrypted end to end, can't be opened
    /// without the recovery key.
    pub needs_key: bool,
    pub text: String,
}

impl Trouble {
    fn new(text: String) -> Trouble {
        Trouble { phase: Phase::Error, folder_missing: false, needs_key: false, text }
    }
}

impl From<&SyncError> for Trouble {
    fn from(err: &SyncError) -> Trouble {
        let phase = if matches!(err, SyncError::Unlinked) { Phase::Unlinked } else { Phase::Error };
        Trouble { phase, folder_missing: matches!(err, SyncError::FolderMissing), needs_key: false, text: err.to_string() }
    }
}

impl Running {
    /// Brings forward whatever the syncing was waiting for.
    fn poke(&self) {
        self.wake.notify_one();
    }

    async fn rest(&self, time: Duration, wakes: bool) {
        tokio::select! {
            () = self.stop.cancelled() => {}
            () = tokio::time::sleep(time) => {}
            () = self.wake.notified(), if wakes => {}
        }
    }

    /// What the main copy takes up, if this device has it and it's open. It blocks.
    pub fn stored(&self) -> Option<u64> {
        let server = self.host.try_read().ok()?.as_ref()?.server.clone();
        server.stored().ok()
    }

    fn set_sync(&self, sync: Option<Handle>, err: Option<&SyncError>) {
        let mut now = lock(&self.now);
        now.sync = sync;
        now.trouble = err.map(Trouble::from);
    }
}

/// The settings changed from the panel; `None` = no change.
#[derive(Default)]
pub struct Settings {
    pub keep_days: Option<i64>,
    pub never_hold: Option<bool>,
    /// Folders that this device doesn't keep.
    pub skip: Option<Vec<String>>,
    pub lan: Option<bool>,
    pub public_host: Option<String>,
    pub autostart: Option<bool>,
    pub key_saved: Option<bool>,
}

/// Leaves the outermost folders, in order.
fn tidy_folders(mut folders: Vec<String>) -> anyhow::Result<Vec<String>> {
    for f in &folders {
        rustbox_api::validate_path(f)?;
    }
    folders.sort_by_key(|f| rustbox_api::key(f).replace('/', "\0")); // each one right before what is inside
    let mut kept: Vec<String> = Vec::new();
    for f in folders {
        let key = rustbox_api::key(&f);
        let inside = |last: &String| {
            let last = rustbox_api::key(last);
            key == last || key.strip_prefix(&last).is_some_and(|rest| rest.starts_with('/'))
        };
        if !kept.last().is_some_and(inside) {
            kept.push(f);
        }
    }
    Ok(kept)
}

impl Core {
    pub fn new(home: PathBuf, lan_host: String, version: String, desktop: Desktop) -> anyhow::Result<Core> {
        let config = Config::load(&home.join("config.json"))?;
        Ok(Core {
            home,
            lan_host,
            version,
            desktop,
            quit: Arc::default(),
            setup: Arc::default(),
            closing: CancellationToken::new(),
            config: Mutex::new(config),
            saved: Mutex::new(false),
            run: Mutex::new(None),
            firewall: Mutex::new(None),
            updating: Mutex::new(None),
        })
    }

    /// The newest version, if there is one newer than this. It's the only time the program
    /// talks to somebody else's computer, and it's because the person asked.
    pub async fn newest(&self) -> anyhow::Result<Option<String>> {
        self.desktop.versions.newest(&self.version).await
    }

    /// Brings the newest version and leaves it replacing this one.
    pub async fn get_newest(self: Arc<Self>) -> anyhow::Result<()> {
        if self.desktop.update.is_none() {
            bail!("not available on this system");
        }
        {
            let mut updating = lock(&self.updating);
            if updating.is_some() {
                bail!("it's already on its way");
            }
            *updating = Some(0);
        }
        let result = self.closing.clone().run_until_cancelled(self.clone().bring_newest()).await;
        *lock(&self.updating) = None;
        result.unwrap_or_else(|| Err(anyhow!(CLOSING)))
    }

    async fn bring_newest(self: Arc<Self>) -> anyhow::Result<()> {
        let version = self.newest().await?.context("this is already the newest version")?;
        let progress = |p: f64| *lock(&self.updating) = Some((p * 100.0) as u8);
        let program = self.desktop.versions.download(&version, &self.home.join(UPDATE_DIR), &progress).await?;
        tracing::info!(version, "replacing the program");
        let core = self.clone();
        blocking(move || core.desktop.update.as_ref().context("not available on this system")?(program)).await
    }

    pub fn config(&self) -> Config {
        lock(&self.config).clone()
    }

    pub fn running(&self) -> Option<Arc<Running>> {
        lock(&self.run).clone()
    }

    /// Changes and saves the configuration. If it can't be saved, it doesn't change. It
    /// blocks.
    fn update(&self, change: impl FnOnce(&mut Config)) -> anyhow::Result<()> {
        let closed = lock(&self.saved);
        if *closed {
            bail!(CLOSING); // it may already belong to another process
        }
        let mut next = self.config();
        change(&mut next);
        next.save(&self.home.join("config.json")).map_err(|e| anyhow!("couldn't save the settings: {e}"))?;
        *lock(&self.config) = next;
        Ok(())
    }

    async fn save(self: &Arc<Self>, change: impl FnOnce(&mut Config) + Send + 'static) -> anyhow::Result<()> {
        let core = self.clone();
        blocking(move || core.update(change)).await
    }

    /// Stops everything. Until the result is dropped, nobody can change the configuration.
    pub async fn close(self: &Arc<Self>) -> OwnedMutexGuard<()> {
        self.closing.cancel();
        let turn = self.setup.clone().lock_owned().await;
        self.stop().await;
        let core = self.clone();
        let _ = blocking(move || {
            *lock(&core.saved) = true;
            Ok(())
        })
        .await;
        turn
    }

    /// Launches whatever the configuration asks for. The caller holds `setup`, or is
    /// `App::new`; and it's inside the runtime.
    pub fn start(self: &Arc<Self>) {
        let cfg = self.config();
        let (hosts, changed) = match cfg.role {
            Role::Unset => return,
            Role::Host => (vec![local_addr(cfg.port)], None),
            Role::Member => (cfg.link.hosts.clone(), Some(self.remember_hosts(cfg.link.token.clone()))),
        };
        let vault = cfg.vault();
        let (client, trouble) = match (Client::new(&hosts, &cfg.link.fingerprint, changed), &vault) {
            (Ok(_), Err(err)) => {
                error!(err = format!("{err:#}"), "the key of the files can't be read");
                (None, Some(Trouble { needs_key: true, ..Trouble::new(LOST_KEY.into()) }))
            }
            (Ok(client), Ok(_)) => (Some(client), None),
            (Err(err), _) => (None, Some(Trouble::new(format!("{err:#}")))),
        };
        let vault = vault.ok().flatten();
        let view = client.clone().zip(vault.clone()).map(|(client, key)| View::new(client, cfg.link.token.clone(), key));
        let run = Arc::new(Running {
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
            client: client.clone(),
            view,
            wake: Notify::new(),
            host: Arc::default(),
            now: Mutex::new(Now { trouble, ..Now::default() }),
            summary: Mutex::new(None),
        });
        if let Some(client) = client {
            run.tasks.spawn(self.clone().supervise_sync(run.clone(), client, vault).instrument(info_span!("sync")));
        }
        if cfg.role == Role::Host {
            run.tasks.spawn(self.clone().supervise_host(run.clone()).instrument(info_span!("server")));
        }
        run.tasks.close();
        *lock(&self.run) = Some(run);
    }

    /// Saves the server's new addresses. What it returns may block.
    fn remember_hosts(self: &Arc<Self>, token: String) -> Changed {
        let core = Arc::downgrade(self);
        Box::new(move |hosts| {
            let Some(core) = core.upgrade() else { return };
            // This may run after the device was linked to another server.
            let change = |c: &mut Config| {
                if c.role == Role::Member && c.link.token == token {
                    c.link.hosts = hosts;
                }
            };
            if let Err(err) = core.update(change) {
                warn!(err = format!("{err:#}"), "the server's new address wasn't saved");
            }
        })
    }

    async fn stop(&self) {
        let run = lock(&self.run).take();
        if let Some(run) = run {
            run.stop.cancel();
            run.tasks.wait().await;
        }
    }

    fn listen_addr(&self, cfg: &Config) -> String {
        match (cfg.lan, self.lan_host.contains(':')) {
            (false, _) => local_addr(cfg.port),
            (true, true) => format!("[{}]:{}", self.lan_host, cfg.port),
            (true, false) => format!("{}:{}", self.lan_host, cfg.port),
        }
    }

    /// Keeps the server open and runs the periodic cleanup.
    async fn supervise_host(self: Arc<Self>, run: Arc<Running>) {
        while !run.stop.is_cancelled() {
            let cfg = self.config();
            // It isn't cut halfway: the data would stay taken for the next attempt.
            let host = match guard(self.open_host(&cfg)).await {
                Ok(host) => host,
                Err(_) if run.stop.is_cancelled() => return,
                Err(err) => {
                    let text = format!("{err:#}");
                    error!(err = text, "the server doesn't start");
                    let mut trouble = Trouble::new(format!("couldn't open the store at {}: {text}", cfg.data_dir));
                    trouble.needs_key = err.is::<NeedsRecovery>();
                    lock(&run.now).trouble = Some(trouble);
                    run.rest(RETRY_EVERY, false).await;
                    continue;
                }
            };
            *run.host.write().await = Some(host);
            {
                let mut now = lock(&run.now);
                now.hosting = true;
                now.trouble = None;
            }
            run.poke();
            while !run.stop.is_cancelled() {
                if let Some(Err(err)) = self.clean(&run).await {
                    error!(err = format!("{err:#}"), "the cleanup failed");
                }
                run.rest(CLEAN_EVERY, false).await;
            }
            lock(&run.now).hosting = false;
            let host = run.host.write().await.take();
            if let Some(host) = host {
                release("server", host.close()).await;
            }
        }
    }

    async fn open_host(&self, cfg: &Config) -> anyhow::Result<Host> {
        let host = Host::open(Path::new(&cfg.data_dir)).await?;
        match guard(host.listen(&self.listen_addr(cfg))).await {
            Ok(()) => Ok(host),
            Err(err) => {
                release("server", host.close()).await;
                Err(err)
            }
        }
    }

    /// Frees what nobody uses anymore. `None` if there is no server or it's stopping.
    async fn clean(&self, run: &Running) -> Option<anyhow::Result<u64>> {
        let host = run.host.read().await;
        let work = guard(host.as_ref()?.clean(self.config().days()));
        run.stop.run_until_cancelled(work).await
    }

    /// Keeps syncing going and retries it if it falls over.
    async fn supervise_sync(self: Arc<Self>, run: Arc<Running>, client: Client, vault: Option<Key>) {
        while !run.stop.is_cancelled() {
            let cfg = self.config();
            if cfg.paused {
                run.rest(Duration::from_secs(60 * 60), true).await;
                continue;
            }
            if cfg.role == Role::Host && !lock(&run.now).hosting {
                run.rest(Duration::from_secs(1), true).await; // the server is still being opened
                continue;
            }
            let result = self.sync(&run, &cfg, client.clone(), vault.clone()).await;
            if let Err(err) = result
                && !run.stop.is_cancelled()
            {
                error!(%err, "syncing stopped");
                run.rest(RETRY_EVERY, true).await;
            }
        }
    }

    /// Syncs until it's stopped or paused, or something fails.
    async fn sync(self: &Arc<Self>, run: &Running, cfg: &Config, client: Client, vault: Option<Key>) -> Result<(), SyncError> {
        let mut options = rustbox_syncer::Config::new(cfg.dir.clone().into(), client, cfg.link.token.clone(), cfg.link.name.clone());
        options.must_exist = !cfg.fresh;
        options.trash_days = cfg.days();
        options.brake = !cfg.never_hold;
        options.skip = cfg.skip.clone();
        options.vault = vault;
        options.nearby = cfg.role == Role::Host;
        let mut syncer = match guard(Syncer::open(options)).await {
            Ok(syncer) => syncer,
            Err(err) => {
                run.set_sync(None, Some(&err));
                return Err(err);
            }
        };
        if cfg.fresh
            && let Err(err) = self.save(|c| c.fresh = false).await
        {
            error!(err = format!("{err:#}"), "the configuration wasn't saved");
        }
        let handle = syncer.handle();
        run.set_sync(Some(handle.clone()), None);
        // Pausing cuts the syncing without touching the server.
        let stop = run.stop.child_token();
        let result = tokio::select! {
            result = guard(syncer.run(stop.clone())) => result,
            never = self.nudge(run, &handle, &stop) => match never {},
        };
        run.set_sync(None, result.as_ref().err());
        release("folder", syncer.close()).await;
        result
    }

    /// Passes on what wakes up the syncing while it runs.
    async fn nudge(&self, run: &Running, handle: &Handle, stop: &CancellationToken) -> Infallible {
        loop {
            run.wake.notified().await;
            if self.config().paused {
                break;
            }
            handle.kick();
        }
        stop.cancel();
        pending().await // what comes later is for the next round
    }

    fn default_data_dir(&self) -> PathBuf {
        self.home.join("server")
    }

    /// The default place for the main copy, for the wizard.
    pub fn suggest_data_dir(&self) -> String {
        text(&self.default_data_dir())
    }

    /// Sets this device up to store everyone's files.
    pub async fn setup_host(self: Arc<Self>, dir: String, data_dir: String, name: String, keep_days: i64, key: String) -> anyhow::Result<()> {
        let _turn = self.setup.lock().await;
        if self.config().role != Role::Unset {
            bail!(ALREADY_SET);
        }
        let (core, wanted) = (self.clone(), name.clone());
        let (dir, data_dir) = blocking(move || core.prepare_host(&dir, &data_dir, &wanted)).await?;
        if !key.trim().is_empty() {
            Host::recover(&data_dir, key.parse()?).await?;
        }
        let host = Host::open(&data_dir).await.map_err(|e| anyhow!("couldn't prepare the store: {e:#}"))?;
        let registered = guard(register(&host, name)).await;
        release("server", host.close()).await;
        let (port, link) = registered?;
        self.save(move |c| {
            *c = Config { role: Role::Host, dir: text(&dir), fresh: true, data_dir: text(&data_dir), port, keep_days, link, ..Config::default() }
        })
        .await?;
        self.start();
        Ok(())
    }

    /// Checks what the person chose and creates the folder. It blocks.
    fn prepare_host(&self, dir: &str, data_dir: &str, name: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
        let default = self.default_data_dir();
        let mut data = if data_dir.is_empty() { default.clone() } else { PathBuf::from(data_dir) };
        let dir = check_folder(dir, &[&self.home, &data])?;
        if data != default {
            data = check_folder(data_dir, &[&dir])?;
        }
        if !rustbox_api::valid_client_name(name) {
            bail!(BAD_NAME);
        }
        create_folder(&dir)?;
        Ok((dir, data))
    }

    /// Links this device to another one that stores the files. `key` is the recovery key,
    /// if it's needed and it doesn't come in the code.
    pub async fn setup_member(self: Arc<Self>, dir: String, code: String, name: String, key: String) -> anyhow::Result<()> {
        let _turn = self.setup.lock().await;
        if self.config().role != Role::Unset {
            bail!(ALREADY_SET);
        }
        let (core, wanted) = (self.clone(), name.clone());
        let key = if key.trim().is_empty() { None } else { Some(key.parse()?) };
        // The folder goes before the code, which only works once.
        let (dir, missing) = blocking(move || {
            let dir = check_folder(&dir, &[&core.home])?;
            if !rustbox_api::valid_client_name(&wanted) {
                bail!(BAD_NAME);
            }
            let missing = fs::metadata(&dir).is_err();
            create_folder(&dir)?;
            Ok((dir, missing))
        })
        .await?;
        // It can take a while: closing the program doesn't wait for the other device.
        let paired = self.closing.run_until_cancelled(guard(rustbox_link::pair(&code, &name, key))).await;
        let mut link = match paired.unwrap_or_else(|| Err(anyhow!(CLOSING))) {
            Ok(link) => link,
            Err(err) => {
                if missing {
                    // Don't leave the one just created lying around.
                    let _ = blocking(move || Ok(fs::remove_dir(dir)?)).await;
                }
                warn!(err = format!("{err:#}"), "couldn't link");
                bail!(err.to_string()); // the detail is only for the log
            }
        };
        let vault_key = link.vault.take().map(|key| key.protect()).transpose()?.unwrap_or_default();
        self.save(move |c| *c = Config { role: Role::Member, dir: text(&dir), fresh: true, link, vault_key, ..Config::default() }).await?;
        self.start();
        Ok(())
    }

    /// Forgets the configuration. The files and the server's data stay.
    pub async fn disconnect(self: Arc<Self>) -> anyhow::Result<()> {
        let _turn = self.setup.lock().await;
        self.stop().await;
        self.save(|c| *c = Config::default()).await
    }

    /// Creates the synced folder again if it was deleted or moved.
    pub async fn recreate_folder(self: Arc<Self>, dir: String) -> anyhow::Result<()> {
        let _turn = self.setup.lock().await;
        let cfg = self.config();
        if cfg.role == Role::Unset {
            bail!(NOT_SET);
        }
        let core = self.clone();
        let dir = blocking(move || check_folder(&dir, &[&core.home, Path::new(&cfg.data_dir)])).await?;
        self.stop().await;
        let result = self
            .save(move |c| {
                c.dir = text(&dir);
                c.fresh = true;
            })
            .await;
        self.start();
        result
    }

    /// Stops or resumes syncing. It blocks.
    pub fn set_paused(&self, on: bool) -> anyhow::Result<()> {
        self.update(|c| c.paused = on)?;
        self.sync_now();
        Ok(())
    }

    /// Brings the next cycle forward.
    pub fn sync_now(&self) {
        if let Some(run) = self.running() {
            run.poke();
        }
    }

    /// Says what to do with a large change that is waiting for an answer.
    pub fn answer(&self, answer: Answer) -> anyhow::Result<()> {
        let sync = self.running().and_then(|run| lock(&run.now).sync.clone());
        sync.filter(|sync| sync.status().held.is_some()).context("nothing is waiting for an answer anymore")?.answer(answer);
        Ok(())
    }

    /// Changes the settings.
    pub async fn apply(self: Arc<Self>, s: Settings) -> anyhow::Result<()> {
        let _turn = self.setup.lock().await;
        if s.keep_days.is_some_and(|days| !(0..=3650).contains(&days)) {
            bail!("invalid number of days");
        }
        if s.public_host.as_ref().is_some_and(|h| !h.is_empty() && !rustbox_api::valid_host(h)) {
            bail!("the address has to be name:port, for example home.example.net:47600");
        }
        let skip = s.skip.map(tidy_folders).transpose()?;
        let old = self.config();
        let core = self.clone();
        blocking(move || {
            if let (Some(on), Some(set)) = (s.autostart, &core.desktop.set_autostart) {
                set(on).map_err(|e| anyhow!("couldn't change the automatic start: {e:#}"))?;
            }
            core.update(|c| {
                c.keep_days = s.keep_days.unwrap_or(c.keep_days);
                c.never_hold = s.never_hold.unwrap_or(c.never_hold);
                if let Some(skip) = skip {
                    c.skip = skip;
                }
                c.lan = s.lan.unwrap_or(c.lan);
                c.key_saved = s.key_saved.unwrap_or(c.key_saved);
                if let Some(host) = s.public_host {
                    c.public_host = host;
                }
            })
        })
        .await?;
        let now = self.config();
        if (now.lan, now.keep_days, now.never_hold, now.skip) != (old.lan, old.keep_days, old.never_hold, old.skip) {
            self.stop().await;
            self.start();
        }
        Ok(())
    }

    /// The open server, which doesn't close while the result is held.
    pub async fn need_host(&self) -> anyhow::Result<(Arc<Running>, OwnedRwLockReadGuard<Option<Host>, Host>)> {
        if let Some(run) = self.running() {
            let host = run.host.clone().read_owned().await;
            if let Ok(host) = OwnedRwLockReadGuard::try_map(host, Option::as_ref) {
                return Ok((run, host));
            }
        }
        bail!(NOT_HERE)
    }

    /// The way to files that are encrypted end to end. There, any device can do what
    /// otherwise takes the one that stores them.
    pub fn view(&self) -> Option<View> {
        self.running()?.view.clone()
    }

    /// What to write down to be able to open the history, or the files that are encrypted
    /// end to end, on another computer.
    pub async fn recovery_key(&self) -> anyhow::Result<String> {
        if let Some(key) = self.config().vault()? {
            return Ok(key.recovery_text());
        }
        Ok(self.need_host().await?.1.recovery_key())
    }

    /// Opens the history again with its recovery key, if this computer can't on its own.
    pub async fn recover(self: Arc<Self>, key: String) -> anyhow::Result<()> {
        let _turn = self.setup.lock().await;
        let key: Key = key.parse()?;
        let cfg = self.config();
        if cfg.role == Role::Member && !cfg.vault_key.is_empty() {
            return self.recover_vault(&cfg, key).await;
        }
        if cfg.role != Role::Host {
            bail!(NOT_HERE);
        }
        self.stop().await;
        let recovered = Host::recover(Path::new(&cfg.data_dir), key).await;
        self.start();
        recovered
    }

    /// Saves the key of the files again, once the server confirms that it's the one.
    async fn recover_vault(self: &Arc<Self>, cfg: &Config, key: Key) -> anyhow::Result<()> {
        let client = Client::new(&cfg.link.hosts, &cfg.link.fingerprint, None)?;
        View::new(client, cfg.link.token.clone(), key.clone()).status().await?;
        let protected = key.protect()?;
        self.stop().await;
        let saved = self.save(move |c| c.vault_key = protected).await;
        self.start();
        saved
    }

    /// Where the others can find this device, the most likely first.
    pub async fn addresses(&self) -> anyhow::Result<Vec<String>> {
        if !self.lan_host.is_empty() {
            return Ok(vec![self.lan_host.clone()]);
        }
        Ok(blocking(|| Ok(rustbox_link::local_ips())).await?.iter().take(6).map(ToString::to_string).collect())
    }

    /// Generates a code to link another device.
    pub async fn invite(self: Arc<Self>) -> anyhow::Result<String> {
        if let Some(view) = self.view() {
            let link = self.config().link;
            return view.invite(&link.hosts, &link.fingerprint).await;
        }
        let (_run, host) = self.need_host().await?;
        let cfg = self.config();
        if !cfg.lan {
            bail!("other devices have to be allowed to connect first");
        }
        let ips = self.addresses().await?;
        let extra = Some(cfg.public_host).filter(|h| !h.is_empty());
        host.invite(&ips, extra.as_slice()).await
    }

    /// Unlinks a device.
    pub async fn remove_device(self: Arc<Self>, id: i64) -> anyhow::Result<()> {
        if let Some(view) = self.view() {
            return view.unlink(id).await;
        }
        let (_run, host) = self.need_host().await?;
        let (server, meta, own) = (host.server.clone(), host.meta.clone(), self.config().link.name);
        blocking(move || {
            if server.devices()?.iter().any(|d| d.id == id && d.name == own) {
                bail!("this device can't be unlinked from itself");
            }
            match meta.remove_device(id) {
                Err(rustbox_meta::Error::NotFound) => bail!("that device was no longer linked"),
                result => Ok(result?),
            }
        })
        .await
    }

    /// Permanently removes one deleted file, or all of them if `path` is "". Returns how
    /// much space it freed.
    pub async fn empty_trash(self: Arc<Self>, path: String) -> anyhow::Result<u64> {
        if let Some(view) = self.view() {
            return view.empty_trash(&path).await;
        }
        let (run, host) = self.need_host().await?;
        let meta = host.meta.clone();
        blocking(move || Ok(meta.empty_trash(&path)?)).await?;
        drop(host);
        // If the server is stopping, the next cleanup frees the space.
        self.clean(&run).await.unwrap_or(Ok(0))
    }

    /// Opens one of the known folders; never an arbitrary path. It blocks.
    pub fn open_folder(&self, what: &str, file: &str) -> anyhow::Result<()> {
        let dir = self.config().dir;
        let Some(open) = self.desktop.open.as_ref().filter(|_| !dir.is_empty()) else {
            bail!("the folder can't be opened from here");
        };
        let dir = PathBuf::from(dir);
        let target = match what {
            "sync" => dir,
            "trash" => dir.join(rustbox_api::META_DIR).join("trash"),
            // The folder that contains a synced file.
            "file" => {
                rustbox_api::validate_path(file)?;
                let mut target = dir;
                if let Some((parent, _)) = file.rsplit_once('/') {
                    target.extend(parent.split('/'));
                }
                target
            }
            "logs" => self.home.join(LOGS_DIR),
            _ => bail!("unknown folder"),
        };
        if !target.is_dir() {
            bail!("that folder isn't on this device");
        }
        open(target)
    }
}

pub fn local_addr(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn create_folder(dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir).map_err(|e| anyhow!("couldn't create the folder: {e}"))
}

/// Registers this device in its own server and picks the port.
async fn register(host: &Host, name: String) -> anyhow::Result<(u16, Paired)> {
    let (meta, fingerprint) = (host.meta.clone(), host.fingerprint());
    blocking(move || {
        let port = free_port()?;
        let (device, token) = meta.add_device(&name)?;
        Ok((port, Paired { name: device.name, token, hosts: Vec::new(), fingerprint, vault: None }))
    })
    .await
}

/// Waits for something to close; a failure there doesn't stop the rest.
async fn release(what: &str, closing: impl Future<Output = ()>) {
    let closing = async {
        closing.await;
        anyhow::Ok(())
    };
    if let Err(err) = guard(closing).await {
        warn!(what, err = format!("{err:#}"), "it didn't close well");
    }
}

fn free_port() -> anyhow::Result<u16> {
    let mut ports = (rustbox_host::DEFAULT_PORT..rustbox_host::DEFAULT_PORT + 50).filter(|p| *p != DEFAULT_PANEL_PORT);
    ports.find(|p| TcpListener::bind(local_addr(*p)).is_ok()).context("there are no free ports for the server")
}

fn internal(payload: &(dyn std::any::Any + Send)) -> anyhow::Error {
    anyhow!("internal error: {}", panic_text(payload))
}

/// Turns a programming failure into an error: the rest of the program goes on and the
/// work is retried.
pub async fn guard<T, E: From<anyhow::Error>>(work: impl Future<Output = Result<T, E>>) -> Result<T, E> {
    let mut work = pin!(work);
    poll_fn(|cx| catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))).unwrap_or_else(|p| Poll::Ready(Err(internal(&*p).into())))).await
}

/// Runs something that blocks away from the async threads. Once started, it goes on to
/// the end even if nobody waits for it.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|err| match err.try_into_panic() {
        Ok(payload) => Err(internal(&*payload)),
        Err(_) => Err(io::Error::other(CLOSING).into()),
    })
}

/// Runs a change to the end even if the person closes the browser halfway.
pub async fn finish<T: Send + 'static>(work: impl Future<Output = anyhow::Result<T>> + Send + 'static) -> anyhow::Result<T> {
    tokio::spawn(guard(work).in_current_span()).await.unwrap_or_else(|_| Err(anyhow!(CLOSING)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn panics_become_errors() {
        let failure = guard(async {
            tokio::task::yield_now().await;
            if true {
                panic!("oops {}", 1);
            }
            anyhow::Ok(())
        });
        assert_eq!(failure.await.unwrap_err().to_string(), "internal error: oops 1");
        let failure = blocking(|| if true { panic!("static") } else { Ok(()) });
        assert_eq!(failure.await.unwrap_err().to_string(), "internal error: static");
        let failure = guard(async { if true { panic!("sync") } else { Ok::<(), SyncError>(()) } });
        assert_eq!(Trouble::from(&failure.await.unwrap_err()).text, "internal error: sync");
        assert_eq!(guard(async { anyhow::Ok(3) }).await.unwrap(), 3);
    }

    /// The browser may hang up in the middle of an operation.
    #[tokio::test]
    async fn changes_finish_without_the_browser() {
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let (tell, told) = tokio::sync::oneshot::channel();
        let work = finish(async move {
            wait.await?;
            let _ = tell.send("finished");
            Ok(())
        });
        assert!(tokio::time::timeout(Duration::from_millis(20), work).await.is_err(), "it's still waiting");
        go.send(()).unwrap();
        assert_eq!(told.await.unwrap(), "finished");
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let dir = rustbox_testutil::dir();
        let core = Core::new(dir.to_path_buf(), String::new(), String::new(), Desktop::default()).unwrap();
        core.set_paused(true).unwrap();
        assert!(Config::load(&dir.join("config.json")).unwrap().paused);
        fs::create_dir(dir.join("config.json.tmp")).unwrap(); // takes the place of the temporary file
        assert!(core.set_paused(false).unwrap_err().to_string().starts_with("couldn't save the settings: "));
        assert!(core.config().paused);
        fs::remove_dir(dir.join("config.json.tmp")).unwrap();
        *lock(&core.saved) = true;
        assert!(core.set_paused(false).is_err(), "it wrote after closing");
    }

    /// The notice may arrive late, when the device already has another server.
    #[test]
    fn new_addresses_are_for_the_same_server() {
        let dir = rustbox_testutil::dir();
        let core = Arc::new(Core::new(dir.to_path_buf(), String::new(), String::new(), Desktop::default()).unwrap());
        let changed = core.remember_hosts("mine".into());
        let link = |token: &str| Paired { token: token.into(), hosts: vec!["old:1".into()], ..Paired::default() };
        for (role, token, want) in [(Role::Member, "mine", "new:1"), (Role::Member, "other", "old:1"), (Role::Unset, "mine", "old:1")] {
            core.update(|c| *c = Config { role, link: link(token), ..Config::default() }).unwrap();
            changed(vec!["new:1".into()]);
            assert_eq!(Config::load(&dir.join("config.json")).unwrap().link.hosts, [want]);
        }
    }

    #[test]
    fn addresses() {
        let dir = rustbox_testutil::dir();
        let addr = |lan_host: &str, lan| {
            let core = Core::new(dir.to_path_buf(), lan_host.into(), String::new(), Desktop::default()).unwrap();
            core.listen_addr(&Config { port: 5, lan, ..Config::default() })
        };
        for (host, lan, want) in [("", false, "127.0.0.1:5"), ("", true, ":5"), ("10.0.0.1", true, "10.0.0.1:5"), ("fd00::1", true, "[fd00::1]:5")] {
            assert_eq!(addr(host, lan), want);
        }
    }

    #[test]
    fn known_folders() {
        let dir = rustbox_testutil::dir();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let seen = opened.clone();
        let open = move |target| {
            lock(&seen).push(target);
            Ok(())
        };
        let core = Core::new(dir.join("home"), String::new(), String::new(), Desktop { open: Some(Box::new(open)), ..Desktop::default() }).unwrap();
        let cloud = dir.join("Cloud");
        fs::create_dir_all(cloud.join("a/b")).unwrap();
        fs::create_dir_all(cloud.join(".rustbox/trash")).unwrap();
        assert!(core.open_folder("sync", "").unwrap_err().to_string().contains("can't be opened"));
        lock(&core.config).dir = text(&cloud);
        for (what, file) in [("sync", ""), ("trash", ""), ("file", "a/b/c.txt"), ("file", "c.txt")] {
            core.open_folder(what, file).unwrap();
        }
        assert_eq!(*lock(&opened), [cloud.clone(), cloud.join(".rustbox").join("trash"), cloud.join("a").join("b"), cloud.clone()]);
        for (what, file, want) in
            [("file", "../x", "invalid path"), ("file", "no/c.txt", "isn't on this device"), ("logs", "", "isn't on this device"), ("C:", "", "unknown folder")]
        {
            assert!(core.open_folder(what, file).unwrap_err().to_string().contains(want), "{what} {file}");
        }
    }
}
