//! Exposes the HTTP API used by linked devices.

mod body;
mod fail;
mod guests;
mod pieces;
mod query;
#[cfg(test)]
mod tests;

pub use body::Body;
pub use guests::{Guest, PREFIX};

use std::collections::HashMap;
use std::future;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::{ALLOW, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use hyper::http::request::Parts;
use hyper::{Method, Request, Response, StatusCode};
use rustbox_api::{
    Cuts, Device, Entry, FileList, InviteRequest, PairRequest, PairResponse, StoreInfo, code, header, parts, route, valid_client_name, valid_sha256,
};
use rustbox_meta::{Span, Store, Write};
use rustbox_storage::{Content, Disk};
use serde::Serialize;
use serde_json::json;
use time::OffsetDateTime;
use tokio::sync::{mpsc, oneshot};
use tokio::task::spawn_blocking;

use crate::body::{Guarded, Linger, Received};
use crate::fail::{Fail, invalid, not_found};
use crate::guests::Guests;
use crate::pieces::Pieces;
use crate::query::Query;

const CHANGES_PAGE: usize = 1000;
const LIST_LIMIT: usize = 2000;
const VERSIONS_LIMIT: usize = 200;
const ACTIVITY_LIMIT: usize = 50;
const GARBAGE_PAGE: usize = 500;
const MOMENT_PAGE: usize = 500;
/// Longer than the maximum wait between a device's requests.
const CONNECTED_FOR: Duration = Duration::from_secs(40);
const MAX_PAIR_BODY: usize = 4096;
/// Enough to ask about 128 Ki chunks.
const MAX_NAMES_BODY: usize = 4 << 20;
/// How long a link code lasts.
pub const INVITE_TTL: Duration = Duration::from_secs(60 * 60);
/// Pieces of an upload that wait for the disk; when it's full, the network waits.
const UPLOAD_QUEUE: usize = 4;

type Reply = Result<Response<Body>, Fail>;

/// Serves the API on top of a catalog and a content store.
pub struct Server {
    meta: Arc<Store>,
    disk: Disk,
    /// Per device. It's never held during slow work, so async code can lock it.
    presence: Mutex<HashMap<i64, Presence>>,
    /// Contents being written or about to be recorded, and by how many requests. The
    /// cleanup holds it while it removes files: it's only locked from blocking code.
    busy: Mutex<HashMap<String, usize>>,
    /// Prevents two cleanups at once.
    collecting: Mutex<()>,
    /// Links for whoever doesn't have the program.
    guests: Mutex<Guests>,
}

struct Presence {
    last: Instant,
    seen: OffsetDateTime,
    /// Requests in progress: a long upload also counts as connected.
    active: usize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs something slow outside the async threads. It goes on to the end even if the
/// request is cancelled, so whatever it needs has to go inside.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, Fail> + Send + 'static) -> Result<T, Fail> {
    spawn_blocking(f).await.context("background work")?
}

/// Turns a panic into an ordinary failure, so the other side gets a reply.
async fn catch<T>(f: impl Future<Output = Result<T, Fail>>) -> Result<T, Fail> {
    let mut f = pin!(f);
    future::poll_fn(|cx| {
        catch_unwind(AssertUnwindSafe(|| f.as_mut().poll(cx))).unwrap_or_else(|_| Poll::Ready(Err(anyhow!("the request made the program panic").into())))
    })
    .await
}

fn ok(v: &impl Serialize) -> Reply {
    Ok(body::json(StatusCode::OK, v).context("write the reply")?)
}

impl Server {
    pub fn new(meta: Arc<Store>, disk: Disk) -> Arc<Server> {
        Arc::new(Server { meta, disk, presence: Mutex::default(), busy: Mutex::default(), collecting: Mutex::default(), guests: Mutex::default() })
    }

    /// Answers a request. Every failure becomes a response. If the request carries a
    /// `SocketAddr` among its extensions, rejected link attempts are logged with it.
    pub async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        let (head, incoming) = req.into_parts();
        let mut received = Received::new(&head.headers, incoming);
        let mut connected = None;
        let reply = catch(self.route(&head, &mut received, &mut connected)).await;
        let (mut parts, mut body) = reply.unwrap_or_else(|fail| fail.into_response(&head)).into_parts();
        let policy = HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'");
        parts.headers.entry(CONTENT_SECURITY_POLICY).or_insert(policy);
        parts.headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        parts.headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if head.method == Method::HEAD {
            body = body::empty();
        } else if let Some(rest) = received.unread() {
            parts.headers.remove(CONTENT_LENGTH);
            body = Linger::new(body, rest).boxed_unsync();
        }
        // The device is still connected while it receives the reply.
        Response::from_parts(parts, Guarded { body, _guard: connected }.boxed_unsync())
    }

    async fn route(self: &Arc<Self>, head: &Parts, received: &mut Received, connected: &mut Option<Connected>) -> Reply {
        let (method, path) = (head.method.as_str(), head.uri.path());
        if (method, path) == ("POST", route::PAIR) {
            return self.pair(head, received).await;
        }
        if let Some(rest) = path.strip_prefix(PREFIX) {
            return self.visit(head, rest, received).await;
        }
        let device = self.authenticate(head).await?;
        *connected = Some(self.enter(device.id));
        let (s, query) = (self.clone(), Query::parse(head.uri.query().unwrap_or_default()));
        match (method, path) {
            ("GET" | "HEAD", route::CONTENT) => {
                let (entry, file, parts) = blocking(move || s.find(&query)).await?;
                download(&entry, file, parts)
            }
            ("PUT", route::CONTENT) => self.upload(head, &query, device, received).await,
            ("DELETE", route::CONTENT) => {
                let sealed = self.sealed(head)?;
                blocking(move || s.remove(&query, &device, &sealed)).await
            }
            ("POST", route::RESTORE) => blocking(move || s.restore(&query, &device)).await,
            ("GET" | "HEAD", route::VERSIONS) => blocking(move || s.versions(&query)).await,
            ("GET" | "HEAD", route::FILES) => blocking(move || s.files(&query)).await,
            ("GET" | "HEAD", route::TRASH) => blocking(move || ok(&s.meta.trash(LIST_LIMIT)?)).await,
            ("GET" | "HEAD", route::CHANGES) => blocking(move || ok(&s.meta.changes(query.number("since")?, CHANGES_PAGE)?)).await,
            ("GET" | "HEAD", route::STATUS) => blocking(move || s.status()).await,
            ("GET" | "HEAD", route::HISTORY) => blocking(move || s.history(&query)).await,
            ("GET" | "HEAD", route::MOMENT) => blocking(move || s.moment(&query)).await,
            ("POST", route::MOMENT) => blocking(move || s.go_back(&query, &device)).await,
            ("GET" | "HEAD", route::STORE) => self.store(),
            ("POST", route::CHUNKS) => {
                let names = parts::decode_names(&gather(received, MAX_NAMES_BODY).await?).ok_or_else(|| invalid("a name is incomplete"))?;
                blocking(move || s.chunks(&query, &names)).await
            }
            ("POST", route::INVITES) => {
                self.shared()?;
                let data = gather(received, MAX_PAIR_BODY).await?;
                let ask = serde_json::from_slice::<InviteRequest>(&data).ok().filter(|r| r.secret.len() >= 16);
                let ask = ask.ok_or_else(|| invalid("invalid invitation"))?;
                blocking(move || ok(&s.meta.add_invite(&ask.secret, INVITE_TTL).map(|()| json!({}))?)).await
            }
            ("DELETE", route::DEVICES) => {
                self.shared()?;
                let id = query.number("id")?;
                if id == device.id {
                    return Err(invalid("this device can't be unlinked from itself"));
                }
                blocking(move || ok(&s.meta.remove_device(id).map(|()| json!({}))?)).await
            }
            ("DELETE", route::TRASH) => {
                self.shared()?;
                blocking(move || s.empty_trash(&query)).await
            }
            _ => Ok(no_route(path)),
        }
    }

    async fn authenticate(self: &Arc<Self>, head: &Parts) -> Result<Device, Fail> {
        let unauthorized = || Fail::Known(StatusCode::UNAUTHORIZED, code::UNAUTHORIZED, "this device isn't linked".into());
        let token = head.headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        let token = token.ok_or_else(unauthorized)?.to_owned();
        let vault = text_header(head, header::VAULT);
        let s = self.clone();
        blocking(move || match s.meta.authenticate(&token) {
            Err(rustbox_meta::Error::NotFound) => Err(unauthorized()),
            r => {
                s.meta.check_vault(&vault)?;
                Ok(r?)
            }
        })
        .await
    }

    /// Lets through what any device may do only where the server is nobody's computer.
    fn shared(&self) -> Result<(), Fail> {
        if self.meta.sealed() {
            return Ok(());
        }
        Err(Fail::Known(StatusCode::FORBIDDEN, code::INVALID_REQUEST, "that is done from the device that stores the files".into()))
    }

    /// What a device sealed about what it writes. Without end-to-end encryption there is
    /// nothing, and with it there always has to be something.
    fn sealed(&self, head: &Parts) -> Result<String, Fail> {
        if !self.meta.sealed() {
            return Ok(String::new());
        }
        Some(text_header(head, header::SEALED)).filter(|s| !s.is_empty()).ok_or_else(|| invalid("these files are encrypted end to end"))
    }

    fn store(&self) -> Reply {
        let sealed = self.meta.sealed();
        let cutter = self.disk.cutter();
        let cuts = (!sealed).then(|| Cuts { seed: cutter.seed(), key: hex(cutter.key()) });
        ok(&StoreInfo { sealed, cuts })
    }

    /// Hands over some chunks, or tells which ones aren't here.
    fn chunks(&self, query: &Query, names: &[parts::Name]) -> Reply {
        if query.get("missing") == "1" {
            return ok(&self.disk.missing(names)?);
        }
        if names.len() > parts::MAX_ASK {
            return Err(invalid("too many chunks at once"));
        }
        octets(Response::builder().body(body::stream(self.disk.chunks(names)?)))
    }

    fn empty_trash(&self, query: &Query) -> Reply {
        let path = if query.get("all") == "1" { String::new() } else { query.path()? };
        self.meta.empty_trash(&path)?;
        ok(&json!({ "freedBytes": self.collect()? }))
    }

    /// Marks the device as present until the request ends.
    fn enter(self: &Arc<Self>, id: i64) -> Connected {
        self.touch(id, |active| active + 1);
        Connected { server: self.clone(), id }
    }

    fn touch(&self, id: i64, change: impl FnOnce(usize) -> usize) {
        let mut presence = lock(&self.presence);
        let active = change(presence.get(&id).map_or(0, |p| p.active));
        presence.insert(id, Presence { last: Instant::now(), seen: OffsetDateTime::now_utc(), active });
    }

    /// Lists the linked devices and tells which ones are connected. It blocks.
    pub fn devices(&self) -> rustbox_meta::Result<Vec<Device>> {
        let mut list = self.meta.devices()?;
        let presence = lock(&self.presence);
        for d in &mut list {
            if let Some(p) = presence.get(&d.id) {
                d.connected = p.active > 0 || p.last.elapsed() < CONNECTED_FOR;
                d.last_seen = p.seen;
            }
        }
        Ok(list)
    }

    async fn pair(self: &Arc<Self>, head: &Parts, received: &mut Received) -> Reply {
        let bad = || invalid("invalid device name");
        let data = gather(received, MAX_PAIR_BODY).await.map_err(|_| bad())?;
        let req = pair_request(&data).filter(|r| valid_client_name(&r.name)).ok_or_else(bad)?;
        let from = head.extensions.get::<SocketAddr>().map(ToString::to_string).unwrap_or_default();
        let s = self.clone();
        blocking(move || {
            let redeemed = s.meta.redeem(&req.secret, &req.name, &req.vault);
            if let Err(err @ (rustbox_meta::Error::BadInvite | rustbox_meta::Error::NeedsKey | rustbox_meta::Error::Outdated)) = &redeemed {
                tracing::warn!(name = req.name, from, %err, "link attempt rejected");
            }
            let (device, token) = redeemed?;
            tracing::info!(device = device.name, "device linked");
            ok(&PairResponse { name: device.name, token, sealed: s.meta.sealed() })
        })
        .await
    }

    fn files(&self, query: &Query) -> Reply {
        let text = query.get("q");
        if !text.is_empty() {
            return ok(&self.meta.search(&text, LIST_LIMIT)?);
        }
        ok(&self.meta.children(query.folder()?, LIST_LIMIT)?)
    }

    fn versions(&self, query: &Query) -> Reply {
        let files = self.meta.versions(&query.path()?, VERSIONS_LIMIT)?;
        if files.is_empty() {
            return Err(not_found());
        }
        ok(&FileList { files, more: false })
    }

    fn status(&self) -> Reply {
        let mut status = self.meta.summary(ACTIVITY_LIMIT)?;
        status.devices = self.devices()?;
        ok(&status)
    }

    fn history(&self, query: &Query) -> Reply {
        let number = |name| query.get(name).parse::<i64>().ok();
        let days = number("days").filter(|d| (1..=90).contains(d));
        let offset = number("offset").filter(|o| (-24 * 60..=24 * 60).contains(o)); // minutes from UTC
        let (Some(days), Some(offset)) = (days, offset) else { return Err(invalid("invalid period")) };
        let shift = offset * 60;
        let today = (OffsetDateTime::now_utc().unix_timestamp() + shift).div_euclid(24 * 60 * 60);
        ok(&self.meta.history(today - days + 1, shift)?)
    }

    fn span(query: &Query) -> Result<Span, Fail> {
        Ok(Span { to: query.number("to")?, upto: query.number("upto")?, folder: query.folder()?.to_owned() })
    }

    /// What isn't as it was at some moment.
    fn moment(&self, query: &Query) -> Reply {
        let mut span = Self::span(query)?;
        if !query.get("at").is_empty() {
            let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(query.number("at")?) * 1_000_000);
            span.to = self.meta.point(at.map_err(|_| invalid("invalid date"))?)?;
        }
        ok(&self.meta.moment(&span, query.number("after")?, MOMENT_PAGE)?)
    }

    /// Puts everything back as it was. Whoever asks says up to which change they have seen,
    /// so that what came later stays.
    fn go_back(&self, query: &Query, device: &Device) -> Reply {
        if self.meta.sealed() {
            return Err(invalid("these files are encrypted end to end")); // the device writes the versions itself
        }
        let span = Self::span(query)?;
        if span.upto == 0 {
            return Err(invalid("upto is missing"));
        }
        // No cleanup in between: it could remove a content that is about to be used again.
        let _turn = lock(&self.collecting);
        let done = self.meta.go_back(&span, &device.name, |sha| matches!(self.disk.has(sha), Ok(Some(_))))?;
        tracing::info!(device = device.name, to = span.to, folder = span.folder, "went back in time");
        ok(&done)
    }

    /// The current version, or an earlier one with `?version=`, and its content: whole or,
    /// if `?parts=` asks for it and it's possible, in chunks.
    fn find(&self, query: &Query) -> Result<(Entry, Content, Option<&'static str>), Fail> {
        let (path, version) = (query.path()?, query.number("version")?);
        let (entry, file) = if version > 0 { self.open(self.meta.get_version(&path, version)?)? } else { self.open_current(&path)? };
        let chunks = match &*query.get("parts") {
            "list" => "list",
            "all" => "all",
            _ => return Ok((entry, file, None)),
        };
        match file.names()? {
            Some(names) => Ok((entry, file.framed(parts::encode_names(&names), chunks == "all"), Some(chunks))),
            None => Ok((entry, file, None)),
        }
    }

    fn open_current(&self, path: &str) -> Result<(Entry, Content), Fail> {
        let entry = self.meta.get(path)?;
        if entry.deleted { Err(not_found()) } else { self.open(entry) }
    }

    fn open(&self, entry: Entry) -> Result<(Entry, Content), Fail> {
        if entry.is_dir {
            return Err(not_found());
        }
        match self.disk.open(&entry.sha256) {
            Ok(file) => Ok((entry, file)),
            Err(err) => {
                // Metadata without content is a store problem, not a 404.
                tracing::error!(path = entry.path, sha256 = entry.sha256, %err, "content is missing");
                Err(Fail::Known(StatusCode::INTERNAL_SERVER_ERROR, code::INTERNAL, "the server couldn't read the content".into()))
            }
        }
    }

    /// Receives a file. With `?dir=1` it creates a folder, and with `?link=1` it records a
    /// content the server already has, without sending it again.
    async fn upload(self: &Arc<Self>, head: &Parts, query: &Query, device: Device, received: &mut Received) -> Reply {
        let mut put = Write { path: query.path()?, base: query.number("baseVersion")?, client: device.name, ..Write::default() };
        put.sealed = self.sealed(head)?;
        let in_parts = query.get("parts") == "1";
        let s = self.clone();
        if query.get("dir") == "1" {
            put.is_dir = true;
            return blocking(move || ok(&s.meta.put(&put)?)).await;
        }
        put.sha256 = text_header(head, header::SHA256);
        if !valid_sha256(&put.sha256) {
            return Err(invalid("the SHA-256 hash of the content is missing"));
        }
        put.mtime = text_header(head, header::MTIME).parse().unwrap_or(0); // optional
        if query.get("link") == "1" {
            return blocking(move || s.link(put)).await;
        }
        if !in_parts && self.meta.sealed() {
            return Err(invalid("these files are encrypted end to end"));
        }

        // One task writes from beginning to end, so what it holds doesn't depend on this
        // future: if it's dropped, the queue closes without the final `None` and the task
        // undoes everything.
        let (queue, pieces) = mpsc::channel(UPLOAD_QUEUE);
        let (ready, accepted) = oneshot::channel();
        let work = spawn_blocking(move || if in_parts { s.receive_parts(put, ready, pieces) } else { s.receive(put, ready, pieces) });
        feed(received, queue, accepted).await;
        work.await.context("receive a content")?
    }

    fn receive(&self, mut put: Write, ready: oneshot::Sender<()>, mut pieces: mpsc::Receiver<Option<Bytes>>) -> Reply {
        let _hold = self.hold(&put.sha256);
        self.meta.check_put(&put)?;
        let mut upload = self.disk.upload(&put.sha256)?;
        let _ = ready.send(());
        while let Some(data) = pieces.blocking_recv().ok_or_else(|| invalid("request interrupted"))? {
            upload.write(&data)?;
        }
        put.size = upload.finish()?.try_into().context("size of the content")?;
        self.record(&put)
    }

    /// The same for a content that comes in chunks, only those that aren't here. If it's
    /// cut, what arrived is kept for the next attempt.
    fn receive_parts(&self, mut put: Write, ready: oneshot::Sender<()>, pieces: mpsc::Receiver<Option<Bytes>>) -> Reply {
        let _hold = self.hold(&put.sha256);
        self.meta.check_put(&put)?;
        let _ = ready.send(());
        let mut pieces = Pieces::new(pieces);
        let list = pieces.list()?;
        let mut assembly = self.disk.assemble(&put.sha256, &list, self.meta.sealed())?;
        while assembly.left() > 0 {
            if let Err(fail) = pieces.chunk().and_then(|chunk| Ok(assembly.add(&chunk)?)) {
                if let Err(err) = assembly.salvage() {
                    tracing::warn!(%err, "couldn't keep what arrived of a content");
                }
                return Err(fail);
            }
        }
        put.size = assembly.finish()?.try_into().context("size of the content")?;
        self.record(&put)
    }

    fn record(&self, put: &Write) -> Reply {
        let recorded = self.meta.put(put);
        if recorded.is_err() {
            self.leave(&put.sha256); // another upload got there first, for example
        }
        ok(&recorded?)
    }

    /// Lists a content that was stored and nobody will use: nothing else would ever remove it.
    fn leave(&self, sha: &str) {
        if let Err(err) = self.meta.discard(sha) {
            tracing::warn!(sha256 = sha, %err, "couldn't list a leftover content for the cleanup");
        }
    }

    fn link(&self, mut put: Write) -> Reply {
        let _hold = self.hold(&put.sha256);
        let Some(size) = self.disk.has(&put.sha256)? else {
            return Err(Fail::Known(StatusCode::NOT_FOUND, code::CONTENT_MISSING, "the server doesn't have that content".into()));
        };
        put.size = size.try_into().context("size of the content")?;
        ok(&self.meta.put(&put)?)
    }

    fn remove(&self, query: &Query, device: &Device, sealed: &str) -> Reply {
        ok(&self.meta.delete_sealed(&query.path()?, query.number("baseVersion")?, &device.name, sealed)?)
    }

    /// Creates a new version with the content of an earlier one.
    fn restore(&self, query: &Query, device: &Device) -> Reply {
        let path = query.path()?;
        if self.meta.sealed() {
            return Err(invalid("these files are encrypted end to end")); // the device writes the version itself
        }
        let old = self.meta.get_version(&path, query.number("version")?)?;
        if old.is_dir {
            return Err(not_found());
        }
        let _hold = self.hold(&old.sha256);
        if !matches!(self.disk.has(&old.sha256), Ok(Some(_))) {
            return Err(not_found());
        }
        let base = self.meta.get(&path)?.version;
        // New mtime: restoring is a change made today, and programs notice it that way.
        let mtime = OffsetDateTime::now_utc().unix_timestamp_nanos().div_euclid(1_000_000).try_into().unwrap_or(0);
        ok(&self.meta.put(&Write {
            path: old.path,
            base,
            is_dir: false,
            sha256: old.sha256,
            size: old.size,
            mtime,
            client: device.name.clone(),
            sealed: String::new(),
        })?)
    }

    /// Protects a content from the cleanup until it is recorded.
    fn hold(&self, sha: &str) -> Hold<'_> {
        *lock(&self.busy).entry(sha.to_owned()).or_default() += 1;
        Hold { server: self, sha: sha.to_owned() }
    }

    /// What the stored contents take up on the disk. It blocks.
    pub fn stored(&self) -> anyhow::Result<u64> {
        Ok(self.disk.stored()?)
    }

    /// Removes the contents no version uses, after emptying the trash or expiring the
    /// history. Returns how much space it freed. It blocks.
    pub fn collect(&self) -> anyhow::Result<u64> {
        let _turn = lock(&self.collecting);
        let mut after = String::new();
        loop {
            let list = self.meta.garbage(&after, GARBAGE_PAGE)?;
            let Some(last) = list.last() else { break };
            for sha in &list {
                self.collect_one(sha)?;
            }
            after.clone_from(last);
        }
        Ok(self.disk.tidy()?)
    }

    fn collect_one(&self, sha: &str) -> anyhow::Result<()> {
        // While the lock is held no upload can start depending on `sha` between the check
        // and the removal.
        let busy = lock(&self.busy);
        if busy.contains_key(sha) {
            return Ok(()); // the next cleanup will look at it again
        }
        if !self.meta.in_use(sha)?
            && let Err(err) = self.disk.delete(sha)
        {
            tracing::warn!(sha256 = sha, %err, "couldn't free a content, will retry in the next cleanup");
            return Ok(());
        }
        Ok(self.meta.collected(sha)?)
    }
}

