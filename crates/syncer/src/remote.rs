//! Requests to the server.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use bytes::{Bytes, BytesMut};
use data_encoding::HEXLOWER;
use http_body_util::BodyExt;
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::header::{AUTHORIZATION, EXPECT, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use rustbox_api::parts::{MAX_ASK, MAX_COUNT, decode_names};
use rustbox_api::{Changes, Entry, ErrorBody, ErrorDetail, StoreInfo, code, header, query, route, valid_sha256};
use rustbox_link::{BASE_URL, Body, Client, HeadTimeout, body};
use rustbox_vault::{Cutter, Name, Sealed, Vault};
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinHandle, spawn_blocking};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::decide::Base;
use crate::fault::Fault;
use crate::files::{Content, Folder, Staged};
use crate::parts::{Cut, Cuts, Old, Recipe, Sending, Source as Local};
use crate::scan::Found;

/// No progress in a transfer.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(60);
pub const JSON_TIMEOUT: Duration = Duration::from_secs(30);
/// No reply yet to the periodic check.
pub const PING_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JSON: usize = 64 << 20;
const MAX_ERROR: usize = 1 << 20;
const EXPECT_ABOVE: i64 = 256 << 10;
/// How much of a file is read at a time.
const CHUNK: u64 = 64 << 10;
/// Up to this size, a file goes and comes whole: finding out what changed isn't worth it.
pub const PARTS_ABOVE: i64 = 1 << 20;
/// How many chunks the server is asked about at once.
const ASK_ABOUT: usize = 64 << 10;
/// With a content in chunks, the server may have to read it again whole before answering:
/// how much it's expected to read per second, at the very least.
const REREAD: u64 = 20 << 20;
/// What the answer may take, apart from that.
const HEAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Pieces that may wait between the network and the disk.
pub const QUEUE: usize = 4;

/// Something on the disk and its hash.
#[derive(Clone, Debug)]
pub struct Cached {
    pub found: Found,
    pub hash: String,
    /// If it was cut when it was read, to send it.
    pub cuts: Option<Arc<Cuts>>,
}

#[derive(Clone)]
pub struct Remote {
    pub client: Client,
    pub token: String,
    /// [`STALL_TIMEOUT`], except in tests.
    pub stall: Duration,
    /// With end-to-end encryption, what the server can't have.
    pub vault: Option<Arc<Vault>>,
    /// The server is this computer: moving contents whole is quicker than finding out what
    /// changed.
    pub nearby: bool,
    /// How the server cuts contents, once it's known.
    pub cutter: Arc<Mutex<Option<Cutter>>>,
    /// Whether the server was asked in advance.
    asked: Arc<AtomicBool>,
    /// Bytes of content sent and received, to show the progress.
    pub moved: Arc<AtomicU64>,
}

impl Remote {
    pub fn new(client: Client, token: String, vault: Option<Arc<Vault>>, nearby: bool) -> Remote {
        Remote { client, token, stall: STALL_TIMEOUT, vault, nearby, cutter: Arc::default(), asked: Arc::default(), moved: Arc::default() }
    }

    /// Sends a request and waits for the head of a successful response.
    pub async fn send(&self, method: Method, route: &str, params: &[(&str, &str)], headers: HeaderMap, body: Body) -> Result<Response<Incoming>, Fault> {
        self.send_within(HEAD_TIMEOUT, method, route, params, headers, body).await
    }

