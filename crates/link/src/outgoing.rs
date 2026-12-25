use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use hyper::body::{Body as _, Frame, SizeHint};
use hyper::header::EXPECT;
use hyper::{Request, StatusCode};
use tokio::sync::{oneshot, watch};
use tokio::time::{sleep, timeout};

use crate::Body;

/// How long to wait for the server's permission before sending the body anyway.
const EXPECT_WAIT: Duration = Duration::from_secs(10);

/// What the server said to a request with `Expect: 100-continue`.
#[derive(Clone, Copy, PartialEq)]
enum Reply {
    Waiting,
    Continue,
    /// It already gave the final response: it doesn't want the body.
    Final,
}

/// Follows a request that is on its way.
pub(crate) struct Tracker {
    sent: oneshot::Receiver<()>,
    reply: watch::Sender<Reply>,
}

impl Tracker {
    /// Waits until the whole request has been sent.
    pub async fn sent(&mut self) {
        let _ = (&mut self.sent).await; // it never gets a value: the body just goes away
    }

    /// The final response is here: a body that was waiting for permission isn't sent.
    pub fn answered(&self) {
        advance(&self.reply, Reply::Final);
    }
}

fn advance(reply: &watch::Sender<Reply>, to: Reply) {
    reply.send_if_modified(|now| *now == Reply::Waiting && std::mem::replace(now, to) != to);
}

/// The body of a request on its way. With `Expect: 100-continue` it waits for the
/// server to ask for it: on a conflict, a big file isn't sent for nothing.
pub(crate) struct Outgoing {
    body: Body,
    /// Resolves to whether the body has to be sent.
    permission: Option<Pin<Box<dyn Future<Output = bool> + Send>>>,
    /// Goes away with the body, once it's sent.
    _sent: oneshot::Sender<()>,
}

pub(crate) fn track(req: Request<Body>) -> (Request<Outgoing>, Tracker) {
    let expect = req.headers().get(EXPECT).is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"100-continue")) && !req.body().is_end_stream();
    let (reply, replies) = watch::channel(Reply::Waiting);
    let (alive, sent) = oneshot::channel();
    let mut req = req.map(|body| Outgoing { body, permission: expect.then(|| Box::pin(permission(replies)) as _), _sent: alive });
    if expect {
        let reply = reply.clone();
        hyper::ext::on_informational(&mut req, move |res| {
            if res.status() == StatusCode::CONTINUE {
                advance(&reply, Reply::Continue);
            }
        });
    }
    (req, Tracker { sent, reply })
}

async fn permission(mut replies: watch::Receiver<Reply>) -> bool {
    let refused = match timeout(EXPECT_WAIT, replies.wait_for(|r| *r != Reply::Waiting)).await {
        Ok(Ok(reply)) => *reply == Reply::Final,
        Ok(Err(_)) => true, // nobody is waiting for the response anymore
        Err(_) => false,    // an old server that doesn't know about this
    };
    if refused {
        // Failing cuts the connection, so the response gets time to be read. Usually the
        // server closes it earlier.
        sleep(EXPECT_WAIT).await;
    }
    !refused
}

impl hyper::body::Body for Outgoing {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        if let Some(permission) = &mut self.permission {
            if !ready!(permission.as_mut().poll(cx)) {
                return Poll::Ready(Some(Err(io::Error::other("the server didn't want the content"))));
            }
            self.permission = None;
        }
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