/// While it exists, the device counts as connected.
struct Connected {
    server: Arc<Server>,
    id: i64,
}

impl Drop for Connected {
    fn drop(&mut self) {
        self.server.touch(self.id, |active| active.saturating_sub(1));
    }
}

/// While it exists, the cleanup doesn't touch a content.
struct Hold<'a> {
    server: &'a Server,
    sha: String,
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        let mut busy = lock(&self.server.busy);
        if let Some(n) = busy.get_mut(&self.sha) {
            *n -= 1;
            if *n == 0 {
                busy.remove(&self.sha);
            }
        }
    }
}

/// `parts` tells in which way the content is in chunks, if it is.
fn download(entry: &Entry, file: Content, parts: Option<&'static str>) -> Reply {
    let mut res = Response::builder().header(header::SHA256, &entry.sha256).header(header::VERSION, entry.version).header(header::MTIME, entry.mtime);
    if !entry.sealed.is_empty() {
        res = res.header(header::SEALED, &entry.sealed);
    }
    if let Some(parts) = parts {
        return octets(res.header(header::PARTS, parts).body(body::stream(file)));
    }
    let size = u64::try_from(entry.size).unwrap_or(0);
    octets(res.header(CONTENT_LENGTH, size).body(body::file(file, size)))
}

fn octets(res: hyper::http::Result<Response<Body>>) -> Reply {
    let mut res = res.context("write the headers")?;
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    Ok(res)
}