    /// The same, choosing how long the answer may take.
    async fn send_within(
        &self,
        limit: Duration,
        method: Method,
        route: &str,
        params: &[(&str, &str)],
        headers: HeaderMap,
        body: Body,
    ) -> Result<Response<Incoming>, Fault> {
        let uri = format!("{BASE_URL}{route}?{}", query(params.iter().copied()));
        let mut req = Request::builder().method(method).uri(uri).header(AUTHORIZATION, format!("Bearer {}", self.token));
        if let Some(vault) = &self.vault {
            req = req.header(header::VAULT, vault.check());
        }
        let mut req = req.extension(HeadTimeout(limit)).body(body).map_err(anyhow::Error::from)?;
        req.headers_mut().extend(headers);
        let res = self.client.request(req).await.map_err(|e| Fault::Unreachable(e.into()))?;
        if res.status() == StatusCode::OK {
            return Ok(res);
        }
        let status = res.status().as_u16();
        let detail = match read(res, MAX_ERROR, self.stall).await.ok().and_then(|data| serde_json::from_slice::<ErrorBody>(&data).ok()) {
            Some(e) if !e.error.code.is_empty() => e.error,
            _ => {
                let is_unknown = matches!(status, 404 | 405);
                let message = if is_unknown { "the server has an earlier version of Rust Box: update it first" } else { "unexpected response" };
                ErrorDetail { code: "UNEXPECTED".into(), message: message.into() }
            }
        };
        Err(Fault::Server { status, detail })
    }

