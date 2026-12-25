use std::error::Error as _;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use std::{io, mem};

use anyhow::{Context as _, anyhow, ensure};
use data_encoding::HEXLOWER_PERMISSIVE;
use hyper::body::Incoming;
use hyper::{Request, Response, Uri};
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::client::legacy::{Client as HttpClient, Error as HttpError};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustbox_api::Fingerprint;
use rustls::pki_types::ServerName;
use socket2::{SockRef, TcpKeepalive};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpStream, lookup_host};
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsConnector;

use crate::discover::{broadcast_targets, discover};
use crate::outgoing::{Outgoing, track};
use crate::tls::{Verify, connector, is_wrong_server};
use crate::{Body, Error};

/// Limit for each address, including DNS and TLS.
const DIAL_TIMEOUT: Duration = Duration::from_secs(4);
/// When a name has several addresses, how long each one has before the next is also
/// tried: a broken IPv6 can't use up the whole time.
const NEXT_ADDRESS: Duration = Duration::from_millis(300);
const DISCOVER_EVERY: Duration = Duration::from_secs(30);
/// The server only confirms after writing to disk.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_HOSTS: usize = 8;

/// Goes in the extensions of a request to wait less than usual for the head of the
/// response. It counts from when the request has been sent, so finding the server and
/// connecting are left out. When it expires, that connection isn't used again.
#[derive(Clone, Copy, Debug)]
pub struct HeadTimeout(pub Duration);

/// What gets called with the server's new list of addresses, to save it. It may block.
pub type Changed = Box<dyn Fn(Vec<String>) + Send + Sync>;

/// Talks only to one server: it tries its known addresses and, if none responds, looks
/// for it on the local network. It reuses connections; clones share them.
#[derive(Clone)]
pub struct Client {
    http: HttpClient<Connector, Outgoing>,
    dialer: Arc<Dialer>,
}

impl Client {
    /// Remembers an already linked server. `fingerprint` is hexadecimal.
    pub fn new(hosts: &[String], fingerprint: &str, changed: Option<Changed>) -> anyhow::Result<Client> {
        let want = HEXLOWER_PERMISSIVE.decode(fingerprint.as_bytes()).ok().and_then(|f| Fingerprint::try_from(f).ok());
        let want = want.context("the server fingerprint is damaged: link this device again")?;
        ensure!(!hosts.is_empty(), "the server address is missing");
        let mut dialer = Dialer::new(hosts, Some(connector(Box::new(move |got| want.ct_eq(got).into()))?));
        dialer.changed = changed;
        dialer.search = Some(Search { fingerprint: want, targets: broadcast_targets });
        Ok(Client::with(dialer))
    }

    /// Talks for the first time to the server that `verify` accepts.
    pub(crate) fn first(hosts: &[String], verify: Verify) -> anyhow::Result<Client> {
        Ok(Client::with(Dialer::new(hosts, Some(connector(verify)?))))
    }

    /// Talks to a server without encryption: only for tests.
    pub fn plain(addr: SocketAddr) -> Client {
        Client::with(Dialer::new(&[addr.to_string()], None))
    }

    fn with(dialer: Dialer) -> Client {
        let dialer = Arc::new(dialer);
        let http = HttpClient::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(52)
            .build(Connector(dialer.clone()));
        Client { http, dialer }
    }

    /// The known addresses; the last one that worked goes first.
    pub(crate) fn hosts(&self) -> Vec<String> {
        self.dialer.known().hosts.clone()
    }

    /// Sends a request whose address starts with [`crate::BASE_URL`] and waits for the
    /// head of the response. It never follows redirects: one would send the key somewhere
    /// nobody configured. With `Expect: 100-continue`, the body is only sent if the server
    /// asks for it, or doesn't say anything for 10 s. The wait for the response only has a
    /// limit once the whole request has been sent: 5 minutes, or [`HeadTimeout`].
    pub async fn request(&self, req: Request<Body>) -> Result<Response<Incoming>, Error> {
        let limit = req.extensions().get().map_or(RESPONSE_TIMEOUT, |HeadTimeout(limit)| *limit);
        let (req, mut tracker) = track(req);
        let too_long = async {
            tracker.sent().await; // sending a big file may take as long as it needs
            sleep(limit).await;
        };
        let res = tokio::select! {
            res = self.http.request(req) => res.map_err(explain)?,
            () = too_long => return Err(Error::Unreachable(anyhow!("the server took too long to respond"))),
        };
        tracker.answered();
        Ok(res)
    }
}