/// A header as text, or "" if it's missing.
fn text_header(head: &Parts, name: &str) -> String {
    head.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned()
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// Passes on what arrives to the task that writes it, once it accepts it: otherwise
/// something large would be received for nothing. The final `None` says that it's whole.
async fn feed(received: &mut Received, queue: mpsc::Sender<Option<Bytes>>, accepted: oneshot::Receiver<()>) {
    if accepted.await.is_err() {
        return;
    }
    loop {
        let piece = match received.read().await {
            Some(Err(_)) => return, // the connection was lost
            piece => piece.and_then(Result::ok),
        };
        let last = piece.is_none();
        if queue.send(piece).await.is_err() || last {
            return; // finished, or the task failed and tells why
        }
    }
}

/// Reads a small body whole. What doesn't fit is left out.
async fn gather(received: &mut Received, limit: usize) -> Result<Vec<u8>, Fail> {
    let mut data = Vec::new();
    while data.len() < limit {
        let Some(piece) = received.read().await else { break };
        data.extend_from_slice(&piece.map_err(|_| invalid("request interrupted"))?);
    }
    data.truncate(limit);
    Ok(data)
}

fn no_route(path: &str) -> Response<Body> {
    let allow = match path {
        route::CONTENT => "DELETE, GET, HEAD, PUT",
        route::RESTORE => "POST",
        route::VERSIONS | route::FILES | route::CHANGES | route::STATUS | route::HISTORY | route::STORE => "GET, HEAD",
        route::TRASH => "DELETE, GET, HEAD",
        route::MOMENT => "GET, HEAD, POST",
        route::CHUNKS | route::INVITES => "POST",
        route::DEVICES => "DELETE",
        _ => return body::text(StatusCode::NOT_FOUND, "404 page not found\n"),
    };
    let mut res = body::text(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed\n");
    res.headers_mut().insert(ALLOW, HeaderValue::from_static(allow));
    res
}

/// Reads a link request as tolerantly as the Go server: it ignores what follows the
/// object, unknown fields and the case of their names; a missing one is empty.
fn pair_request(data: &[u8]) -> Option<PairRequest> {
    let text = String::from_utf8_lossy(data);
    let value = serde_json::Deserializer::from_str(&text).into_iter::<serde_json::Value>().next()?.ok()?;
    let object = value.as_object()?;
    let field = |name: &str| match object.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
        None | Some((_, serde_json::Value::Null)) => Some(String::new()),
        Some((_, v)) => v.as_str().map(str::to_owned),
    };
    Some(PairRequest { secret: field("secret")?, name: field("name")?, vault: field("vault")? })
}
