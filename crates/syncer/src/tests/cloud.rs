//! A server that can be stopped, restarted and interfered with, and devices for it.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rustbox_api::META_DIR;
use rustbox_meta::Store;
use rustbox_server::{Body, Server};
use rustbox_storage::{Disk, Key};
use rustbox_testutil::TestDir;
use rustbox_vault::Vault;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

use crate::files::TRASH_DIR;
use crate::scan::{scan, thorough};
use crate::{Client, Config, Syncer};

/// `None` cuts the connection without answering.
type Answer = Pin<Box<dyn Future<Output = Option<Response<Body>>> + Send>>;
type Intercept = Arc<dyn Fn(Arc<Server>, Request<Incoming>) -> Answer + Send + Sync>;

#[derive(Default)]
struct Behavior {
    server: Option<Arc<Server>>,
    store: Option<Arc<Store>>,
    disk: Option<Disk>,
    /// Answers the requests instead of the server.
    intercept: Option<Intercept>,
}

pub struct Cloud {
    pub addr: SocketAddr,
    /// The key of the files, if they are encrypted end to end.
    pub vault: Option<Key>,
    behavior: Arc<Mutex<Behavior>>,
    /// Bytes that went over the network, both ways.
    traffic: Arc<AtomicU64>,
    accepting: tokio::task::JoinHandle<()>,
    pub dir: TestDir,
}

impl Cloud {
    /// Every test also has to work with end-to-end encryption: this variable chooses it.
    pub async fn new() -> Arc<Cloud> {
        Cloud::new_as(std::env::var_os("RUSTBOX_TEST_SEALED").is_some()).await
    }

    pub async fn new_as(sealed: bool) -> Arc<Cloud> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let behavior = Arc::new(Mutex::new(Behavior::default()));
        let shared = behavior.clone();
        let traffic = Arc::new(AtomicU64::new(0));
        let total = traffic.clone();
        let accepting = tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let behavior = shared.clone();
                let service = service_fn(move |req| {
                    let (server, intercept) = {
                        let b = behavior.lock().unwrap();
                        (b.server.clone(), b.intercept.clone())
                    };
                    async move {
                        let Some(server) = server else { return Err(io::Error::other("it's down")) };
                        let Some(intercept) = intercept else { return Ok(server.handle(req).await) };
                        intercept(server, req).await.ok_or_else(|| io::Error::other("cut"))
                    }
                });
                tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(Counted(tcp, total.clone())), service));
            }
        });
        let cloud = Cloud { addr, vault: sealed.then(|| Key::from_bytes([9; 32])), behavior, traffic, accepting, dir: rustbox_testutil::dir() };
        cloud.start("rustbox.db");
        Arc::new(cloud)
    }

    /// How much went over the network since the last time.
    pub fn traffic(&self) -> u64 {
        self.traffic.swap(0, Ordering::SeqCst)
    }

    pub fn start(&self, db: &str) {
        let store = Arc::new(Store::open_as(&self.dir.join(db), self.vault.is_some()).unwrap());
        let disk = Disk::new(&self.dir.join("blobs"), &Key::from_bytes([7; 32])).unwrap();
        let server = Server::new(store.clone(), disk.clone());
        let mut b = self.behavior.lock().unwrap();
        (b.server, b.store, b.disk) = (Some(server), Some(store), Some(disk));
    }

    /// Simulates a server that is down, and waits until it lets go of its files.
    pub async fn stop(&self) {
        let left: Weak<Store> = {
            let mut b = self.behavior.lock().unwrap();
            (b.server, b.disk) = (None, None);
            b.store.take().as_ref().map(Arc::downgrade).unwrap()
        };
        while left.upgrade().is_some() {
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// Lets the connections find out that nobody is reading, so they let go of the files.
    pub async fn settle(&self) {
        self.stop().await;
        sleep(Duration::from_millis(200)).await;
    }

    pub fn intercept<F: Future<Output = Option<Response<Body>>> + Send + 'static>(
        &self,
        answer: impl Fn(Arc<Server>, Request<Incoming>) -> F + Send + Sync + 'static,
    ) {
        self.behavior.lock().unwrap().intercept = Some(Arc::new(move |server, req| Box::pin(answer(server, req))));
    }

    pub fn behave(&self) {
        self.behavior.lock().unwrap().intercept = None;
    }

    pub fn store<T>(&self, read: impl FnOnce(&Store) -> T) -> T {
        let store = self.behavior.lock().unwrap().store.clone().expect("the server is down");
        read(&store)
    }

    /// Links a device and returns its token.
    fn link(&self, name: &str) -> String {
        let check = self.vault.clone().map_or_else(String::new, |key| Vault::new(key).check());
        self.store(|m| {
            m.add_invite("secret", Duration::from_secs(60)).unwrap();
            m.redeem("secret", name, &check).unwrap().1
        })
    }

    pub async fn pc(self: &Arc<Cloud>, name: &str) -> Pc {
        let dir = rustbox_testutil::dir();
        let mut pc = Pc { syncer: None, token: String::new(), name: name.to_owned(), cloud: self.clone(), dir };
        pc.syncer = Some(Syncer::open(pc.config()).await.unwrap());
        pc
    }

    /// Whether the server has that content.
    pub fn has(&self, data: &[u8]) -> bool {
        let mut sha = crate::files::sha256(data);
        if let Some(key) = &self.vault {
            sha = Vault::new(key.clone()).content(&sha);
        }
        let disk = self.behavior.lock().unwrap().disk.clone().expect("the server is down");
        disk.has(&sha).unwrap().is_some()
    }

    fn latest_seq(&self) -> i64 {
        self.store(|m| m.changes(0, 1).unwrap().latest_seq)
    }

    /// Fails if, at rest, some device still wants to write to the server.
    pub async fn quiet(&self, pcs: &mut [&mut Pc]) {
        let before = self.latest_seq();
        sync_all(pcs).await;
        assert_eq!(before, self.latest_seq(), "changes keep coming at rest");
    }
}