    pub async fn changes(&self, since: i64) -> Result<Changes, Fault> {
        let since = since.to_string();
        let (alive, sent) = oneshot::channel();
        let ask = async {
            let params = [("since", since.as_str())];
            let request = self.send(Method::GET, route::CHANGES, &params, HeaderMap::new(), Nothing { _alive: alive }.boxed_unsync());
            // An unplugged cable gives no notice: without this shorter limit, the panel
            // would keep saying "Up to date" for half a minute. It only starts once
            // connected, because finding the device at another address may take longer.
            let silent = async {
                let _ = sent.await;
                sleep(PING_TIMEOUT).await;
            };
            let res = tokio::select! {
                res = request => res?,
                () = silent => return Err(too_slow()),
            };
            decode(res, self.stall).await
        };
        let mut page: Changes = timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))?;
        page.changes = page.changes.into_iter().map(|e| self.open(e)).collect::<Result<_, _>>()?;
        Ok(page)
    }

    /// The path as the server knows it.
    pub fn at(&self, path: &str) -> Result<String, Fault> {
        match &self.vault {
            None => Ok(path.to_owned()),
            Some(vault) => vault.path(path).ok_or_else(|| anyhow!("it's inside too many folders").into()),
        }
    }

    /// Turns what the server says about a path into what it means. With end-to-end
    /// encryption, only another device can have written it: a server that alters it is
    /// found out.
    pub fn open(&self, e: Entry) -> Result<Entry, Fault> {
        let Some(vault) = &self.vault else { return Ok(e) };
        let s = vault.open(&e.path, e.version, &e.sealed).context("the server sent something that none of your devices wrote")?;
        if (s.is_dir, s.deleted) != (e.is_dir, e.deleted) || vault.content(&s.hash) != e.sha256 {
            return Err(anyhow!("the server altered what your devices wrote").into());
        }
        Ok(Entry { path: s.path, sha256: s.hash, size: s.size, mtime: s.mtime, sealed: String::new(), ..e })
    }

    /// The entry that a write results in.
    fn written(&self, path: &str, e: Entry) -> Result<Entry, Fault> {
        let e = self.open(e)?;
        if self.vault.is_some() && e.path != path {
            // It was already there, written by a device that uses another case. The server
            // can't tell, so it doesn't warn.
            let detail = ErrorDetail { code: code::VERSION_CONFLICT.into(), message: "the name was changed on another device".into() };
            return Err(Fault::Server { status: StatusCode::CONFLICT.as_u16(), detail });
        }
        Ok(e)
    }

    /// The headers that describe what is written over version `base` of `at`.
    fn describe(&self, at: &str, f: &Cached, base: i64) -> Result<HeaderMap, Fault> {
        let mtime = if f.found.is_dir { 0 } else { f.found.mtime.div_euclid(1_000_000) };
        let hash = if f.found.is_dir { "" } else { &f.hash };
        let mut headers = HeaderMap::new();
        if let Some(vault) = &self.vault {
            let (path, hash) = (f.found.path.clone(), hash.to_owned());
            let sealed = Sealed { version: base + 1, path, is_dir: f.found.is_dir, deleted: false, hash, size: f.found.size, mtime };
            set(&mut headers, header::SEALED, &vault.seal(at, &sealed)?)?;
        } else if !f.found.is_dir {
            set(&mut headers, header::MTIME, &mtime.to_string())?;
        }
        if !f.found.is_dir {
            set(&mut headers, header::SHA256, &self.content(hash))?;
        }
        Ok(headers)
    }

    /// The content as the server knows it.
    fn content(&self, hash: &str) -> String {
        self.vault.as_ref().map_or_else(|| hash.to_owned(), |v| v.content(hash))
    }

    /// How contents have to be cut to find out what the server already has. `None` if it's
    /// an older one, which only takes them whole.
    async fn cutter(&self) -> Result<Option<Cutter>, Fault> {
        if let Some(vault) = &self.vault {
            return Ok(Some(vault.cutter().clone()));
        }
        let known = self.cutter.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if known.is_some() {
            return Ok(known);
        }
        let ask = async { decode(self.send(Method::GET, route::STORE, &[], HeaderMap::new(), body("")).await?, self.stall).await };
        let info: StoreInfo = match timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow())) {
            Err(Fault::Server { status: 404, .. }) => return Ok(None),
            info => info?,
        };
        let key = |text: &str| HEXLOWER.decode(text.as_bytes()).ok()?.try_into().ok();
        let cutter = info.cuts.and_then(|c| Some(Cutter::new(c.seed, key(&c.key)?)));
        self.cutter.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&cutter);
        Ok(cutter)
    }

    /// The same for those that are going to be sent, which are cut as they are read. It never
    /// fails, because it can also be done later, and it asks only once.
    pub async fn cutter_to_send(&self) -> Option<Cutter> {
        if self.nearby && self.vault.is_none() {
            return None;
        }
        let known = self.cutter.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if known.is_some() || (self.vault.is_none() && self.asked.swap(true, Ordering::Relaxed)) {
            return known;
        }
        self.cutter().await.ok().flatten()
    }

    /// Writes a path without sending content: a folder, or a file whose content the
    /// server may already have (if not, `CONTENT_MISSING`).
    pub async fn put(&self, base: i64, f: &Cached) -> Result<Entry, Fault> {
        let kind = if f.found.is_dir { "dir" } else { "link" };
        let at = self.at(&f.found.path)?;
        let params = [("path", at.as_str()), ("baseVersion", &base.to_string()), (kind, "1")];
        let headers = self.describe(&at, f, base)?;
        let ask = async { decode(self.send(Method::PUT, route::CONTENT, &params, headers, body("")).await?, self.stall).await };
        self.written(&f.found.path, timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))?)
    }

    pub async fn delete(&self, e: &Entry) -> Result<Entry, Fault> {
        let at = self.at(&e.path)?;
        let mut headers = HeaderMap::new();
        if let Some(vault) = &self.vault {
            let (path, hash) = (e.path.clone(), if e.is_dir { String::new() } else { e.sha256.clone() });
            let sealed = Sealed { version: e.version + 1, path, is_dir: e.is_dir, deleted: true, hash, size: e.size, mtime: e.mtime };
            set(&mut headers, header::SEALED, &vault.seal(&at, &sealed)?)?;
        }
        let params = [("path", at.as_str()), ("baseVersion", &e.version.to_string())];
        let ask = async { decode(self.send(Method::DELETE, route::CONTENT, &params, headers, body("")).await?, self.stall).await };
        self.open(timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))?)
    }

    /// Sends the file `from` of a folder. If it changed after the hash was computed, the
    /// server rejects the content and the next cycle recomputes it.
    pub async fn upload(&self, folder: Arc<Folder>, from: &str, base: i64, f: &Cached, stop: &CancellationToken) -> Result<Entry, Fault> {
        if (self.vault.is_some() || (f.found.size > PARTS_ABOVE && !self.nearby))
            && let Some(cutter) = self.cutter().await?
        {
            return self.upload_parts(folder, from, base, f, cutter, stop).await;
        }
        let left = f.found.size.unsigned_abs();
        let path = from.to_owned();
        let source = spawn_blocking(move || folder.root.open_file(&path).map(|file| Source { file, left, _folder: folder })).await.map_err(panicked)??;
        self.transmit(HEAD_TIMEOUT, base, f, &[], Some(left), source).await
    }

    /// Sends only the chunks that the server lacks.
    async fn upload_parts(&self, folder: Arc<Folder>, from: &str, base: i64, f: &Cached, cutter: Cutter, stop: &CancellationToken) -> Result<Entry, Fault> {
        let (path, stop, hash, known) = (from.to_owned(), stop.clone(), f.hash.clone(), f.cuts.clone());
        let cut = move || match known {
            Some(cuts) => Cut::again(folder, &path, cuts, hash),
            None => Cut::new(folder, &path, cutter, &stop),
        };
        let cut = spawn_blocking(cut).await.map_err(panicked)??;
        if cut.hash != f.hash {
            return Err(Fault::Changing);
        }
        let limit = HEAD_TIMEOUT + Duration::from_secs(f.found.size.unsigned_abs() / REREAD);
        let (names, cut) = (cut.names(), Arc::new(cut));
        let mut attempt = 0;
        loop {
            attempt += 1;
            // What it had may have been removed or turn out to be damaged. In the end,
            // everything goes. A small file is quicker to send than to ask about.
            let all = attempt == 3 || (attempt == 1 && f.found.size <= PARTS_ABOVE);
            let missing = if all { names.iter().copied().collect() } else { self.missing(&names).await? };
            let sending = Sending::new(cut.clone(), missing, self.vault.clone());
            match self.transmit(limit, base, f, &[("parts", "1")], None, sending).await {
                Err(e) if e.has_code(code::CONTENT_MISSING) && attempt < 3 => {}
                Err(e) if e.has_code(code::HASH_MISMATCH) => {
                    // The server may have started cutting in another way.
                    *self.cutter.lock().unwrap_or_else(PoisonError::into_inner) = None;
                    return Err(e);
                }
                result => return result,
            }
        }
    }

    /// Which of those chunks the server doesn't have.
    async fn missing(&self, names: &[Name]) -> Result<HashSet<Name>, Fault> {
        let mut missing = HashSet::new();
        for some in names.chunks(ASK_ABOUT) {
            let data = body(some.as_flattened().to_vec());
            let ask = async { decode(self.send(Method::POST, route::CHUNKS, &[("missing", "1")], HeaderMap::new(), data).await?, self.stall).await };
            let found: Vec<usize> = timeout(HEAD_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))?;
            missing.extend(found.into_iter().filter_map(|i| some.get(i)));
        }
        Ok(missing)
    }

    /// Sends the content of a file as `feed` hands it over. `size` is known if it goes whole.
    async fn transmit(&self, limit: Duration, base: i64, f: &Cached, more: &[(&str, &str)], size: Option<u64>, feed: impl Feed) -> Result<Entry, Fault> {
        let at = self.at(&f.found.path)?;
        let mut headers = self.describe(&at, f, base)?;
        if f.found.size > EXPECT_ABOVE {
            headers.insert(EXPECT, HeaderValue::from_static("100-continue")); // on a conflict, the body isn't sent
        }
        let (queue, chunks) = mpsc::channel(1);
        let base = base.to_string();
        let params = [&[("path", at.as_str()), ("baseVersion", &base)], more].concat();
        let request = self.send_within(limit, Method::PUT, route::CONTENT, &params, headers, Outgoing { chunks, left: size }.boxed_unsync());
        tokio::pin!(request);
        let sending = pump(feed, queue, self.stall, &self.moved);
        // The server may answer before receiving everything, if it doesn't want it.
        let res = tokio::select! {
            biased;
            res = &mut request => res,
            sent = sending => {
                sent?; // the problem is reading the file, not the connection
                request.await
            }
        };
        self.written(&f.found.path, decode(res?, self.stall).await?)
    }

    /// Leaves the content in a temporary file, already verified. `old` is a local file that
    /// may have part of it, and the version of the server with the same content, if any.
    pub async fn download(&self, folder: Arc<Folder>, e: &Entry, old: Option<(&Cached, Option<i64>)>, stop: &CancellationToken) -> Result<Staged, Fault> {
        let version = old.and_then(|(_, version)| version);
        let old = old.map(|(old, _)| old);
        if let Some(old) = old.filter(|old| !old.found.is_dir && old.found.size.min(e.size) > PARTS_ABOVE)
            && let Some(cutter) = self.cutter().await?
        {
            if let Some(names) = self.names_of(e, version, &old.hash).await? {
                let (within, path, cutter) = (folder.clone(), old.found.path.clone(), cutter.clone());
                let result = match spawn_blocking(move || Old::open(within, &path, cutter, names)).await.map_err(panicked)? {
                    Ok(old) => self.fetch(folder.clone(), &e.path, Some(Local::Told(old))).await,
                    Err(e) => Err(e),
                };
                match result {
                    Err(err) if !matches!(err, Fault::Unreachable(_) | Fault::Canceled) => tracing::info!(path = e.path, %err, "looking for what changed"),
                    result => return result,
                }
            }
            let (within, path, stop) = (folder.clone(), old.found.path.clone(), stop.clone());
            let cut = spawn_blocking(move || Cut::new(within, &path, cutter, &stop)).await.map_err(panicked)?;
            let result = match cut {
                Ok(cut) => self.fetch(folder.clone(), &e.path, Some(Local::Read(cut, old.hash.clone()))).await,
                Err(e) => Err(e),
            };
            match result {
                Err(err) if !matches!(err, Fault::Unreachable(_) | Fault::Canceled) => tracing::info!(path = e.path, %err, "downloading it whole"),
                result => return result,
            }
        }
        self.fetch(folder, &e.path, None).await
    }

    /// The chunks of an earlier version of a file, if the server still has it and it's the
    /// content with that hash.
    async fn names_of(&self, e: &Entry, version: Option<i64>, hash: &str) -> Result<Option<Vec<Name>>, Fault> {
        let Some(version) = version else { return Ok(None) };
        let (at, version) = (self.at(&e.path)?, version.to_string());
        let params = [("path", at.as_str()), ("version", &version), ("parts", "list")];
        let ask = async {
            let res = self.send(Method::GET, route::CONTENT, &params, HeaderMap::new(), body("")).await?;
            if text(&res, header::PARTS).is_empty() || self.received(&at, &res)?.base.hash != hash {
                return Ok(None);
            }
            read_names(&mut res.into_body(), self.stall).await.map(|(names, _)| Some(names))
        };
        match timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow())) {
            Err(e @ Fault::Unreachable(_)) => Err(e),
            Err(_) => Ok(None), // it can do without
            names => names,
        }
    }

    async fn fetch(&self, folder: Arc<Folder>, path: &str, old: Option<Local>) -> Result<Staged, Fault> {
        let at = self.at(path)?;
        let mut params = vec![("path", at.as_str())];
        if old.is_some() {
            params.push(("parts", "list"));
        } else if self.vault.is_some() {
            params.push(("parts", "all"));
        }
        let res = self.send(Method::GET, route::CONTENT, &params, HeaderMap::new(), body("")).await?;
        let parts = text(&res, header::PARTS).to_owned();
        let content = self.received(&at, &res)?;
        let (queue, chunks) = mpsc::channel(QUEUE);
        // If this future is dropped the queue closes without the final `None`, and the
        // task removes what it wrote.
        if parts.is_empty() {
            if self.vault.is_some() {
                return Err(anyhow!("the server sent something that none of your devices wrote").into());
            }
            let writing = spawn_blocking(move || folder.stage(content, chunks));
            let received = receive(res.into_body(), &queue, self.stall, &self.moved).await;
            return finish(queue, received, writing).await;
        }
        let mut body = res.into_body();
        let (names, rest) = read_names(&mut body, self.stall).await?;
        let recipe = Recipe { names, old, vault: self.vault.clone() };
        let missing = recipe.missing();
        let writing = spawn_blocking(move || folder.stage_parts(content, recipe, chunks));
        let receiving = async {
            if parts == "all" {
                let _ = queue.send(Some(rest)).await;
                return receive(body, &queue, self.stall, &self.moved).await;
            }
            for some in missing.chunks(MAX_ASK) {
                let ask = crate::remote::body(some.as_flattened().to_vec());
                let res = self.send(Method::POST, route::CHUNKS, &[], HeaderMap::new(), ask).await?;
                receive(res.into_body(), &queue, self.stall, &self.moved).await?;
            }
            Ok(())
        };
        let received = receiving.await;
        finish(queue, received, writing).await
    }

    /// What the head of a download says about the content.
    pub fn received(&self, at: &str, res: &Response<Incoming>) -> Result<Content, Fault> {
        let mut base = Base { version: text(res, header::VERSION).parse().unwrap_or(0), hash: text(res, header::SHA256).to_owned() };
        if base.version < 1 || !valid_sha256(&base.hash) {
            return Err(anyhow!("the server didn't report a valid version and hash").into());
        }
        let mut mtime = text(res, header::MTIME).parse().unwrap_or(0); // optional
        if let Some(vault) = &self.vault {
            let s = vault.open(at, base.version, text(res, header::SEALED)).context("the server sent something that none of your devices wrote")?;
            if vault.content(&s.hash) != base.hash {
                return Err(anyhow!("the server altered what your devices wrote").into());
            }
            (base.hash, mtime) = (s.hash, s.mtime);
        }
        Ok(Content { base, mtime })
    }
}

