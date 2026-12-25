//! Requests to the server.

use std::fs::File;
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use anyhow::anyhow;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::header::{AUTHORIZATION, EXPECT, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use rustbox_api::{Changes, Entry, ErrorBody, ErrorDetail, header, query, route, valid_sha256};
use rustbox_link::{BASE_URL, Body, Client, body};
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, spawn_blocking};
use tokio::time::{sleep, timeout};

use crate::decide::Base;
use crate::fault::Fault;
use crate::files::{Content, Folder, Staged};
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
/// Pieces that may wait between the network and the disk.
const QUEUE: usize = 4;

/// Something on the disk and its hash.
#[derive(Clone, Debug)]
pub struct Cached {
    pub found: Found,
    pub hash: String,
}

#[derive(Clone)]
pub struct Remote {
    pub client: Client,
    pub token: String,
    /// [`STALL_TIMEOUT`], except in tests.
    pub stall: Duration,
}

impl Remote {
    /// Sends a request and waits for the head of a successful response.
    async fn send(&self, method: Method, route: &str, params: &[(&str, &str)], headers: HeaderMap, body: Body) -> Result<Response<Incoming>, Fault> {
        let uri = format!("{BASE_URL}{route}?{}", query(params.iter().copied()));
        let req = Request::builder().method(method).uri(uri).header(AUTHORIZATION, format!("Bearer {}", self.token));
        let mut req = req.body(body).map_err(anyhow::Error::from)?;
        req.headers_mut().extend(headers);
        let res = self.client.request(req).await.map_err(|e| Fault::Unreachable(e.into()))?;
        if res.status() == StatusCode::OK {
            return Ok(res);
        }
        let status = res.status().as_u16();
        let detail = match read(res, MAX_ERROR, self.stall).await.ok().and_then(|data| serde_json::from_slice::<ErrorBody>(&data).ok()) {
            Some(e) if !e.error.code.is_empty() => e.error,
            _ => ErrorDetail { code: "UNEXPECTED".into(), message: "unexpected response".into() },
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
        timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))
    }

    /// Writes a path without sending content: a folder, or a file whose content the
    /// server may already have (if not, `CONTENT_MISSING`).
    pub async fn put(&self, base: i64, f: &Cached) -> Result<Entry, Fault> {
        let kind = if f.found.is_dir { "dir" } else { "link" };
        let params = [("path", f.found.path.as_str()), ("baseVersion", &base.to_string()), (kind, "1")];
        let ask = async { decode(self.send(Method::PUT, route::CONTENT, &params, describe(f)?, body("")).await?, self.stall).await };
        timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))
    }

    pub async fn delete(&self, path: &str, base: i64) -> Result<Entry, Fault> {
        let params = [("path", path), ("baseVersion", &base.to_string())];
        let ask = async { decode(self.send(Method::DELETE, route::CONTENT, &params, HeaderMap::new(), body("")).await?, self.stall).await };
        timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))
    }

    /// Sends a file. If it changed after the hash was computed, the server rejects the
    /// content and the next cycle recomputes it.
    pub async fn upload(&self, folder: Arc<Folder>, base: i64, f: &Cached) -> Result<Entry, Fault> {
        let left = f.found.size.unsigned_abs();
        let path = f.found.path.clone();
        let source = spawn_blocking(move || folder.root.open_file(&path).map(|file| Source { file, left, _folder: folder })).await.map_err(panicked)??;
        let mut headers = describe(f)?;
        if f.found.size > EXPECT_ABOVE {
            headers.insert(EXPECT, HeaderValue::from_static("100-continue")); // on a conflict, the body isn't sent
        }
        let (queue, chunks) = mpsc::channel(1);
        let params = [("path", f.found.path.as_str()), ("baseVersion", &base.to_string())];
        let request = self.send(Method::PUT, route::CONTENT, &params, headers, Outgoing { chunks, left }.boxed_unsync());
        tokio::pin!(request);
        let sending = pump(source, queue, self.stall);
        // The server may answer before receiving everything, if it doesn't want it.
        let res = tokio::select! {
            biased;
            res = &mut request => res,
            sent = sending => {
                sent?; // the problem is reading the file, not the connection
                request.await
            }
        };
        decode(res?, self.stall).await
    }

    /// Leaves the content in a temporary file, already verified.
    pub async fn download(&self, folder: Arc<Folder>, path: &str) -> Result<Staged, Fault> {
        let res = self.send(Method::GET, route::CONTENT, &[("path", path)], HeaderMap::new(), body("")).await?;
        let text = |name| res.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
        let base = Base { version: text(header::VERSION).parse().unwrap_or(0), hash: text(header::SHA256).to_owned() };
        if base.version < 1 || !valid_sha256(&base.hash) {
            return Err(anyhow!("the server didn't report a valid version and hash").into());
        }
        let content = Content { base, mtime: text(header::MTIME).parse().unwrap_or(0) }; // optional
        let (queue, chunks) = mpsc::channel(QUEUE);
        // If this future is dropped the queue closes without the final `None`, and the
        // task removes what it wrote.
        let writing = spawn_blocking(move || folder.stage(content, chunks));
        let received = receive(res.into_body(), queue, self.stall).await;
        let staged = writing.await.map_err(panicked)?;
        received?;
        staged
    }
}