/// Finds the connection failure among the causes.
fn explain(e: HttpError) -> Error {
    let mut cause = e.source();
    while let Some(c) = cause {
        if let Some(failed) = c.downcast_ref::<Failed>() {
            return if failed.wrong_server { Error::WrongServer } else { Error::Unreachable(anyhow!(failed.causes.join("\n"))) };
        }
        cause = c.source();
    }
    Error::Unreachable(e.into())
}

/// No address worked.
#[derive(Debug, Default, thiserror::Error)]
#[error("{}", causes.join("\n"))]
struct Failed {
    /// A different server answered at one of them.
    wrong_server: bool,
    /// Each address with its cause.
    causes: Vec<String>,
}

/// Looks for the server on the local network.
struct Search {
    fingerprint: Fingerprint,
    /// Whom to ask, given the server's port; tests replace it. It blocks.
    targets: fn(u16) -> Vec<SocketAddr>,
}

struct Known {
    /// The last one that worked goes first. Never empty.
    hosts: Vec<String>,
    searched: Option<Instant>,
}

/// Opens connections to a single server.
struct Dialer {
    known: Mutex<Known>,
    tls: Option<TlsConnector>,
    changed: Option<Changed>,
    search: Option<Search>,
}

impl Dialer {
    fn new(hosts: &[String], tls: Option<TlsConnector>) -> Dialer {
        Dialer { known: Mutex::new(Known { hosts: hosts.to_vec(), searched: None }), tls, changed: None, search: None }
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn dial(self: Arc<Self>) -> Result<Stream, Failed> {
        let hosts = self.known().hosts.clone();
        let failed = match self.attempt(&hosts).await {
            Ok(stream) => return Ok(stream),
            Err(failed) => failed,
        };
        let port = hosts.first().and_then(|h| h.rsplit_once(':')).and_then(|(_, port)| port.parse().ok());
        if let (Some(search), Some(port)) = (&self.search, port)
            && self.may_search()
        {
            let targets = search.targets;
            let targets = spawn_blocking(move || targets(port)).await.unwrap_or_default();
            let found = discover(&search.fingerprint, &targets).await;
            if let Ok(stream) = self.attempt(&found).await {
                return Ok(stream);
            }
        }
        Err(failed)
    }

    fn may_search(&self) -> bool {
        let mut known = self.known();
        let may = known.searched.is_none_or(|t| t.elapsed() > DISCOVER_EVERY);
        if may {
            known.searched = Some(Instant::now());
        }
        may
    }

    /// Goes through the addresses in order and remembers the one that works.
    async fn attempt(self: &Arc<Self>, hosts: &[String]) -> Result<Stream, Failed> {
        let mut failed = Failed::default();
        for host in hosts {
            match self.one(host).await {
                Ok(stream) => {
                    self.promote(host).await;
                    return Ok(stream);
                }
                Err(e) => {
                    failed.wrong_server |= is_wrong_server(&e);
                    failed.causes.push(if is_wrong_server(&e) { format!("{host}: {}", Error::WrongServer) } else { format!("{host}: {e}") });
                }
            }
        }
        Err(failed)
    }

    async fn one(&self, host: &str) -> io::Result<Stream> {
        let open = async {
            let tcp = connect(host).await?;
            tcp.set_nodelay(true)?;
            // If the other computer loses power, nobody says the connection is over: this
            // notices in 25 s. The system answers it, so a busy server isn't cut off.
            let keepalive = TcpKeepalive::new().with_time(Duration::from_secs(10)).with_interval(Duration::from_secs(5)).with_retries(3);
            SockRef::from(&tcp).set_tcp_keepalive(&keepalive)?;
            let Some(tls) = &self.tls else { return Ok(Stream(Box::new(tcp))) };
            let name = ServerName::try_from("rustbox.internal").map_err(io::Error::other)?;
            Ok(Stream(Box::new(tls.connect(name, tcp).await?)))
        };
        timeout(DIAL_TIMEOUT, open).await.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "it didn't respond in time")))
    }

    async fn promote(self: &Arc<Self>, host: &str) {
        let next = {
            let mut known = self.known();
            if known.hosts.first().is_some_and(|h| h == host) {
                return;
            }
            let others = mem::take(&mut known.hosts).into_iter().filter(|h| h != host);
            known.hosts = std::iter::once(host.to_owned()).chain(others).take(MAX_HOSTS).collect();
            known.hosts.clone()
        };
        let dialer = self.clone();
        let notify = move || dialer.changed.iter().for_each(|changed| changed(next.clone()));
        if self.changed.is_some()
            && let Err(err) = spawn_blocking(notify).await
        {
            tracing::error!(%err, "the server's new address couldn't be saved");
        }
    }
}

