//! Runs a complete server on a data folder: certificate, catalog, store, network and
//! cleanup.

mod identity;
mod key;
mod net;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use std::{fs, thread};

use anyhow::{Context, bail, ensure};
use rustbox_api::{Fingerprint, Invite, valid_host};
use rustbox_lock::Lock;
use rustbox_meta::Store;
use rustbox_server::Server;
pub use rustbox_server::{INVITE_TTL, PREFIX as GUEST_PREFIX};
use rustbox_storage::{Disk, Key};
use rustls::ServerConfig;
use time::OffsetDateTime;
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;
use tokio::time::{sleep, timeout};

use crate::identity::identity;
use crate::net::{Handler, Listening};

pub use crate::key::NeedsRecovery;

/// The port servers listen on.
pub const DEFAULT_PORT: u16 = 47600;

/// How often to check whether the data is still being used, and for how long. A busy disk
/// may take more than ten seconds to confirm a single write.
const RELEASE_CHECK: Duration = Duration::from_millis(10);
const RELEASE_LIMIT: Duration = Duration::from_secs(60);

/// Creates the folder if needed and makes sure nobody else is using it.
fn lock(dir: &Path) -> anyhow::Result<Lock> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    Ok(rustbox_lock::acquire(&dir.join("server.lock"))?)
}

/// An open server. Dropping it stops serving; [`Host::close`] also waits for it.
pub struct Host {
    pub meta: Arc<Store>,
    pub server: Arc<Server>,
    tls: Arc<ServerConfig>,
    fingerprint: Fingerprint,
    key: Key,
    listening: Mutex<Option<Listening>>,
    port: AtomicU16,
    /// Prevents two cleanups at once.
    cleaning: Arc<Mutex<()>>,
    /// The last one, so it's dropped after the rest.
    data: DataLock,
}

impl Host {
    /// Opens the data. Fails with [`rustbox_lock::Error::Held`] among its causes if
    /// another server is using it, and with [`NeedsRecovery`] if the key is missing.
    pub async fn open(dir: &Path) -> anyhow::Result<Host> {
        Host::open_as(dir, false).await
    }

    /// The same, choosing whether the files of a new data folder are encrypted end to end:
    /// then this computer only keeps them, without being able to read them. A folder with
    /// data stays as it was created.
    pub async fn open_as(dir: &Path, sealed: bool) -> anyhow::Result<Host> {
        let dir = dir.to_owned();
        spawn_blocking(move || Host::open_now(&dir, sealed)).await?
    }

    fn open_now(dir: &Path, sealed: bool) -> anyhow::Result<Host> {
        let lock = lock(dir)?;
        let (tls, fingerprint) = identity(dir).context("read the server identity")?;
        let meta = Arc::new(Store::open_as(&dir.join("rustbox.db"), sealed).context("open the database")?);
        let key = key::load(dir)?;
        let disk = match Disk::new(&dir.join("blobs"), &key) {
            Err(rustbox_storage::Error::WrongKey) => return Err(NeedsRecovery.into()),
            disk => disk.context("open the store")?,
        };
        let server = Server::new(meta.clone(), disk);
        let data = DataLock { lock: Some(lock), meta: Arc::downgrade(&meta), server: Arc::downgrade(&server) };
        Ok(Host { meta, server, tls, fingerprint, key, listening: Mutex::default(), port: AtomicU16::new(0), cleaning: Arc::default(), data })
    }

    /// Goes back to opening the data on this computer with its recovery key. It changes
    /// nothing if the key is another one.
    pub async fn recover(dir: &Path, key: Key) -> anyhow::Result<()> {
        let dir = dir.to_owned();
        let work = move || {
            let _lock = lock(&dir)?;
            Disk::new(&dir.join("blobs"), &key)?;
            key::store(&dir, &key)
        };
        spawn_blocking(work).await?
    }

    /// What has to be written down to be able to open the history on another computer.
    pub fn recovery_key(&self) -> String {
        self.key.recovery_text()
    }

    /// Whether the files are encrypted end to end, so nothing here can read them.
    pub fn is_sealed(&self) -> bool {
        self.meta.sealed()
    }

