use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustbox_api::Fingerprint;
use rustbox_server::Body;
use rustls::ServerConfig;
use socket2::{Domain, SockRef, Socket, TcpKeepalive, Type};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;

/// Limit for the handshake, and then for the first request to arrive.
const GREETING: Duration = Duration::from_secs(10);
/// How long a connection may go without requests, or take to send the head of one.
const IDLE: Duration = Duration::from_secs(2 * 60);
/// How long requests in progress have to finish when closing.
const GRACE: Duration = Duration::from_secs(3);
const MAX_HEADER: usize = 64 << 10;

/// Answers the requests.
pub(crate) type Handler = Arc<dyn Fn(Request<Incoming>) -> Pin<Box<dyn Future<Output = Response<Body>> + Send>> + Send + Sync>;

/// A server on the network. Dropping it cuts everything.
pub(crate) struct Listening {
    pub port: u16,
    stop: watch::Sender<bool>,
    serving: JoinHandle<()>,
    /// Answers searches on the local network.
    answering: Option<JoinHandle<()>>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.serving.abort();
        self.answering.iter().for_each(JoinHandle::abort);
    }
}

impl Listening {
    pub async fn start(addr: &str, tls: Arc<ServerConfig>, fingerprint: Fingerprint, handler: Handler) -> io::Result<Listening> {
        let listener = bind(addr).await?;
        let local = listener.local_addr()?;
        let port = local.port();
        let mut answering = None;
        if !local.ip().to_canonical().is_loopback() {
            match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await {
                Ok(udp) => answering = Some(tokio::spawn(rustbox_link::answer(udp, fingerprint, port))),
                Err(err) => tracing::warn!(%err, "devices won't be able to find this server if its address changes"),
            }
        }
        let (stop, stopped) = watch::channel(false);
        let serving = tokio::spawn(serve(listener, TlsAcceptor::from(tls), handler, stopped));
        tracing::info!(addr = %local, "server ready");
        Ok(Listening { port, stop, serving, answering })
    }

    /// Stops accepting right away, and returns when there is no connection left.
    pub async fn stop(mut self) {
        if let Some(answering) = &mut self.answering {
            answering.abort();
            let _ = answering.await; // the port has to be free when this returns
        }
        self.stop.send_replace(true);
        let _ = (&mut self.serving).await;
    }
}

async fn bind(addr: &str) -> io::Result<TcpListener> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, format!("{addr:?} isn't an address like ip:port"));
    let (host, port) = parse(addr).ok_or_else(invalid)?;
    if let Some(host) = host {
        return TcpListener::bind((host, port)).await;
    }
    match everywhere(Domain::IPV6, (Ipv6Addr::UNSPECIFIED, port).into()) {
        // On a system without IPv6.
        Err(e) if !matches!(e.kind(), io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied) => {
            everywhere(Domain::IPV4, (Ipv4Addr::UNSPECIFIED, port).into())
        }
        bound => bound,
    }
}

/// `:port` and the unspecified addresses mean every network, IPv4 and IPv6: there is no
/// host.
fn parse(addr: &str) -> Option<(Option<&str>, u16)> {
    let (host, port) = addr.rsplit_once(':')?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let all = host.is_empty() || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_unspecified());
    Some(((!all).then_some(host), port.parse().ok()?))
}

fn everywhere(domain: Domain, addr: SocketAddr) -> io::Result<TcpListener> {
    let socket = Socket::new(domain, Type::STREAM, None)?;
    if domain == Domain::IPV6 {
        socket.set_only_v6(false)?;
    }
    #[cfg(unix)] // on Windows it means something else: sharing the port with anybody
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024)?;
    TcpListener::from_std(socket.into())
}

async fn serve(listener: TcpListener, tls: TlsAcceptor, handler: Handler, mut stop: watch::Receiver<bool>) {
    let mut connections = JoinSet::new(); // dropping it cuts them
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            Some(done) = connections.join_next() => {
                if let Err(err) = done && err.is_panic() {
                    tracing::error!(%err, "a request failed unexpectedly");
                }
            }
            (tcp, from) = accept(&listener) => {
                connections.spawn(greet(tcp, from, tls.clone(), handler.clone(), stop.clone()));
            }
        }
    }
    drop(listener);
    if timeout(GRACE, async { while connections.join_next().await.is_some() {} }).await.is_err() {
        connections.shutdown().await; // whatever was left half done is retried by the device
    }
}

/// Waits for a connection. An error, such as running out of handles or a device that left
/// too soon, can't end the server.
async fn accept(listener: &TcpListener) -> (TcpStream, SocketAddr) {
    let mut wait = Duration::from_millis(5);
    loop {
        match listener.accept().await {
            // On a socket for every network, IPv4 addresses arrive written as IPv6.
            Ok((tcp, from)) => return (tcp, SocketAddr::new(from.ip().to_canonical(), from.port())),
            Err(err) => tracing::warn!(%err, "couldn't accept a connection"),
        }
        sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(1));
    }
}