struct Counted(TcpStream, Arc<AtomicU64>);

impl AsyncRead for Counted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let done = Pin::new(&mut self.0).poll_read(cx, buf);
        self.1.fetch_add((buf.filled().len() - before) as u64, Ordering::SeqCst);
        done
    }
}

impl AsyncWrite for Counted {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        let done = Pin::new(&mut self.0).poll_write(cx, data);
        if let Poll::Ready(Ok(n)) = &done {
            self.1.fetch_add(*n as u64, Ordering::SeqCst);
        }
        done
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl Drop for Cloud {
    fn drop(&mut self) {
        self.accepting.abort();
        *self.behavior.lock().unwrap() = Behavior::default(); // idle connections also hold it
    }
}

pub fn text(status: u16, data: impl Into<Bytes>) -> Response<Body> {
    let body = Full::new(data.into()).map_err(|never: Infallible| match never {}).boxed_unsync();
    Response::builder().status(status).body(body).unwrap()
}

/// A device.
pub struct Pc {
    pub syncer: Option<Syncer>,
    token: String,
    pub name: String,
    cloud: Arc<Cloud>,
    pub dir: TestDir,
}

impl Deref for Pc {
    type Target = Syncer;
    fn deref(&self) -> &Syncer {
        self.syncer.as_ref().expect("it's closed")
    }
}

impl DerefMut for Pc {
    fn deref_mut(&mut self) -> &mut Syncer {
        self.syncer.as_mut().expect("it's closed")
    }
}

impl Pc {
    /// Links the device again every time: some tests change the database.
    pub fn config(&mut self) -> Config {
        self.token = self.cloud.link(&self.name);
        self.same_config()
    }

    fn same_config(&self) -> Config {
        Config {
            quiet: Duration::ZERO,
            vault: self.cloud.vault.clone(),
            ..Config::new(self.dir.to_path_buf(), Client::plain(self.cloud.addr), self.token.clone(), self.name.clone())
        }
    }

    /// Links the device again to a server that lost its list.
    pub fn relink(&mut self) {
        self.remote.token = self.config().token;
    }

    pub async fn reopen(&mut self) {
        self.reopen_with(false).await;
    }

    /// With or without somebody to ask when too much changes at once.
    pub async fn reopen_with(&mut self, brake: bool) {
        self.syncer.take().unwrap().close().await;
        self.syncer = Some(Syncer::open(Config { brake, ..self.same_config() }).await.unwrap());
    }

    /// Chooses the folders that it doesn't keep.
    pub async fn skip(&mut self, folders: &[&str]) {
        self.syncer.take().unwrap().close().await;
        let skip = folders.iter().map(|&f| f.to_owned()).collect();
        self.syncer = Some(Syncer::open(Config { skip, brake: true, ..self.same_config() }).await.unwrap());
    }

    pub async fn sync(&mut self) {
        for _ in 0..20 {
            if !self.cycle().await.unwrap_or_else(|e| panic!("{}: {e}", self.name)) {
                return;
            }
        }
        panic!("{}: doesn't converge", self.name);
    }