/// Waits for whoever writes a download, after telling it whether everything arrived.
async fn finish(queue: mpsc::Sender<Option<Bytes>>, received: Result<(), Fault>, writing: JoinHandle<Result<Staged, Fault>>) -> Result<Staged, Fault> {
    if received.is_ok() {
        let _ = queue.send(None).await;
    }
    drop(queue);
    let staged = writing.await.map_err(panicked)?;
    received?;
    staged
}

pub fn text<'a>(res: &'a Response<Incoming>, name: &str) -> &'a str {
    res.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
}

fn set(headers: &mut HeaderMap, name: &'static str, value: &str) -> Result<(), Fault> {
    headers.insert(HeaderName::from_static(name), HeaderValue::from_str(value).map_err(anyhow::Error::from)?);
    Ok(())
}

/// Reads until `data` has at least `size` bytes.
pub async fn fill(body: &mut Incoming, data: &mut BytesMut, size: usize, stall: Duration) -> Result<(), Fault> {
    while data.len() < size {
        data.extend_from_slice(&next(body, stall).await?.ok_or_else(|| anyhow!("the connection was cut"))?);
    }
    Ok(())
}

/// Reads the list of chunks that a content starts with, and whatever came along with it.
pub async fn read_names(body: &mut Incoming, stall: Duration) -> Result<(Vec<Name>, Bytes), Fault> {
    let mut data = BytesMut::new();
    fill(body, &mut data, 4, stall).await?;
    let count = data.split_to(4).iter().rev().fold(0, |n, b| n << 8 | usize::from(*b));
    if count > MAX_COUNT {
        return Err(anyhow!("the server's response is too long").into());
    }
    fill(body, &mut data, count * 32, stall).await?;
    let names = decode_names(&data.split_to(count * 32)).ok_or_else(|| anyhow!("a name is incomplete"))?;
    Ok((names, data.freeze()))
}