/// Resolves the name and tries its addresses, each one a little after the previous one.
async fn connect(host: &str) -> io::Result<TcpStream> {
    let mut addrs = lookup_host(host).await?.collect::<Vec<_>>().into_iter();
    let mut attempts = JoinSet::new(); // dropping it cancels those left
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the name has no addresses");
    loop {
        if let Some(addr) = addrs.next() {
            attempts.spawn(TcpStream::connect(addr));
        }
        tokio::select! {
            done = attempts.join_next() => match done {
                Some(Ok(Ok(tcp))) => return Ok(tcp),
                Some(Ok(Err(e))) => last = e,
                Some(Err(e)) => last = e.into(),
                None => return Err(last),
            },
            () = sleep(NEXT_ADDRESS), if addrs.len() > 0 => {}
        }
    }
}

/// Lets the HTTP client open connections; the address it asks for is only symbolic.
#[derive(Clone)]
struct Connector(Arc<Dialer>);

impl tower_service::Service<Uri> for Connector {
    type Response = TokioIo<Stream>;
    type Error = Failed;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Failed>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Failed>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Uri) -> Self::Future {
        let dialer = self.0.clone();
        Box::pin(async move { dialer.dial().await.map(TokioIo::new) })
    }
}

trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

/// An open connection, encrypted except in tests.
struct Stream(Box<dyn Duplex>);