async fn greet(tcp: TcpStream, from: SocketAddr, tls: TlsAcceptor, handler: Handler, mut stop: watch::Receiver<bool>) {
    let _ = tcp.set_nodelay(true);
    // Without this, a device that vanishes in the middle of a transfer would stay forever.
    let _ = SockRef::from(&tcp).set_tcp_keepalive(&TcpKeepalive::new().with_time(Duration::from_secs(15)).with_interval(Duration::from_secs(15)));
    let stream = tokio::select! {
        done = timeout(GREETING, tls.accept(tcp)) => done.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())),
        _ = stop.changed() => return,
    };
    match stream {
        Ok(stream) => attend(stream, from, handler, stop).await,
        Err(err) => tracing::debug!(%from, %err, "a connection didn't get to be established"),
    }
}

/// Serves one connection until it's over. Transfers have no limit: it would cut the large
/// ones.
async fn attend<S: AsyncRead + AsyncWrite + Unpin>(stream: S, from: SocketAddr, handler: Handler, mut stop: watch::Receiver<bool>) {
    let greeted = AtomicBool::new(false);
    {
        let service = service_fn(|mut req: Request<Incoming>| {
            req.extensions_mut().insert(from); // the log says who paired
            greeted.store(true, Ordering::Relaxed);
            let answer = handler(req);
            async { Ok::<_, Infallible>(answer.await) }
        });
        // For hyper, waiting for the next request is also waiting for its head.
        let http = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(IDLE)
            .max_header_size(MAX_HEADER)
            .serve_connection(TokioIo::new(stream), service);
        let (mut http, mut greeting) = (pin!(http), pin!(sleep(GREETING)));
        let (mut waiting, mut stopping) = (true, false);
        loop {
            tokio::select! {
                done = http.as_mut() => {
                    if let Err(err) = done {
                        tracing::debug!(%from, %err, "a connection was cut");
                    }
                    break;
                }
                () = &mut greeting, if waiting => {
                    if !greeted.load(Ordering::Relaxed) {
                        return;
                    }
                    waiting = false;
                }
                _ = stop.changed(), if !stopping => {
                    stopping = true;
                    http.as_mut().graceful_shutdown();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
    use tokio::time::Instant;

    use super::*;

    /// Answers with the path; `/slow` takes a second and `/stuck` never ends.
    fn handler() -> Handler {
        Arc::new(|req| {
            Box::pin(async move {
                match req.uri().path() {
                    "/slow" => sleep(Duration::from_secs(1)).await,
                    "/stuck" => std::future::pending().await,
                    "/panic" => panic!("on purpose"),
                    _ => {}
                }
                let path = if req.uri().path() == "/from" { format!("{:?}", req.extensions().get::<SocketAddr>()) } else { req.uri().path().to_owned() };
                let body = Full::new(Bytes::from(path));
                Response::new(body.map_err(|never| match never {}).boxed_unsync())
            })
        })
    }

    fn connection() -> (DuplexStream, JoinHandle<()>, watch::Sender<bool>) {
        let (client, server) = duplex(1 << 20);
        let (stop, stopped) = watch::channel(false);
        (client, tokio::spawn(attend(server, ([127, 0, 0, 1], 1).into(), handler(), stopped)), stop)
    }

    /// Reads until `end` shows up, or until the connection closes.
    async fn read_until(stream: &mut DuplexStream, end: &str) -> String {
        let mut got = Vec::new();
        while !String::from_utf8_lossy(&got).contains(end) {
            match stream.read_u8().await {
                Ok(b) => got.push(b),
                Err(_) => break,
            }
        }
        String::from_utf8(got).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn idle_connections_last_two_minutes() {
        let (mut client, _task, _stop) = connection();
        for _ in 0..2 {
            client.write_all(b"GET /a HTTP/1.1\r\nhost: x\r\n\r\n").await.unwrap();
            assert!(read_until(&mut client, "/a").await.starts_with("HTTP/1.1 200"));
            sleep(Duration::from_secs(100)).await; // the device reuses it for up to 90
        }
        let start = Instant::now();
        read_until(&mut client, "never").await;
        assert!(start.elapsed() < Duration::from_secs(25), "it's still open");
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_connection_is_cut() {
        for start in ["", "GET /a HTTP/1.1\r\nhost:"] {
            let (mut client, _task, _stop) = connection();
            client.write_all(start.as_bytes()).await.unwrap();
            let since = Instant::now();
            read_until(&mut client, "never").await;
            assert!(since.elapsed() < Duration::from_secs(12), "{start:?} took {:?}", since.elapsed());
        }
    }

    #[tokio::test]
    async fn tells_who_is_asking() {
        let (mut client, _task, _stop) = connection();
        client.write_all(b"GET /from HTTP/1.1\r\nhost: x\r\n\r\n").await.unwrap();
        assert!(read_until(&mut client, ")").await.ends_with("Some(127.0.0.1:1)"));
    }

    /// A failure in one request can't end the server.
    #[tokio::test]
    async fn a_panic_only_ends_its_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (_stop, stopped) = watch::channel(false);
        let dir = rustbox_testutil::dir();
        let (tls, fp) = crate::identity::identity(&dir).unwrap();
        let _serving = tokio::spawn(serve(listener, TlsAcceptor::from(tls), handler(), stopped));
        let hex: String = fp.iter().map(|b| format!("{b:02x}")).collect();
        let client = rustbox_link::Client::new(&[addr.to_string()], &hex, None).unwrap();
        for (path, ok) in [("/panic", false), ("/a", true)] {
            let req = Request::get(format!("{}{path}", rustbox_link::BASE_URL)).body(rustbox_link::body("")).unwrap();
            assert_eq!(client.request(req).await.is_ok(), ok, "{path}");
        }
        // Neither can someone who doesn't speak TLS.
        let mut odd = TcpStream::connect(addr).await.unwrap();
        odd.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let _ = odd.read_to_end(&mut Vec::new()).await;
        let req = Request::get(format!("{}/b", rustbox_link::BASE_URL)).body(rustbox_link::body("")).unwrap();
        assert!(client.request(req).await.is_ok());
    }

    #[tokio::test]
    async fn huge_headers_are_refused() {
        let (mut client, _task, _stop) = connection();
        let huge = format!("GET /a HTTP/1.1\r\nhost: x\r\nx: {}\r\n\r\n", "a".repeat(MAX_HEADER));
        client.write_all(huge.as_bytes()).await.unwrap();
        assert!(read_until(&mut client, "\r\n").await.contains(" 431 "));
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_waits_for_the_request() {
        let (mut client, task, stop) = connection();
        client.write_all(b"GET /slow HTTP/1.1\r\nhost: x\r\n\r\n").await.unwrap();
        sleep(Duration::from_millis(100)).await;
        stop.send_replace(true);
        assert!(read_until(&mut client, "/slow").await.contains("200 OK"));
        drop(client);
        task.await.unwrap();
    }

    /// Without encryption, to look only at how connections are accepted and closed.
    async fn cut(path: &str) -> (Duration, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (stop, stopped) = watch::channel(false);
        let mut connections = JoinSet::new();
        let (tcp, from) = accept(&listener).await;
        connections.spawn(attend(tcp, from, handler(), stopped));
        client.write_all(format!("GET {path} HTTP/1.1\r\nhost: x\r\n\r\n").as_bytes()).await.unwrap();
        sleep(Duration::from_millis(100)).await;
        stop.send_replace(true);
        let start = Instant::now();
        if timeout(GRACE, connections.join_next()).await.is_err() {
            connections.shutdown().await;
        }
        let mut got = String::new();
        let _ = client.read_to_string(&mut got).await;
        (start.elapsed(), got)
    }

    #[tokio::test]
    async fn stopping_cuts_what_does_not_end() {
        let (took, got) = cut("/stuck").await;
        assert!(took >= GRACE && took < GRACE * 2 && got.is_empty(), "{took:?} {got}");
        let (took, got) = cut("/slow").await;
        assert!(took < GRACE && got.ends_with("/slow"), "{took:?} {got}");
    }

    #[tokio::test]
    async fn addresses() {
        for (addr, expected) in
            [(":0", (None, 0)), ("0.0.0.0:47600", (None, 47600)), ("[::]:1", (None, 1)), ("[::1]:1", (Some("::1"), 1)), ("localhost:1", (Some("localhost"), 1))]
        {
            assert_eq!(parse(addr), Some(expected), "{addr}");
        }
        // The socket for every network also has to take IPv4. Tests can't leave this
        // computer, so it's checked with 127.0.0.1 written as IPv6.
        let both = everywhere(Domain::IPV6, "[::ffff:127.0.0.1]:0".parse().unwrap()).unwrap();
        TcpStream::connect((Ipv4Addr::LOCALHOST, both.local_addr().unwrap().port())).await.unwrap();
        assert_eq!(bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
        for bad in ["", "127.0.0.1", "127.0.0.1:", "127.0.0.1:x", "127.0.0.1:70000"] {
            assert_eq!(bind(bad).await.unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        let taken = bind("127.0.0.1:0").await.unwrap();
        assert_eq!(bind(&taken.local_addr().unwrap().to_string()).await.unwrap_err().kind(), io::ErrorKind::AddrInUse);
    }
}