pub fn panicked(e: JoinError) -> Fault {
    Fault::Other(anyhow!("internal failure: {e}"))
}

pub fn too_slow() -> Fault {
    Fault::Unreachable(anyhow!("the server took too long to respond"))
}

pub async fn decode<T: DeserializeOwned>(res: Response<Incoming>, stall: Duration) -> Result<T, Fault> {
    let data = read(res, MAX_JSON, stall).await?;
    Ok(serde_json::from_slice(&data).map_err(|e| anyhow!("the server sent something unreadable: {e}"))?)
}

/// The next piece of a body. A cut connection isn't the same as one that stalls: only
/// the second one is sure to be the network's fault.
async fn next(body: &mut Incoming, stall: Duration) -> Result<Option<Bytes>, Fault> {
    loop {
        let frame = timeout(stall, body.frame()).await.map_err(|_| Fault::Unreachable(anyhow!("the transfer stalled")))?;
        match frame.transpose().map_err(|e| Fault::Other(anyhow::Error::from(e).context("the connection was cut")))?.map(Frame::into_data) {
            None => return Ok(None),
            Some(Ok(data)) => return Ok(Some(data)),
            Some(Err(_)) => {} // trailers
        }
    }
}

async fn read(res: Response<Incoming>, max: usize, stall: Duration) -> Result<Vec<u8>, Fault> {
    let mut body = res.into_body();
    let mut data = Vec::new();
    while let Some(piece) = next(&mut body, stall).await? {
        if data.len() + piece.len() > max {
            return Err(anyhow!("the server's response is too long").into());
        }
        data.extend_from_slice(&piece);
    }
    Ok(data)
}