    pub fn full(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.dir.to_path_buf(), |dir, seg| dir.join(seg))
    }

    /// Looks `rel` up ignoring case, as Windows does, and returns the name that already
    /// exists. That way the tests are valid on Linux too.
    pub fn actual(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.dir.to_path_buf(), |dir, seg| {
            let names = fs::read_dir(&dir).into_iter().flatten().filter_map(|e| e.ok()?.file_name().into_string().ok());
            let have = names.into_iter().find(|n| n.to_lowercase() == seg.to_lowercase());
            dir.join(have.as_deref().unwrap_or(seg))
        })
    }

    pub fn write(&self, rel: &str, content: impl AsRef<[u8]>) {
        let full = self.full(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }

    pub fn rm(&self, rel: &str) {
        let full = self.full(rel);
        if full.is_dir() { fs::remove_dir_all(full).unwrap() } else { fs::remove_file(full).unwrap() }
    }

    pub fn mkdir(&self, rel: &str) {
        fs::create_dir_all(self.full(rel)).unwrap();
    }

    pub fn rename(&self, from: &str, to: &str) {
        fs::rename(self.full(from), self.full(to)).unwrap();
    }

    /// Every file and its content.
    pub fn tree(&self) -> BTreeMap<String, String> {
        read(&self.dir, false)
    }

    pub fn everything(&self) -> BTreeMap<String, String> {
        read(&self.dir, true)
    }

    #[track_caller]
    pub fn expect(&self, want: &str) {
        assert_eq!(show(&self.tree()), want, "{}", self.name);
    }

    #[track_caller]
    pub fn expect_trash(&self, content: &str) {
        assert!(read(&self.full(TRASH_DIR), true).values().any(|v| v == content), "{}: {content:?} isn't in the trash", self.name);
    }

    /// The contents of the versions that another device replaced.
    pub fn replaced(&self) -> Vec<Vec<u8>> {
        let mut left = vec![self.full(crate::files::REPLACED_DIR)];
        let mut out = Vec::new();
        while let Some(p) = left.pop() {
            if p.is_dir() { left.extend(fs::read_dir(p).unwrap().map(|e| e.unwrap().path())) } else { out.push(fs::read(p).unwrap()) }
        }
        out
    }

    /// Checks that `rel` holds `current` and that there is a copy with `other`.
    #[track_caller]
    pub fn expect_conflict(&self, rel: &str, current: &str, by: &str, other: &str) {
        let tree = self.tree();
        let (stem, ext) = rel.rsplit_once('.').unwrap();
        let (prefix, suffix) = (format!("{stem} (conflict {by} "), format!(").{ext}"));
        let copy = tree.iter().any(|(k, v)| k.starts_with(&prefix) && k.ends_with(&suffix) && v == other);
        assert!(copy && tree.get(rel).is_some_and(|v| v == current), "{}: both versions weren't kept: {}", self.name, show(&tree));
    }

    /// The folders as they look on the disk.
    pub fn dirs(&self) -> String {
        let mut dirs: Vec<_> = scan(&self.folder.root, &thorough).unwrap().files.into_values().filter(|f| f.is_dir).map(|f| f.path).collect();
        dirs.sort();
        dirs.join(" ")
    }

    pub fn temporaries(&self) -> usize {
        fs::read_dir(self.full(crate::files::TMP_DIR)).unwrap().count()
    }

    pub fn problems(&self) -> Vec<crate::Problem> {
        self.handle().status().problems
    }
}

fn read(base: &Path, keep_meta: bool) -> BTreeMap<String, String> {
    fn walk(dir: &Path, prefix: &str, keep_meta: bool, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            let kind = e.file_type().unwrap();
            if kind.is_symlink() || name.starts_with("state.db") || (name == META_DIR && !keep_meta) {
                continue;
            }
            let rel = format!("{prefix}{name}");
            if kind.is_dir() {
                walk(&e.path(), &format!("{rel}/"), keep_meta, out);
            } else {
                out.insert(rel, String::from_utf8_lossy(&fs::read(e.path()).unwrap()).into_owned());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(base, "", keep_meta, &mut out);
    out
}

pub fn show(tree: &BTreeMap<String, String>) -> String {
    let mut list: Vec<_> = tree.iter().map(|(k, v)| format!("{k}={v}")).collect();
    list.sort();
    list.join("; ")
}

pub async fn sync_all(pcs: &mut [&mut Pc]) {
    for _ in 0..3 {
        for p in pcs.iter_mut() {
            p.sync().await;
        }
    }
}