impl Connection for Stream {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, data)
    }
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write_vectored(cx, data)
    }
    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bytes::Bytes;
    use http_body_util::{BodyExt, StreamBody};
    use hyper::body::Frame;
    use hyper::{Method, StatusCode};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc;

    use super::*;
    use crate::testserver::{Identity, TestServer, closed_port, identity, text};
    use crate::{BASE_URL, answer, body};

    fn get() -> Request<Body> {
        Request::get(format!("{BASE_URL}/x")).body(body("")).unwrap()
    }

    async fn read(res: Response<Incoming>) -> String {
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    fn client(hosts: &[&str], id: &Identity) -> Client {
        Client::new(&hosts.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>(), &id.hex(), None).unwrap()
    }

    /// Answers with the path and the `Host` header.
    async fn echo(id: &Identity) -> TestServer {
        TestServer::start(id, |req| async move {
            text(StatusCode::OK, format!("{} {}", req.uri(), req.headers().get("host").and_then(|h| h.to_str().ok()).unwrap_or("-")))
        })
        .await
    }

    #[test]
    fn needs_a_fingerprint_and_an_address() {
        let fp = "aB".repeat(32);
        for (hosts, fp, message) in
            [(&["a:1"][..], "abcd", "the server fingerprint is damaged: link this device again"), (&[], &fp, "the server address is missing")]
        {
            let hosts: Vec<String> = hosts.iter().map(|h| (*h).to_owned()).collect();
            assert_eq!(Client::new(&hosts, fp, None).err().unwrap().to_string(), message);
        }
    }

    #[tokio::test]
    async fn reuses_connections() {
        let id = identity();
        let server = echo(&id).await;
        let client = client(&[&server.host], &id);
        for _ in 0..3 {
            assert_eq!(read(client.clone().request(get()).await.unwrap()).await, "/x rustbox.internal");
        }
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn only_talks_to_its_server() {
        let (id, other) = (identity(), identity());
        let (server, impostor) = (echo(&id).await, echo(&other).await);
        let dead = closed_port();
        for hosts in [&[impostor.host.as_str()][..], &[&dead, &impostor.host], &[&impostor.host, &dead]] {
            let r = client(hosts, &id).request(get()).await;
            assert!(matches!(r, Err(Error::WrongServer)), "{hosts:?}: {r:?}");
        }
        let r = client(&[&dead], &id).request(get()).await;
        assert!(matches!(&r, Err(Error::Unreachable(e)) if e.to_string().starts_with(&format!("{dead}: "))), "{r:?}");
        assert_eq!(client(&[&impostor.host, &server.host], &id).request(get()).await.unwrap().status(), 200);
        assert_eq!(impostor.requests.load(Ordering::SeqCst), 0, "the impostor got a request");
    }

    /// The certificate is public: showing it isn't enough, the key has to sign.
    #[tokio::test]
    async fn a_copied_certificate_is_not_enough() {
        let id = identity();
        let thief = Identity { cert: id.cert.clone(), key: identity().key };
        let server = echo(&thief).await;
        let r = client(&[&server.host], &id).request(get()).await;
        assert!(matches!(&r, Err(Error::Unreachable(e)) if e.to_string().contains("BadSignature")), "{r:?}");
        assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn remembers_the_address_that_works() {
        let id = identity();
        let (impostor, server) = (echo(&identity()).await, echo(&id).await);
        let saved = Arc::new(Mutex::new(Vec::new()));
        let (hosts, into) = ([impostor.host.clone(), server.host.clone(), "x.invalid:1".to_owned()], saved.clone());
        let client = Client::new(&hosts, &id.hex(), Some(Box::new(move |h| into.lock().unwrap().push(h)))).unwrap();
        let expected = vec![server.host.clone(), impostor.host.clone(), "x.invalid:1".to_owned()];
        for _ in 0..2 {
            client.request(get()).await.unwrap();
            assert_eq!(client.hosts(), expected);
        }
        assert_eq!(*saved.lock().unwrap(), [expected], "it has to be saved once");
    }

    #[tokio::test]
    async fn searches_the_network() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static TARGET: OnceLock<SocketAddr> = OnceLock::new();
        let id = identity();
        let server = echo(&id).await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        TARGET.set(udp.local_addr().unwrap()).unwrap();
        tokio::spawn(answer(udp, id.fingerprint(), server.port()));

        let search = |fingerprint| {
            let mut dialer = Dialer::new(&[closed_port()], Some(connector(Box::new(move |got| *got == fingerprint)).unwrap()));
            let targets = |_| {
                ASKED.fetch_add(1, Ordering::SeqCst);
                TARGET.get().copied().into_iter().collect()
            };
            dialer.search = Some(Search { fingerprint, targets });
            Client::with(dialer)
        };
        let client = search(id.fingerprint());
        assert_eq!(client.request(get()).await.unwrap().status(), 200);
        assert_eq!(client.hosts()[0], server.host);

        let lost = search([7; 32]);
        for _ in 0..2 {
            assert!(matches!(lost.request(get()).await, Err(Error::Unreachable(_))));
        }
        assert_eq!(ASKED.load(Ordering::SeqCst), 2, "it can't search all the time");
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let id = identity();
        let server = TestServer::start(&id, |_| async {
            let mut res = text(StatusCode::FOUND, "");
            res.headers_mut().insert("location", "https://rustbox.internal/other".parse().unwrap());
            res
        })
        .await;
        assert_eq!(client(&[&server.host], &id).request(get()).await.unwrap().status(), 302);
        assert_eq!(server.requests.load(Ordering::SeqCst), 1);
    }

    /// A body that tells whether anybody asked for it.
    fn watched(data: &'static str) -> (Body, Arc<AtomicUsize>) {
        let polled = Arc::new(AtomicUsize::new(0));
        let count = polled.clone();
        let stream = StreamBody::new(Once(Some(data), count));
        (stream.boxed_unsync(), polled)
    }

    struct Once(Option<&'static str>, Arc<AtomicUsize>);
    impl futures_core::Stream for Once {
        type Item = io::Result<Frame<Bytes>>;
        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(self.0.take().map(|d| Ok(Frame::data(Bytes::from_static(d.as_bytes())))))
        }
    }

    #[tokio::test]
    async fn sends_the_content_only_if_asked() {
        let id = identity();
        let server = TestServer::start(&id, |req| async move {
            if req.uri().path() == "/refused" {
                return text(StatusCode::CONFLICT, "no");
            }
            let data = req.into_body().collect().await.unwrap().to_bytes();
            text(StatusCode::OK, data)
        })
        .await;
        let client = client(&[&server.host], &id);
        for (path, status, answer) in [("/refused", 409, "no"), ("/wanted", 200, "content"), ("/refused", 409, "no")] {
            let (body, polled) = watched("content");
            let req = Request::builder().method(Method::PUT).uri(format!("{BASE_URL}{path}")).header("expect", "100-continue");
            let res = client.request(req.body(body).unwrap()).await.unwrap();
            assert_eq!(res.status(), status);
            assert_eq!(read(res).await, answer);
            assert_eq!(polled.load(Ordering::SeqCst) > 0, status == 200, "{path}");
        }
    }

    /// Waits for the whole request and answers when told.
    async fn slow_server(id: &Identity) -> (TestServer, mpsc::UnboundedReceiver<()>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let server = TestServer::start(id, move |req| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(());
                let _ = req.into_body().collect().await;
                sleep(Duration::from_secs(4 * 60)).await;
                text(StatusCode::OK, "at last")
            }
        })
        .await;
        (server, rx)
    }

    #[tokio::test]
    async fn a_long_upload_is_not_cut() {
        let id = identity();
        let (server, mut arrived) = slow_server(&id).await;
        let client = client(&[&server.host], &id);
        let (tx, mut chunks) = mpsc::unbounded_channel::<io::Result<Frame<Bytes>>>();
        let stream = StreamBody::new(FromFn(move |cx: &mut Context<'_>| chunks.poll_recv(cx)));
        tx.send(Ok(Frame::data(Bytes::from_static(b"a")))).unwrap();
        let req = Request::put(format!("{BASE_URL}/x")).body(stream.boxed_unsync()).unwrap();
        let sending = tokio::spawn(async move { client.request(req).await });
        arrived.recv().await.unwrap();
        tokio::time::pause(); // from here on, waits are skipped
        sleep(Duration::from_secs(60 * 60)).await;
        drop(tx);
        assert_eq!(sending.await.unwrap().unwrap().status(), 200);
    }

    struct FromFn<F>(F);
    impl<T, F: FnMut(&mut Context<'_>) -> Poll<Option<T>> + Unpin> futures_core::Stream for FromFn<F> {
        type Item = T;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
            (self.0)(cx)
        }
    }

    #[tokio::test]
    async fn a_silent_server_is_given_up_on() {
        let id = identity();
        let (tx, mut arrived) = mpsc::unbounded_channel();
        let server = TestServer::start(&id, move |_| {
            let _ = tx.send(());
            std::future::pending()
        })
        .await;
        let client = client(&[&server.host], &id);
        let waiting = tokio::spawn(async move { client.request(get()).await });
        arrived.recv().await.unwrap();
        tokio::time::pause();
        let r = waiting.await.unwrap();
        assert!(matches!(&r, Err(Error::Unreachable(e)) if e.to_string().contains("too long")), "{r:?}");
    }

    /// The unplugged cable: the request goes out and nothing comes back.
    #[tokio::test]
    async fn a_shorter_limit() {
        let id = identity();
        let server = TestServer::start(&id, |req| async move {
            if req.uri().path() == "/silent" {
                std::future::pending::<()>().await;
            }
            text(StatusCode::OK, "")
        })
        .await;
        let client = client(&[&server.host], &id);
        client.request(get()).await.unwrap().into_body().collect().await.unwrap();
        let start = Instant::now();
        let mut req = Request::get(format!("{BASE_URL}/silent")).body(body("")).unwrap();
        req.extensions_mut().insert(HeadTimeout(Duration::from_millis(300)));
        assert!(matches!(client.request(req).await, Err(Error::Unreachable(_))));
        assert!(start.elapsed() >= Duration::from_millis(300) && start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        assert_eq!(server.connections.load(Ordering::SeqCst), 1, "it had to reuse the connection");
        assert_eq!(client.request(get()).await.unwrap().status(), 200);
        assert_eq!(server.connections.load(Ordering::SeqCst), 2, "it went on using the silent connection");
    }

    /// Finding the server isn't part of the limit.
    #[tokio::test]
    async fn a_shorter_limit_leaves_connecting_out() {
        let id = identity();
        let server = echo(&id).await;
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(); // it accepts, but never says anything
        let client = client(&[&silent.local_addr().unwrap().to_string(), &server.host], &id);
        let mut req = get();
        req.extensions_mut().insert(HeadTimeout(Duration::from_secs(1)));
        let start = Instant::now();
        assert_eq!(client.request(req).await.unwrap().status(), 200);
        assert!(start.elapsed() >= DIAL_TIMEOUT);
    }

    /// A server that doesn't know about `Expect` never asks for the content.
    #[tokio::test]
    async fn sends_the_content_if_nobody_says_anything() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Client::plain(listener.local_addr().unwrap());
        let (body, polled) = watched("content");
        let req = Request::put(format!("{BASE_URL}/x")).header("expect", "100-continue").header("content-length", 7).body(body).unwrap();
        let sending = tokio::spawn(async move { client.request(req).await });
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut got = Vec::new();
        while !got.ends_with(b"\r\n\r\n") {
            got.push(tcp.read_u8().await.unwrap());
        }
        sleep(Duration::from_millis(200)).await;
        assert_eq!(polled.load(Ordering::SeqCst), 0, "it didn't wait");
        tokio::time::pause();
        let start = Instant::now();
        let mut content = [0; 7];
        tcp.read_exact(&mut content).await.unwrap();
        assert_eq!(&content, b"content");
        assert!(start.elapsed() <= Duration::from_secs(11), "{:?}", start.elapsed());
        tcp.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await.unwrap();
        assert_eq!(sending.await.unwrap().unwrap().status(), 200);
    }

    #[tokio::test]
    async fn plain_connections() {
        let server = TestServer::start_plain(|_| async { text(StatusCode::OK, "hello") }).await;
        assert_eq!(read(Client::plain(server.host.parse().unwrap()).request(get()).await.unwrap()).await, "hello");
    }
}