/// Passes a body on to whoever writes it. If that one gave up, it has its own reasons.
async fn receive(mut body: Incoming, queue: &mpsc::Sender<Option<Bytes>>, stall: Duration, moved: &AtomicU64) -> Result<(), Fault> {
    while let Some(piece) = next(&mut body, stall).await? {
        moved.fetch_add(piece.len() as u64, Ordering::Relaxed);
        if queue.send(Some(piece)).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// The body of a request that has none. It's dropped when the request is on its way.
struct Nothing {
    _alive: oneshot::Sender<()>,
}

impl hyper::body::Body for Nothing {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        true
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(0)
    }
}

/// Where the body of an upload comes from. It blocks.
trait Feed: Send + 'static {
    /// The next piece, or `None` at the end.
    fn read(&mut self) -> Result<Option<Bytes>, Fault>;
}

impl Feed for Sending {
    fn read(&mut self) -> Result<Option<Bytes>, Fault> {
        self.read()
    }
}

/// A file being read to send it.
struct Source {
    file: File,
    left: u64,
    _folder: Arc<Folder>,
}

impl Feed for Source {
    fn read(&mut self) -> Result<Option<Bytes>, Fault> {
        if self.left == 0 {
            return Ok(None);
        }
        let mut data = Vec::with_capacity(self.left.min(CHUNK) as usize);
        (&self.file).take(self.left.min(CHUNK)).read_to_end(&mut data)?;
        if data.is_empty() {
            return Err(Fault::Changing); // it's shorter than it was
        }
        self.left = self.left.saturating_sub(data.len() as u64);
        Ok(Some(data.into()))
    }
}