    /// How devices recognize this server, in hexadecimal.
    pub fn fingerprint(&self) -> String {
        self.fingerprint.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Starts serving on `addr`, `ip:port` or `:port` for every network. If it was
    /// already listening on another address, it replaces it. Outside 127.0.0.1 it also
    /// answers searches on the local network.
    pub async fn listen(&self, addr: &str) -> anyhow::Result<()> {
        let mut listening = self.listening.lock().await;
        if let Some(previous) = listening.take() {
            previous.stop().await;
        }
        let server = self.server.clone();
        let handler: Handler = Arc::new(move |req| Box::pin(server.clone().handle(req)));
        let new = Listening::start(addr, self.tls.clone(), self.fingerprint, handler).await;
        let new = new.with_context(|| format!("listen on {addr}"))?;
        self.port.store(new.port, Ordering::Relaxed);
        *listening = Some(new);
        Ok(())
    }

    /// The port in use.
    pub fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed)
    }

    /// Generates a link code. `extra` holds additional addresses, such as a public name;
    /// they go after the local ones.
    pub async fn invite(&self, ips: &[String], extra: &[String]) -> anyhow::Result<String> {
        let port = self.port();
        let mut hosts: Vec<_> = ips.iter().map(|ip| if ip.contains(':') { format!("[{ip}]:{port}") } else { format!("{ip}:{port}") }).collect();
        for e in extra {
            if !valid_host(e) {
                bail!("invalid address: {e:?} (it has to be name:port)");
            }
            hosts.push(e.clone());
        }
        ensure!(!hosts.is_empty(), "this device isn't connected to any network");
        let invite = Invite::new(&self.fingerprint, &hosts);
        let (meta, secret) = (self.meta.clone(), invite.secret_text());
        spawn_blocking(move || meta.add_invite(&secret, INVITE_TTL)).await??;
        Ok(invite.to_string())
    }

    /// Expires history older than `keep_days` (0 = never) and frees the contents nobody
    /// uses anymore. Returns how much space it freed.
    pub async fn clean(&self, keep_days: u32) -> anyhow::Result<u64> {
        let turn = self.cleaning.clone().lock_owned().await;
        let (meta, server) = (self.meta.clone(), self.server.clone());
        let work = move || {
            let _turn = turn; // the work goes on even if nobody waits for it anymore
            let cutoff = OffsetDateTime::now_utc().checked_sub(time::Duration::days(keep_days.into()));
            if let Some(cutoff) = cutoff.filter(|_| keep_days > 0) {
                meta.purge_older(cutoff)?;
            }
            server.collect()
        };
        let freed = spawn_blocking(work).await??;
        if freed > 0 {
            tracing::info!(bytes = freed, "space freed");
        }
        Ok(freed)
    }

    /// Stops serving, gives requests in progress 3 seconds and releases the data.
    pub async fn close(self) {
        let Host { meta, server, listening, data, .. } = self;
        if let Some(listening) = listening.into_inner() {
            listening.stop().await;
        }
        // A request that was cut may still be writing to the disk.
        let release = async {
            while Arc::strong_count(&server) > 1 {
                sleep(RELEASE_CHECK).await;
            }
            let _ = spawn_blocking(move || drop((server, meta))).await; // closing the database also writes
            while !data.unused() {
                sleep(RELEASE_CHECK).await;
            }
        };
        if timeout(RELEASE_LIMIT, release).await.is_err() {
            tracing::warn!("the server's data is still being used after closing it");
        }
    }
}

/// Keeps other servers away from the data until nobody uses it. Blocking work goes on
/// after whoever asked for it is gone, so dropping the [`Host`] isn't enough.
struct DataLock {
    lock: Option<Lock>,
    meta: Weak<Store>,
    server: Weak<Server>,
}

impl DataLock {
    fn unused(&self) -> bool {
        unused(&self.meta, &self.server)
    }
}

fn unused(meta: &Weak<Store>, server: &Weak<Server>) -> bool {
    meta.strong_count() == 0 && server.strong_count() == 0
}

impl Drop for DataLock {
    fn drop(&mut self) {
        if self.unused() {
            return;
        }
        let (lock, meta, server) = (self.lock.take(), self.meta.clone(), self.server.clone());
        // The async runtime may be shutting down, so it can't wait there.
        let waiting = thread::Builder::new().spawn(move || {
            while !unused(&meta, &server) {
                thread::sleep(RELEASE_CHECK);
            }
            drop(lock);
        });
        if let Err(err) = waiting {
            tracing::warn!(%err, "couldn't wait for the server's data to be free");
        }
    }
}
