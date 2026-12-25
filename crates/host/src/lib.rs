//! Runs a complete server on a data folder: certificate, catalog, store, network and
//! cleanup.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustbox_meta::Store;
use rustbox_server::Server;

/// The port servers listen on.
pub const DEFAULT_PORT: u16 = 47600;

/// How long a link code lasts.
pub const INVITE_TTL: Duration = Duration::from_secs(60 * 60);

/// An open server. Dropping it stops serving; [`Host::close`] also waits for it.
pub struct Host {
    pub meta: Arc<Store>,
    pub server: Arc<Server>,
}

#[allow(unused_variables)]
impl Host {
    /// Opens the data. Fails with [`rustbox_lock::Error::Held`] among its causes if
    /// another server is using it.
    pub async fn open(dir: &Path) -> anyhow::Result<Host> {
        todo!()
    }
    /// How devices recognize this server, in hexadecimal.
    pub fn fingerprint(&self) -> String {
        todo!()
    }
    /// Starts serving on `addr`, `ip:port` or `:port` for every network. If it was
    /// already listening on another address, it replaces it. Outside 127.0.0.1 it also
    /// answers searches on the local network.
    pub async fn listen(&self, addr: &str) -> anyhow::Result<()> {
        todo!()
    }
    /// The port in use.
    pub fn port(&self) -> u16 {
        todo!()
    }
    /// Generates a link code. `extra` holds additional addresses, such as a public name;
    /// they go after the local ones.
    pub async fn invite(&self, ips: &[String], extra: &[String]) -> anyhow::Result<String> {
        todo!()
    }
    /// Expires history older than `keep_days` (0 = never) and frees the contents nobody
    /// uses anymore. Returns how much space it freed.
    pub async fn clean(&self, keep_days: u32) -> anyhow::Result<u64> {
        todo!()
    }
    /// Stops serving, gives requests in progress 3 seconds and releases the data.
    pub async fn close(self) {
        todo!()
    }
}