async fn pump(mut feed: impl Feed, queue: mpsc::Sender<Option<Bytes>>, stall: Duration, moved: &AtomicU64) -> Result<(), Fault> {
    loop {
        let data;
        (feed, data) = spawn_blocking(move || {
            let data = feed.read();
            (feed, data)
        })
        .await
        .map_err(panicked)?;
        let Some(mut data) = data? else {
            let _ = queue.send(None).await;
            return Ok(());
        };
        // In small pieces, so that a slow connection doesn't look like a stalled one.
        while !data.is_empty() {
            let piece = data.split_to(data.len().min(CHUNK as usize));
            let size = piece.len() as u64;
            match timeout(stall, queue.send(Some(piece))).await {
                Ok(Ok(())) => {
                    moved.fetch_add(size, Ordering::Relaxed);
                }
                Ok(Err(_)) => return Ok(()), // nobody is sending it anymore: the response tells why
                Err(_) => return Err(Fault::Unreachable(anyhow!("the transfer stalled"))),
            }
        }
    }
}

/// A body that is handed over in pieces. It ends in `None`.
pub struct Outgoing {
    pub chunks: mpsc::Receiver<Option<Bytes>>,
    /// If the size is known.
    pub left: Option<u64>,
}

impl hyper::body::Body for Outgoing {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if self.is_end_stream() {
            return Poll::Ready(None);
        }
        match (ready!(self.chunks.poll_recv(cx)), &mut self.left) {
            (Some(None), None) => Poll::Ready(None),
            (Some(Some(data)), left) => {
                if let Some(left) = left {
                    *left = left.saturating_sub(data.len() as u64);
                }
                Poll::Ready(Some(Ok(Frame::data(data))))
            }
            // Ending normally would pass off half a file as a whole one.
            _ => Poll::Ready(Some(Err(io::Error::other("the transfer was interrupted")))),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.left.map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}
