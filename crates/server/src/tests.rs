use std::convert::Infallible;
use std::{fs, io};

use data_encoding::HEXLOWER;
use http_body_util::Full;
use hyper::header::{CONNECTION, HeaderMap};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rustbox_api::{Moment, Rewound, Status, query};
use rustbox_storage::Key;
use rustbox_testutil::TestDir;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout};

use super::*;

/// A server on a real connection. The order of the fields is the one they close in.
struct Fixture {
    rt: Runtime,
    s: Arc<Server>,
    addr: SocketAddr,
    /// The key of device "pc1".
    token: String,
    dir: TestDir,
}

fn start() -> Fixture {
    start_as(false)
}

fn start_as(sealed: bool) -> Fixture {
    let dir = rustbox_testutil::dir();
    let meta = Store::open_as(&dir.join("m.db"), sealed).unwrap();
    let (_, token) = meta.add_device("pc1").unwrap();
    let s = Server::new(Arc::new(meta), Disk::new(&dir.join("blobs"), &Key::random()).unwrap());
    let rt = Runtime::new().unwrap();
    let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = s.clone();
    rt.spawn(async move {
        loop {
            let (stream, from) = listener.accept().await.unwrap();
            let s = server.clone();
            let service = service_fn(move |mut req: Request<Incoming>| {
                req.extensions_mut().insert(from);
                let s = s.clone();
                async move { Ok::<_, Infallible>(s.handle(req).await) }
            });
            tokio::spawn(hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service));
        }
    });
    Fixture { rt, s, addr, token, dir }
}

struct Answer {
    what: String,
    status: u16,
    body: String,
    data: Bytes,
    headers: HeaderMap,
}

impl Answer {
    #[track_caller]
    fn expect(self, status: u16, contains: &str) -> Self {
        assert!(self.status == status && self.body.contains(contains), "{}: {} {}; expected {status} with {contains:?}", self.what, self.status, self.body);
        self
    }

    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }
}

type Pairs<'a> = &'a [(&'a str, &'a str)];

impl Fixture {
    /// Sends a request as "pc1", unless `headers` says otherwise.
    fn send(&self, method: &str, route: &str, q: Pairs, body: &str, headers: Pairs) -> Answer {
        self.rt.block_on(self.request(method, route, q, body.as_bytes(), headers))
    }

    fn send_data(&self, method: &str, route: &str, q: Pairs, body: &[u8], headers: Pairs) -> Answer {
        self.rt.block_on(self.request(method, route, q, body, headers))
    }

    async fn request(&self, method: &str, route: &str, q: Pairs<'_>, body: &[u8], headers: Pairs<'_>) -> Answer {
        let uri = format!("{route}?{}", query(q.iter().copied()));
        let mut req = Request::builder().method(method).uri(&uri).header("host", "test").header(CONNECTION, "close");
        if !headers.iter().any(|(k, _)| *k == "authorization") {
            req = req.header(AUTHORIZATION, format!("Bearer {}", self.token));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let io = TokioIo::new(TcpStream::connect(self.addr).await.unwrap());
        let (mut client, connection) = hyper::client::conn::http1::handshake(io).await.unwrap();
        tokio::spawn(connection);
        let res = client.send_request(req.body(Full::new(Bytes::copy_from_slice(body))).unwrap()).await.unwrap();
        let (parts, body) = res.into_parts();
        let data = body.collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&data).into_owned();
        Answer { what: format!("{method} {uri} {headers:?}"), status: parts.status.as_u16(), body, data, headers: parts.headers }
    }

    fn put(&self, q: Pairs, body: &str) -> Answer {
        self.send("PUT", route::CONTENT, q, body, &[(header::SHA256, &sum(body))])
    }

    fn get(&self, route: &str, q: Pairs) -> Answer {
        self.send("GET", route, q, "", &[])
    }

    /// Sends the head of a request written by hand and leaves the connection open.
    async fn raw(&self, method: &str, path: &str, headers: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let head = format!("{method} {}?path={path} HTTP/1.1\r\nhost: test\r\nauthorization: Bearer {}\r\n{headers}\r\n", route::CONTENT, self.token);
        stream.write_all(head.as_bytes()).await.unwrap();
        stream
    }

    fn temporary(&self) -> usize {
        fs::read_dir(self.dir.join("blobs").join("tmp")).unwrap().count()
    }

    fn active(&self) -> usize {
        lock(&self.s.presence).values().map(|p| p.active).sum()
    }
}

fn sum(s: &str) -> String {
    HEXLOWER.encode(&Sha256::digest(s))
}

/// Waits for something that another task is about to do.
#[track_caller]
fn eventually(rt: &Runtime, what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        rt.block_on(async { sleep(Duration::from_millis(10)).await });
    }
    panic!("it never happened: {what}");
}

#[test]
fn auth() {
    let t = start();
    for h in ["", "Bearer ", "Bearer other", &t.token, &format!("Basic {}", t.token)] {
        for route in [route::FILES, route::CHANGES, route::STATUS, route::CONTENT, "/api/nonexistent"] {
            let a = t.send("GET", route, &[], "", &[("authorization", h)]).expect(401, code::UNAUTHORIZED);
            assert_eq!(a.header("www-authenticate"), "Bearer");
        }
    }
    assert!(!t.s.devices().unwrap()[0].connected);
}