pub fn panicked(e: JoinError) -> Fault {
    Fault::Other(anyhow!("internal failure: {e}"))
}

fn too_slow() -> Fault {
    Fault::Unreachable(anyhow!("the server took too long to respond"))
}

fn describe(f: &Cached) -> Result<HeaderMap, Fault> {
    let mut headers = HeaderMap::new();
    if !f.found.is_dir {
        headers.insert(HeaderName::from_static(header::SHA256), HeaderValue::from_str(&f.hash).map_err(anyhow::Error::from)?);
        headers.insert(HeaderName::from_static(header::MTIME), f.found.mtime.div_euclid(1_000_000).into());
    }
    Ok(headers)
}

async fn decode<T: DeserializeOwned>(res: Response<Incoming>, stall: Duration) -> Result<T, Fault> {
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
async fn receive(mut body: Incoming, queue: mpsc::Sender<Option<Bytes>>, stall: Duration) -> Result<(), Fault> {
    loop {
        let piece = next(&mut body, stall).await?;
        let last = piece.is_none();
        if queue.send(piece).await.is_err() || last {
            return Ok(());
        }
    }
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

/// A file being read to send it.
struct Source {
    file: File,
    left: u64,
    _folder: Arc<Folder>,
}

impl Source {
    fn read(&mut self) -> Result<Bytes, Fault> {
        let mut data = Vec::with_capacity(self.left.min(CHUNK) as usize);
        (&self.file).take(self.left.min(CHUNK)).read_to_end(&mut data)?;
        if data.is_empty() {
            return Err(Fault::Changing); // it's shorter than it was
        }
        self.left = self.left.saturating_sub(data.len() as u64);
        Ok(data.into())
    }
}

async fn pump(mut source: Source, queue: mpsc::Sender<Bytes>, stall: Duration) -> Result<(), Fault> {
    while source.left > 0 {
        let data;
        (source, data) = spawn_blocking(move || {
            let data = source.read();
            (source, data)
        })
        .await
        .map_err(panicked)?;
        match timeout(stall, queue.send(data?)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => break, // nobody is sending it anymore: the response tells why
            Err(_) => return Err(Fault::Unreachable(anyhow!("the transfer stalled"))),
        }
    }
    Ok(())
}

/// The body of an upload.
struct Outgoing {
    chunks: mpsc::Receiver<Bytes>,
    left: u64,
}

impl hyper::body::Body for Outgoing {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if self.is_end_stream() {
            return Poll::Ready(None);
        }
        Poll::Ready(Some(match ready!(self.chunks.poll_recv(cx)) {
            Some(data) => {
                self.left = self.left.saturating_sub(data.len() as u64);
                Ok(Frame::data(data))
            }
            // Ending normally would pass off half a file as a whole one.
            None => Err(io::Error::other("the upload was interrupted")),
        }))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}
