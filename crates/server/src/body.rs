use std::io::{self, Read};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body as HttpBody, Frame, Incoming, SizeHint};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, EXPECT, HeaderMap, HeaderValue};
use hyper::{Response, StatusCode};
use rustbox_storage::Content;
use serde::Serialize;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Sleep, sleep};

/// The body of a response.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

/// How much of a file is read at a time.
const CHUNK: u64 = 256 << 10;
/// How long a reply waits for the other side to notice it, if it was still sending.
const LINGER: Duration = Duration::from_millis(500);

fn whole(status: StatusCode, content_type: &'static str, data: Bytes) -> Response<Body> {
    let length = HeaderValue::from(data.len());
    let mut res = Response::new(full(data));
    *res.status_mut() = status;
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    res.headers_mut().insert(CONTENT_LENGTH, length);
    res
}

fn full(data: Bytes) -> Body {
    Full::new(data).map_err(|never| match never {}).boxed_unsync()
}

pub fn empty() -> Body {
    full(Bytes::new())
}

pub fn text(status: StatusCode, message: &'static str) -> Response<Body> {
    whole(status, "text/plain; charset=utf-8", Bytes::from_static(message.as_bytes()))
}

/// A piece of a web page.
pub fn page(status: StatusCode, content_type: &'static str, data: &'static str) -> Response<Body> {
    whole(status, content_type, Bytes::from_static(data.as_bytes()))
}

pub fn json(status: StatusCode, v: &impl Serialize) -> serde_json::Result<Response<Body>> {
    let mut data = serde_json::to_vec(v)?;
    data.push(b'\n');
    Ok(whole(status, "application/json; charset=utf-8", data.into()))
}

/// Sends the first `size` bytes of a content. While one piece travels it reads the next.
pub fn file(file: Content, size: u64) -> Body {
    FileBody { left: Some(size), reading: (size > 0).then(|| read(file, size)) }.boxed_unsync()
}

/// Sends a content to the end, without announcing how long it is.
pub fn stream(file: Content) -> Body {
    FileBody { left: None, reading: Some(read(file, CHUNK)) }.boxed_unsync()
}

struct FileBody {
    /// `None` if it isn't known.
    left: Option<u64>,
    reading: Option<JoinHandle<io::Result<(Bytes, Content)>>>,
}

fn read(mut file: Content, left: u64) -> JoinHandle<io::Result<(Bytes, Content)>> {
    spawn_blocking(move || {
        let mut data = Vec::with_capacity(left.min(CHUNK) as usize);
        (&mut file).take(left.min(CHUNK)).read_to_end(&mut data)?;
        Ok((data.into(), file))
    })
}

impl HttpBody for FileBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        let Some(job) = &mut self.reading else { return Poll::Ready(None) };
        let done = ready!(Pin::new(job).poll(cx));
        self.reading = None;
        let (data, file) = match done.map_err(io::Error::other).flatten() {
            Ok(done) => done,
            Err(err) => {
                // The connection is cut: the other side notices that the size falls short.
                tracing::error!(%err, "couldn't finish reading a content");
                return Poll::Ready(Some(Err(err)));
            }
        };
        match &mut self.left {
            None if data.is_empty() => return Poll::Ready(None),
            None => self.reading = Some(read(file, CHUNK)),
            Some(_) if data.is_empty() => {
                tracing::error!("a content is shorter than recorded");
                return Poll::Ready(Some(Err(io::ErrorKind::UnexpectedEof.into())));
            }
            Some(left) => {
                *left = left.saturating_sub(data.len() as u64);
                self.reading = (*left > 0).then(|| read(file, *left));
            }
        }
        Poll::Ready(Some(Ok(Frame::data(data))))
    }

    fn is_end_stream(&self) -> bool {
        self.left == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.left.map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

/// A body that keeps something alive until it has been sent or the connection is lost.
pub struct Guarded<T> {
    pub body: Body,
    pub _guard: T,
}

impl<T: Unpin> HttpBody for Guarded<T> {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// The body of a request.
pub struct Received {
    body: Incoming,
    /// The other side waits for permission to send it, which the first read gives.
    waiting: bool,
    ended: bool,
}

impl Received {
    pub fn new(headers: &HeaderMap, body: Incoming) -> Self {
        Self { waiting: headers.contains_key(EXPECT), ended: body.is_end_stream(), body }
    }

    /// The next piece, or `None` at the end.
    pub async fn read(&mut self) -> Option<hyper::Result<Bytes>> {
        self.waiting = false;
        while !self.ended {
            match self.body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Some(Ok(data));
                    }
                }
                Some(Err(err)) => {
                    self.ended = true;
                    return Some(Err(err));
                }
                None => self.ended = true,
            }
        }
        None
    }

    /// What is on its way and nobody is going to read.
    pub fn unread(self) -> Option<Incoming> {
        (!self.waiting && !self.ended && !self.body.is_end_stream()).then_some(self.body)
    }
}

/// Sends a reply to someone who is still sending the request, and then discards what
/// arrives for a moment. Closing right away would reset the connection, and the other
/// side could lose the reply: it would see a network failure instead of, say, a conflict.
pub struct Linger {
    reply: Body,
    rest: Incoming,
    until: Pin<Box<Sleep>>,
}

impl Linger {
    /// The size must not be announced: with it, the connection would end right after the reply.
    pub fn new(reply: Body, rest: Incoming) -> Self {
        Self { reply, rest, until: Box::pin(sleep(LINGER)) }
    }
}

impl HttpBody for Linger {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if let Some(frame) = ready!(Pin::new(&mut self.reply).poll_frame(cx)) {
            return Poll::Ready(Some(frame));
        }
        while self.until.as_mut().poll(cx).is_pending() {
            if !matches!(ready!(Pin::new(&mut self.rest).poll_frame(cx)), Some(Ok(_))) {
                break;
            }
        }
        Poll::Ready(None)
    }
}