#[test]
fn file_lifecycle() {
    let t = start();
    let p = ("path", "docs/año new #1 100%.txt");
    t.put(&[p], "one").expect(200, r#""version":1"#);
    t.put(&[p], "two").expect(409, code::VERSION_CONFLICT);
    let base = ("baseVersion", "1");
    t.send("PUT", route::CONTENT, &[p, base], "two", &[(header::SHA256, &sum("three"))]).expect(422, code::HASH_MISMATCH);
    t.put(&[p, base], "two").expect(200, r#""version":2"#);

    let a = t.get(route::CONTENT, &[p]).expect(200, "two");
    assert_eq!((a.header(header::SHA256), a.header(header::VERSION), a.header("content-length")), (sum("two").as_str(), "2", "3"));
    t.send("DELETE", route::CONTENT, &[p, base], "", &[]).expect(409, code::VERSION_CONFLICT);
    t.send("DELETE", route::CONTENT, &[p, ("baseVersion", "2")], "", &[]).expect(200, r#""isDeleted":true"#);
    t.get(route::CONTENT, &[p]).expect(404, code::NOT_FOUND);
    t.get(route::CONTENT, &[p, ("version", "2")]).expect(200, "two"); // recover from the trash

    let a = t.get(route::STATUS, &[]).expect(200, r#""isConnected":true"#);
    let st: Status = serde_json::from_str(&a.body).unwrap();
    t.get(route::HISTORY, &[("days", "14"), ("offset", "-180")]).expect(200, r#""changed":2,"deleted":1"#);
    assert_eq!((st.activity.len(), st.file_count, st.devices.len()), (3, 0, 1), "{st:?}");
}

#[test]
fn rejects_bad_input() {
    let t = start();
    for p in ["../outside.txt", r"..\outside.txt", "/abs", "C:/x", ".rustbox/state.db", ""] {
        for m in ["GET", "PUT", "DELETE"] {
            t.send(m, route::CONTENT, &[("path", p)], "x", &[(header::SHA256, &sum("x"))]).expect(400, code::INVALID_REQUEST);
        }
    }
    t.send("PUT", route::CONTENT, &[("path", "a")], "x", &[]).expect(400, "the SHA-256 hash of the content is missing");
    t.get(route::CHANGES, &[("since", "-1")]).expect(400, "since must be a non-negative integer");
    t.get(route::FILES, &[("folder", "../x")]).expect(400, code::INVALID_REQUEST);
    let periods: [Pairs; 5] = [
        &[],
        &[("days", "0"), ("offset", "0")],
        &[("days", "9999"), ("offset", "0")],
        &[("days", "7"), ("offset", "99999")],
        &[("days", "7"), ("offset", "-9223372036854775808")],
    ];
    for q in periods {
        t.get(route::HISTORY, q).expect(400, "invalid period");
    }
}

#[test]
fn pairing() {
    let t = start();
    t.s.meta.add_invite("SECRET", Duration::from_secs(3600)).unwrap();
    let pair = |body: &str| t.send("POST", route::PAIR, &[], body, &[("authorization", "")]);
    pair(r#"{"secret":"OTHER","name":"pc2"}"#).expect(403, code::BAD_INVITE);
    pair(r#"{"secret":"SECRET","name":"../x"}"#).expect(400, code::INVALID_REQUEST);
    for bad in
        ["", "null", "[]", "{", r#"{"secret":"SECRET"}"#, r#"{"secret":1,"name":"pc2"}"#, &format!(r#"{}{{"secret":"SECRET","name":"pc2"}}"#, " ".repeat(5000))]
    {
        pair(bad).expect(400, "invalid device name");
    }
    pair(r#"{"name":"pc2"}"#).expect(403, code::BAD_INVITE);
    let a = pair(r#"{"Secret":"SECRET","name":"pc2","new":[1]} and more"#).expect(200, r#""name":"pc2""#);
    let paired: PairResponse = serde_json::from_str(&a.body).unwrap();
    pair(r#"{"secret":"SECRET","name":"pc3"}"#).expect(403, code::BAD_INVITE);
    let auth = format!("Bearer {}", paired.token);
    t.send("GET", route::STATUS, &[], "", &[("authorization", &auth)]).expect(200, "pc2");
    let devices = t.s.devices().unwrap();
    assert!(devices.len() == 2 && devices[1].connected && !devices[0].connected, "{devices:?}");
    t.s.meta.remove_device(devices[1].id).unwrap();
    t.send("GET", route::STATUS, &[], "", &[("authorization", &auth)]).expect(401, code::UNAUTHORIZED);
}

#[test]
fn link_restore_and_collect() {
    let t = start();
    let one = sum("one");
    let link = |path| t.send("PUT", route::CONTENT, &[("path", path), ("link", "1")], "", &[(header::SHA256, &one)]);
    link("a.txt").expect(404, code::CONTENT_MISSING);
    t.send("PUT", route::CONTENT, &[("path", "a.txt")], "one", &[(header::SHA256, &one), (header::MTIME, "1700000000000")])
        .expect(200, r#""mtimeMs":1700000000000"#);
    link("folder/b.txt").expect(200, r#""size":3"#);
    t.send("PUT", route::CONTENT, &[("path", "empty"), ("dir", "1")], "", &[]).expect(200, r#""isDir":true"#);
    t.get(route::CONTENT, &[("path", "empty")]).expect(404, code::NOT_FOUND);
    t.get(route::FILES, &[("folder", "folder")]).expect(200, "folder/b.txt");
    t.get(route::FILES, &[("q", "B.T")]).expect(200, "folder/b.txt");

    let a = ("path", "a.txt");
    let restore = |q: Pairs| t.send("POST", route::RESTORE, q, "", &[]);
    t.put(&[a, ("baseVersion", "1")], "two").expect(200, "");
    restore(&[a, ("version", "1")]).expect(200, r#""version":3"#);
    t.get(route::CONTENT, &[a]).expect(200, "one");
    t.get(route::VERSIONS, &[a]).expect(200, r#""version":2"#);
    t.get(route::VERSIONS, &[("path", "nothing")]).expect(404, code::NOT_FOUND);

    let c = ("path", "c.txt");
    t.put(&[c], "three").expect(200, "");
    t.send("DELETE", route::CONTENT, &[c, ("baseVersion", "1")], "", &[]).expect(200, "");
    t.get(route::TRASH, &[]).expect(200, "c.txt");
    t.s.meta.empty_trash("").unwrap();
    // An upload in progress with that content holds back the cleanup.
    let (hold, second) = (t.s.hold(&sum("three")), t.s.hold(&sum("three")));
    drop(second);
    t.s.collect().unwrap();
    assert_eq!(t.s.disk.has(&sum("three")).unwrap(), Some(5), "cleaned up something in use");
    drop(hold);
    assert!(lock(&t.s.busy).is_empty());
    t.s.collect().unwrap();
    assert_eq!(t.s.disk.has(&sum("three")).unwrap(), None);
    assert_eq!(t.s.collect().unwrap(), 0);
    restore(&[c, ("version", "2")]).expect(404, code::NOT_FOUND);
    t.get(route::CONTENT, &[a, ("version", "2")]).expect(200, "two"); // old versions are still there
}

#[test]
fn methods_and_unknown_routes() {
    let t = start();
    t.put(&[("path", "a")], "hello").expect(200, "");
    let a = t.send("HEAD", route::CONTENT, &[("path", "a")], "", &[]).expect(200, "");
    assert_eq!((a.header("content-length"), a.header(header::SHA256), a.body.as_str()), ("5", sum("hello").as_str(), ""));
    let status = t.send("HEAD", route::STATUS, &[], "", &[]).expect(200, "");
    assert!(status.header("content-length").parse::<u32>().unwrap() > 0 && status.body.is_empty());
    for (method, route, allow) in [
        ("POST", route::CONTENT, "DELETE, GET, HEAD, PUT"),
        ("GET", route::RESTORE, "POST"),
        ("DELETE", route::STATUS, "GET, HEAD"),
        ("PUT", route::FILES, "GET, HEAD"),
    ] {
        assert_eq!(t.send(method, route, &[], "", &[]).expect(405, "Method Not Allowed").header("allow"), allow);
    }
    for (method, route) in [("GET", "/"), ("GET", "/api/nonexistent"), ("GET", route::PAIR), ("GET", "/api/v1/files/")] {
        let a = t.send(method, route, &[], "", &[]).expect(404, "404 page not found");
        assert_eq!(a.header("content-type"), "text/plain; charset=utf-8");
        assert_eq!(a.header("content-security-policy"), "default-src 'none'; frame-ancestors 'none'");
        assert_eq!((a.header("x-content-type-options"), a.header("cache-control")), ("nosniff", "no-store"));
    }
}

/// Large enough to travel in many pieces.
fn large() -> String {
    (0..400_000).map(|i| format!("{i:09}\n")).collect()
}

#[test]
fn large_files() {
    let t = start();
    let data = large();
    t.put(&[("path", "big")], &data).expect(200, &format!(r#""size":{}"#, data.len()));
    let a = t.get(route::CONTENT, &[("path", "big")]);
    assert!(a.status == 200 && a.body == data && a.header("content-length") == data.len().to_string());
    assert!(lock(&t.s.busy).is_empty() && t.temporary() == 0);
}

#[test]
fn same_content_at_once() {
    let t = start();
    let (data, paths) = (large(), ["a", "b", "c", "d"]);
    let hash = sum(&data);
    t.rt.block_on(async {
        let upload = async |path| {
            t.request("PUT", route::CONTENT, &[("path", path)], data.as_bytes(), &[(header::SHA256, &hash)]).await.expect(200, "");
        };
        tokio::join!(upload(paths[0]), upload(paths[1]), upload(paths[2]), upload(paths[3]));
    });
    for path in paths {
        assert!(t.get(route::CONTENT, &[("path", path)]).body == data, "{path}");
    }
    assert!(lock(&t.s.busy).is_empty() && t.temporary() == 0);
}

/// Two devices upload to the same path at once and both are accepted at first. What the
/// loser sent is removed by the cleanup, unless another path uses it.
#[test]
fn losing_upload_leaves_nothing() {
    let t = start();
    let (winner, loser) = ("winner", "loser!");
    for used_elsewhere in [false, true] {
        let path = if used_elsewhere { "b" } else { "a" };
        t.rt.block_on(async {
            let begin = async |data| {
                let head = format!("connection: close\r\nexpect: 100-continue\r\ncontent-length: 6\r\n{}: {}\r\n", header::SHA256, sum(data));
                let mut stream = t.raw("PUT", path, &head).await;
                let mut accepted = *b"HTTP/1.1 100 Continue\r\n\r\n";
                timeout(Duration::from_secs(10), stream.read_exact(&mut accepted)).await.expect("both were accepted").unwrap();
                assert_eq!(&accepted, b"HTTP/1.1 100 Continue\r\n\r\n");
                stream
            };
            let mut streams = [(begin(winner).await, winner, "HTTP/1.1 200"), (begin(loser).await, loser, "HTTP/1.1 409")];
            for (stream, data, status) in &mut streams {
                stream.write_all(data.as_bytes()).await.unwrap();
                let mut got = String::new();
                stream.read_to_string(&mut got).await.unwrap();
                assert!(got.starts_with(*status), "{data}: {got}");
            }
        });
        assert_eq!(t.s.meta.garbage("", 10).unwrap(), [sum(loser)]);
        if used_elsewhere {
            t.put(&[("path", "other")], loser).expect(200, "");
        }
        t.s.collect().unwrap();
        assert_eq!(t.s.disk.has(&sum(loser)).unwrap(), used_elsewhere.then_some(6));
        assert!(t.s.meta.garbage("", 10).unwrap().is_empty());
        t.get(route::CONTENT, &[("path", path)]).expect(200, winner);
    }
    t.get(route::CONTENT, &[("path", "other")]).expect(200, loser);
}

/// A client that vanishes half way leaves nothing behind, not even if what arrived
/// matches the hash: it hadn't said that was all.
#[test]
fn vanishing_client() {
    let t = start();
    let hash = sum("hello");
    let mut seed = 1u32;
    let noise = std::iter::repeat_with(|| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        char::from(b' ' + (seed >> 24) as u8 % 90)
    });
    let large = noise.take(20 << 20).collect(); // enough to reach the disk
    for (length, sent, files) in
        [("content-length: 100000000", large, 1), ("content-length: 6", "hello".into(), 0), ("transfer-encoding: chunked", "5\r\nhello\r\n".to_owned(), 0)]
    {
        let mut stream = t.rt.block_on(t.raw("PUT", "a", &format!("{length}\r\n{}: {hash}\r\n", header::SHA256)));
        t.rt.block_on(stream.write_all(sent.as_bytes())).unwrap();
        eventually(&t.rt, "the upload started", || t.temporary() == files && lock(&t.s.busy).contains_key(&hash));
        assert!(t.active() == 1 && t.s.devices().unwrap()[0].connected);
        assert_eq!(lock(&t.s.busy).get(&hash), Some(&1));
        drop(stream);
        eventually(&t.rt, "the upload was undone", || t.temporary() == 0 && lock(&t.s.busy).is_empty() && t.active() == 0);
        assert_eq!(t.s.disk.has(&hash).unwrap(), None);
        t.get(route::CONTENT, &[("path", "a")]).expect(404, code::NOT_FOUND);
    }
}

/// A device that is downloading something large is connected, even if it takes hours.
#[test]
fn connected_while_downloading() {
    let t = start();
    let data = "x".repeat(32 << 20); // more than what fits in the network buffers
    t.put(&[("path", "big")], &data).expect(200, "");
    eventually(&t.rt, "the upload ended", || t.active() == 0);
    let mut stream = t.rt.block_on(t.raw("GET", "big", "connection: close\r\n"));
    t.rt.block_on(stream.read_exact(&mut [0; 100])).unwrap();
    t.rt.block_on(async { sleep(Duration::from_millis(300)).await });
    lock(&t.s.presence).values_mut().for_each(|p| p.last -= CONNECTED_FOR);
    assert!(t.active() == 1 && t.s.devices().unwrap()[0].connected);
    let mut rest = Vec::new();
    t.rt.block_on(stream.read_to_end(&mut rest)).unwrap();
    assert!(rest.len() > data.len() - 100 && rest.ends_with(b"xxx"));
    eventually(&t.rt, "the download ended", || t.active() == 0);

    let stream = t.rt.block_on(t.raw("GET", "big", "")); // and one that is abandoned
    eventually(&t.rt, "the download started", || t.active() == 1);
    drop(stream);
    eventually(&t.rt, "the download was abandoned", || t.active() == 0);
}

/// Whoever uploads something that is going to be rejected finds out why, instead of
/// having the connection reset.
#[test]
fn early_rejection() {
    let t = start();
    t.put(&[("path", "a")], "one").expect(200, "");
    let data = "x".repeat(4 << 20);
    for _ in 0..5 {
        t.put(&[("path", "a")], &data).expect(409, code::VERSION_CONFLICT);
        t.send("PUT", route::CONTENT, &[("path", "a")], &data, &[("authorization", "")]).expect(401, code::UNAUTHORIZED);
    }
    // One that never finishes sending doesn't hold on to the connection.
    t.rt.block_on(async {
        let mut stream = t.raw("PUT", "a", &format!("content-length: 1000\r\n{}: {}\r\n", header::SHA256, sum("x"))).await;
        let mut got = String::new();
        timeout(Duration::from_secs(10), stream.read_to_string(&mut got)).await.expect("it stays open").unwrap();
        assert!(got.starts_with("HTTP/1.1 409") && got.contains(code::VERSION_CONFLICT), "{got}");
    });
    assert_eq!(t.temporary(), 0);
}

/// Asking before sending: a conflict is known without sending the content.
#[test]
fn expect_continue() {
    let t = start();
    let headers = format!("connection: close\r\nexpect: 100-continue\r\ncontent-length: 5\r\n{}: {}\r\n", header::SHA256, sum("hello"));
    t.rt.block_on(async {
        let mut stream = t.raw("PUT", "a", &headers).await;
        let mut head = [0; 25];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(&head, b"HTTP/1.1 100 Continue\r\n\r\n");
        stream.write_all(b"hello").await.unwrap();
        let mut got = String::new();
        stream.read_to_string(&mut got).await.unwrap();
        assert!(got.starts_with("HTTP/1.1 200"), "{got}");

        let mut stream = t.raw("PUT", "A", &headers).await;
        got.clear();
        stream.read_to_string(&mut got).await.unwrap();
        assert!(got.starts_with("HTTP/1.1 409"), "{got}");
    });
}

#[test]
fn missing_content() {
    let t = start();
    t.put(&[("path", "a")], "hello").expect(200, "");
    let folder = fs::read_dir(t.dir.join("blobs").join("packs")).unwrap().next().unwrap().unwrap().path();
    let file = fs::read_dir(folder).unwrap().next().unwrap().unwrap().path();
    fs::write(&file, "he").unwrap(); // damaged: the size falls short, so it can't pass for good
    t.rt.block_on(async {
        let mut stream = t.raw("GET", "a", "connection: close\r\n").await;
        let mut got = Vec::new();
        let _: io::Result<usize> = stream.read_to_end(&mut got).await;
        assert!(!got.ends_with(b"hello"));
    });
    fs::remove_file(file).unwrap();
    t.get(route::CONTENT, &[("path", "a")]).expect(500, "the server couldn't read the content");
    t.put(&[("path", "b")], "hello").expect(200, "");
    t.get(route::CONTENT, &[("path", "a")]).expect(200, "hello"); // sending it again repaired it
}

#[test]
fn a_panic_is_a_failure() {
    let rt = Runtime::new().unwrap();
    rt.block_on(async {
        let failed = |r: Reply| matches!(r, Err(Fail::Internal(_)));
        assert!(failed(catch(async { panic!("on purpose") }).await));
        assert!(failed(
            catch(async {
                sleep(Duration::from_millis(1)).await;
                panic!("on purpose")
            })
            .await
        ));
        assert!(failed(blocking(|| panic!("on purpose")).await));
    });
}

/// An upload in chunks: the list and those that come.
fn in_parts(chunks: &[(parts::Name, &[u8], bool)]) -> Vec<u8> {
    let list: Vec<_> = chunks.iter().map(|(name, _, comes)| (*name, *comes)).collect();
    let mut out = parts::encode_list(&list);
    for (_, data, _) in chunks.iter().filter(|c| c.2) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(*data);
    }
    out
}

#[test]
fn only_the_chunks_that_changed() {
    let t = start();
    let info: StoreInfo = serde_json::from_str(&t.get(route::STORE, &[]).expect(200, "").body).unwrap();
    let cutter = t.s.disk.cutter();
    assert_eq!(info, StoreInfo { sealed: false, cuts: Some(Cuts { seed: cutter.seed(), key: HEXLOWER.encode(cutter.key()) }) });

    let (one, two) = ("one".repeat(1000), "two".repeat(1000));
    t.put(&[("path", "one")], &one).expect(200, "");
    let names = [cutter.name(one.as_bytes()), cutter.name(two.as_bytes())];
    let ask = |q: Pairs, names: &[parts::Name]| t.send_data("POST", route::CHUNKS, q, names.as_flattened(), &[]);
    assert_eq!(ask(&[("missing", "1")], &names).expect(200, "").body, "[1]\n");
    ask(&[], &names).expect(404, code::CONTENT_MISSING);
    let one_framed = [&3000u32.to_le_bytes()[..], one.as_bytes()].concat();
    assert_eq!(ask(&[], &names[..1]).expect(200, "").data, one_framed);
    ask(&[], &vec![names[0]; parts::MAX_ASK + 1]).expect(400, "too many");
    t.send_data("POST", route::CHUNKS, &[], &[1; 33], &[]).expect(400, "incomplete");

    let whole = [one.as_str(), &two, &one].concat();
    let q = [("path", "a"), ("parts", "1")];
    let put = |body: &[u8], sha: &str| t.send_data("PUT", route::CONTENT, &q, body, &[(header::SHA256, sha)]);
    let (o, w) = ((names[0], one.as_bytes(), false), (names[1], two.as_bytes()));
    put(&in_parts(&[o, (w.0, w.1, false), o]), &sum(&whole)).expect(404, code::CONTENT_MISSING);
    let good = in_parts(&[o, (w.0, w.1, true), o]);
    put(&good, &sum("other")).expect(422, code::HASH_MISMATCH);
    put(&in_parts(&[o, (w.0, b"altered", true), o]), &sum(&whole)).expect(422, code::HASH_MISMATCH);
    put(&good[..good.len() - 1], &sum(&whole)).expect(400, "incomplete");
    put(&good[..3], &sum(&whole)).expect(400, "incomplete");
    put(&u32::MAX.to_le_bytes(), &sum(&whole)).expect(400, "too many chunks");
    put(&[&parts::encode_list(&[(w.0, true)])[..], &u32::MAX.to_le_bytes()].concat(), &sum(&whole)).expect(400, "too large");
    put(&good, &sum(&whole)).expect(200, r#""size":9000"#);
    t.get(route::CONTENT, &[("path", "a")]).expect(200, &whole);
    assert_eq!((t.temporary(), lock(&t.s.busy).len()), (0, 0));

    // And back: only the names, or everything without repeating.
    let list = parts::encode_names(&[names[0], names[1], names[0]]);
    let a = t.get(route::CONTENT, &[("path", "a"), ("parts", "list")]);
    assert_eq!((a.header(header::PARTS), a.header(header::SHA256), &a.data[..]), ("list", sum(&whole).as_str(), &list[..]));
    let a = t.get(route::CONTENT, &[("path", "a"), ("parts", "all")]);
    let two_framed = [&3000u32.to_le_bytes()[..], two.as_bytes()].concat();
    assert_eq!((a.header(header::PARTS), &a.data[..]), ("all", &[&list[..], &one_framed, &two_framed].concat()[..]));
}

/// If the connection is cut, what arrived counts for the next attempt.
#[test]
fn an_interrupted_upload_in_parts() {
    let t = start();
    let (one, two) = ("one".repeat(1000), "two".repeat(1000));
    let names = [&one, &two].map(|c| t.s.disk.cutter().name(c.as_bytes()));
    let body = in_parts(&[(names[0], one.as_bytes(), true), (names[1], two.as_bytes(), true)]);
    let sha = sum(&[one.as_str(), &two].concat());
    t.rt.block_on(async {
        let mut stream = t.raw("PUT", "a&parts=1", &format!("{}: {sha}\r\ncontent-length: {}\r\n", header::SHA256, body.len())).await;
        stream.write_all(&body[..body.len() - 10]).await.unwrap();
        sleep(Duration::from_millis(100)).await;
    });
    // Not that it's over: with a busy computer, it may not have begun yet.
    eventually(&t.rt, "what arrived is kept", || t.s.disk.missing(&names).unwrap() == [1]);
    eventually(&t.rt, "the upload is over", || lock(&t.s.busy).is_empty());
    t.get(route::CONTENT, &[("path", "a")]).expect(404, "");
}

#[test]
fn encrypted_end_to_end() {
    let t = start_as(true);
    let secret = "S".repeat(16);
    let pair = |vault: &str| {
        let body = serde_json::to_string(&PairRequest { secret: secret.clone(), name: "pc".into(), vault: vault.into() }).unwrap();
        t.send("POST", route::PAIR, &[], &body, &[("authorization", "")])
    };
    t.s.meta.add_invite(&secret, INVITE_TTL).unwrap();
    pair("").expect(403, "update Rust Box");
    let paired: PairResponse = serde_json::from_str(&pair("key").expect(200, "").body).unwrap();
    assert!(paired.sealed);
    let auth = format!("Bearer {}", paired.token);
    let send = |method: &str, route: &str, q: Pairs, body: &[u8], more: Pairs| {
        t.send_data(method, route, q, body, &[&[("authorization", auth.as_str()), (header::VAULT, "key")], more].concat())
    };
    t.send("GET", route::STATUS, &[], "", &[("authorization", &auth)]).expect(403, code::NEEDS_KEY);
    t.send("GET", route::STATUS, &[], "", &[("authorization", &auth), (header::VAULT, "other")]).expect(403, code::NEEDS_KEY);
    assert_eq!(send("GET", route::STORE, &[], b"", &[]).expect(200, "").body, "{\"isSealed\":true,\"cuts\":null}\n");

    // Another device: registered by the first one, and only with the same key.
    send("POST", route::INVITES, &[], br#"{"secret":"short"}"#, &[]).expect(400, "");
    send("POST", route::INVITES, &[], format!(r#"{{"secret":"{secret}"}}"#).as_bytes(), &[]).expect(200, "{}");
    pair("other").expect(403, code::NEEDS_KEY);
    pair("key").expect(200, "pc 2");
    let id = |name: &str| t.s.meta.devices().unwrap().iter().find(|d| d.name == name).unwrap().id.to_string();
    send("DELETE", route::DEVICES, &[("id", &id("pc 2"))], b"", &[]).expect(200, "{}");
    send("DELETE", route::DEVICES, &[("id", &id("pc"))], b"", &[]).expect(400, "itself");

    let sha = sum("whatever");
    let (sha_header, sealed) = ((header::SHA256, sha.as_str()), (header::SEALED, "secret name"));
    let body = in_parts(&[([1; 32], b"unreadable", true)]);
    let put = |q: Pairs, headers: Pairs| send("PUT", route::CONTENT, q, &body, headers);
    put(&[("path", "d/f"), ("parts", "1")], &[sha_header]).expect(400, "end to end");
    put(&[("path", "d/f")], &[sha_header, sealed]).expect(400, "end to end");
    put(&[("path", "d/f"), ("parts", "1")], &[sha_header, sealed]).expect(409, code::FOLDER_MISSING);
    send("PUT", route::CONTENT, &[("path", "d"), ("dir", "1")], b"", &[sealed]).expect(200, "secret name");
    put(&[("path", "d/f"), ("parts", "1")], &[sha_header, sealed]).expect(200, r#""size":10"#);
    let a = send("GET", route::CONTENT, &[("path", "d/f"), ("parts", "all")], b"", &[]).expect(200, "unreadable");
    assert_eq!((a.header(header::SEALED), a.header(header::PARTS)), ("secret name", "all"));
    send("POST", route::RESTORE, &[("path", "d/f"), ("version", "1")], b"", &[]).expect(400, "");
    send("DELETE", route::CONTENT, &[("path", "d/f"), ("baseVersion", "1")], b"", &[]).expect(400, "");
    send("DELETE", route::CONTENT, &[("path", "d/f"), ("baseVersion", "1")], b"", &[(header::SEALED, "gone")]).expect(200, "gone");
    send("DELETE", route::TRASH, &[], b"", &[]).expect(400, "");
    assert_eq!(send("DELETE", route::TRASH, &[("all", "1")], b"", &[]).expect(200, "freedBytes").status, 200);
    assert_eq!(t.s.disk.stored().unwrap(), 0);
}

/// Where the files belong to somebody's computer, the rest can't manage it.
#[test]
fn only_the_owner_manages() {
    let t = start();
    for (method, route, q) in [("POST", route::INVITES, &[][..]), ("DELETE", route::DEVICES, &[("id", "1")][..]), ("DELETE", route::TRASH, &[("all", "1")][..])]
    {
        t.send(method, route, q, r#"{"secret":"0123456789abcdef"}"#, &[]).expect(403, "stores the files");
    }
}

#[test]
fn back_to_a_moment() {
    let f = start();
    f.put(&[("path", "a.txt")], "one").expect(200, "");
    f.put(&[("path", "d/b.txt")], "keep").expect(200, "");
    let now: Moment = serde_json::from_str(&f.get(route::MOMENT, &[]).expect(200, "").body).unwrap();
    f.put(&[("path", "a.txt"), ("baseVersion", "1")], "two").expect(200, "");
    f.send("DELETE", route::CONTENT, &[("path", "d/b.txt"), ("baseVersion", "1")], "", &[]).expect(200, "");
    f.put(&[("path", "new.txt")], "three").expect(200, "");

    let to = now.upto.to_string();
    let seen: Moment = serde_json::from_str(&f.get(route::MOMENT, &[("to", &to)]).expect(200, "").body).unwrap();
    assert_eq!((seen.totals.recovered, seen.totals.reverted, seen.totals.removed, seen.differences.len()), (1, 1, 1, 3));
    let far: Moment = serde_json::from_str(&f.get(route::MOMENT, &[("at", "4102444800000")]).expect(200, "").body).unwrap();
    assert_eq!((far.to, far.differences.len()), (seen.upto, 0), "in the future, everything is as it is now");
    let long_ago: Moment = serde_json::from_str(&f.get(route::MOMENT, &[("at", "1000")]).expect(200, "").body).unwrap();
    assert_eq!((long_ago.to, long_ago.totals.removed), (0, 2));

    f.get(route::MOMENT, &[("at", "x")]).expect(400, "at must be");
    f.get(route::MOMENT, &[("to", &to), ("folder", "../x")]).expect(400, "invalid folder");
    f.send("POST", route::MOMENT, &[("to", &to)], "", &[]).expect(400, "upto is missing");
    f.send("PUT", route::MOMENT, &[], "", &[]).expect(405, "");
    f.send("POST", route::MOMENT, &[("to", &to)], "", &[("authorization", "Bearer x")]).expect(401, "");

    let upto = seen.upto.to_string();
    let done: Rewound = serde_json::from_str(&f.send("POST", route::MOMENT, &[("to", &to), ("upto", &upto)], "", &[]).expect(200, "").body).unwrap();
    assert_eq!(done.totals, seen.totals);
    f.get(route::CONTENT, &[("path", "a.txt")]).expect(200, "one");
    f.get(route::CONTENT, &[("path", "d/b.txt")]).expect(200, "keep");
    f.get(route::CONTENT, &[("path", "new.txt")]).expect(404, "");
    f.get(route::TRASH, &[]).expect(200, "new.txt");
}

const NOBODY: Pairs = &[("authorization", "")];

impl Fixture {
    fn share(&self, path: &str, takes: bool) -> (Guest, String) {
        let (guest, secret) = self.s.share(path, takes, Duration::from_secs(60)).unwrap();
        (guest, format!("/s/{secret}"))
    }
}

#[test]
fn links_hand_over_only_what_they_share() {
    let f = start();
    for (path, text) in [("Trip/a.txt", "one"), ("Trip/In/ñ b.html", "<script>"), ("Trip 2/secret.txt", "no"), ("other.txt", "no")] {
        f.put(&[("path", path)], text).expect(200, "");
    }
    let (_, link) = f.share("trip", false);
    let page = f.send("GET", &link, &[], "", NOBODY).expect(200, "guest.js");
    assert!(page.header("content-security-policy").contains("script-src 'self'") && page.header("referrer-policy") == "no-referrer");
    f.send("GET", "/s/guest.js", &[], "", NOBODY).expect(200, "XMLHttpRequest");
    f.send("GET", "/s/guest.css", &[], "", NOBODY).expect(200, "--page");

    let get = |what: &str, q: Pairs| f.send("GET", &format!("{link}/{what}"), q, "", NOBODY);
    let list = get("list", &[]).expect(200, r#""name":"Trip""#);
    assert!(list.body.contains(r#"{"isDir":true,"path":"In""#) && list.body.contains(r#""path":"a.txt""#) && !list.body.contains("other"), "{}", list.body);
    get("list", &[("folder", "In")]).expect(200, r#""path":"In/ñ b.html""#);
    let file = get("get", &[("path", "In/ñ b.html")]).expect(200, "<script>");
    assert_eq!(file.header("content-disposition"), "attachment; filename*=utf-8''%C3%B1%20b.html");
    assert_eq!((file.header("content-type"), file.header("x-content-type-options")), ("application/octet-stream", "nosniff"));
    for path in ["../other.txt", "..", "/other.txt", "../Trip 2/secret.txt", "In/../../other.txt", "In\\..\\..\\other.txt", "nothing.txt", "In", ""] {
        get("get", &[("path", path)]).expect(404, "");
    }
    get("list", &[("folder", "../Trip 2")]).expect(404, "");
    f.send("PUT", &format!("{link}/put"), &[("name", "x.txt")], "x", NOBODY).expect(405, "");
    // It's no use as the key of a device.
    f.send("GET", route::FILES, &[], "", &[("authorization", &format!("Bearer {}", &link[3..]))]).expect(401, "");

    let (guest, one) = f.share("Trip/a.txt", false);
    f.send("GET", &format!("{one}/get"), &[("path", "../other.txt")], "", NOBODY).expect(200, "one"); // always the same file
    f.send("GET", &format!("{one}/list"), &[], "", NOBODY).expect(200, r#""isDir":false"#);
    f.s.unshare(guest.id);
    f.send("GET", &format!("{one}/get"), &[], "", NOBODY).expect(410, "link_ended");
    f.send("GET", &one, &[], "", NOBODY).expect(410, "guest.js");
    assert_eq!(f.s.shared_links().len(), 1);
    let (_, all) = f.share("", false);
    f.send("GET", &format!("{all}/get"), &[("path", "other.txt")], "", NOBODY).expect(200, "no");
    f.send("GET", &format!("{all}/list"), &[], "", NOBODY).expect(200, "Trip 2");
}

#[test]
fn links_take_files_without_replacing_any() {
    let f = start();
    f.put(&[("path", "Photos/a.jpg")], "mine").expect(200, "");
    let (_, link) = f.share("Photos", true);
    let put = |name: &str, text: &str| f.send("PUT", &format!("{link}/put"), &[("name", name), ("mtime", "1700000000000")], text, NOBODY);
    put("a.jpg", "theirs").expect(200, r#""a (2).jpg""#);
    put("a.jpg", "theirs").expect(200, r#""a (2).jpg""#); // sent again
    put("a.jpg", "another").expect(200, r#""a (3).jpg""#);
    put("../../b.jpg", "x").expect(200, r#""b.jpg""#);
    put("In", "").expect(200, r#""In""#);
    f.get(route::CONTENT, &[("path", "Photos/a.jpg")]).expect(200, "mine");
    let sent = f.get(route::CONTENT, &[("path", "Photos/a (2).jpg")]).expect(200, "theirs");
    assert_eq!(sent.header(header::MTIME), "1700000000000");
    f.get(route::VERSIONS, &[("path", "Photos/b.jpg")]).expect(200, "Phone link");
    // A name that was used and deleted is free.
    f.send("DELETE", route::CONTENT, &[("path", "Photos/b.jpg"), ("baseVersion", "1")], "", &[]).expect(200, "");
    put("b.jpg", "y").expect(200, r#""b.jpg""#);
    // It doesn't show what is there.
    f.send("GET", &format!("{link}/list"), &[], "", NOBODY).expect(200, r#""files":[]"#);
    f.send("GET", &format!("{link}/get"), &[("path", "a.jpg")], "", NOBODY).expect(405, "");
    assert_eq!(f.temporary(), 0);
}

#[test]
fn links_end() {
    let f = start();
    f.put(&[("path", "a.txt")], "one").expect(200, "");
    let secret = f.s.share("a.txt", false, Duration::from_millis(1)).unwrap().1;
    std::thread::sleep(Duration::from_millis(20));
    f.send("GET", &format!("/s/{secret}/get"), &[], "", NOBODY).expect(410, "");
    let refuse = |path: &str, takes, seconds, why: &str| {
        let err = f.s.share(path, takes, Duration::from_secs(seconds)).unwrap_err().to_string();
        assert!(err.contains(why), "{err}");
    };
    refuse("a.txt", true, 60, "in a folder");
    refuse("nothing", false, 60, "anymore");
    refuse("a.txt", false, 0, "24 hours");
    refuse("a.txt", false, 24 * 60 * 60 + 1, "24 hours");
    for _ in 0..50 {
        f.share("a.txt", false);
    }
    refuse("a.txt", false, 60, "too many");
    assert!(start_as(true).s.share("", true, Duration::from_secs(60)).unwrap_err().to_string().contains("end to end"));
}
