use std::path::PathBuf;
use std::task::Poll;
use std::time::Instant;

use http_body_util::{BodyExt, StreamBody};
use hyper::Request;
use hyper::body::Frame;
use rustbox_api::{header, route};
use rustbox_link::{BASE_URL, Client, Error, Paired, body, pair};
use rustbox_testutil::TestDir;
use sha2::{Digest, Sha256};

use super::*;

const LOCAL: &str = "127.0.0.1";
/// More than a very busy disk takes.
const PATIENCE: Duration = Duration::from_secs(120);

async fn start(dir: &Path) -> Host {
    let h = Host::open(dir).await.unwrap();
    h.listen("127.0.0.1:0").await.unwrap();
    h
}

fn addr(h: &Host) -> String {
    format!("{LOCAL}:{}", h.port())
}

async fn status(p: &Paired, hosts: &[String]) -> Result<u16, Error> {
    let client = Client::new(hosts, &p.fingerprint, None).unwrap();
    let req = Request::get(format!("{BASE_URL}{}", route::STATUS)).header("authorization", format!("Bearer {}", p.token));
    let res = client.request(req.body(body("")).unwrap()).await?;
    let code = res.status().as_u16();
    res.into_body().collect().await.unwrap();
    Ok(code)
}

async fn paired(h: &Host) -> Paired {
    pair(&h.invite(&[LOCAL.into()], &[]).await.unwrap(), "Laptop", None).await.unwrap()
}

fn held(r: &anyhow::Result<Host>) -> bool {
    r.as_ref().err().is_some_and(|e| matches!(e.downcast_ref(), Some(rustbox_lock::Error::Held)))
}

/// Opens the data as soon as whoever is letting go of it finishes.
async fn open_soon(dir: &Path) -> Host {
    let start = Instant::now();
    loop {
        let r = Host::open(dir).await;
        if !held(&r) || start.elapsed() > PATIENCE {
            return r.expect("something was left locked");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn pair_and_pin() {
    let (dir, other) = (rustbox_testutil::dir(), rustbox_testutil::dir());
    let h = start(&dir).await;
    assert!(held(&Host::open(&dir).await), "two servers on the same data");
    let code = h.invite(&[LOCAL.into()], &[]).await.unwrap();
    let p = pair(&code, "Laptop", None).await.unwrap();
    assert_eq!((p.name.as_str(), &p.fingerprint), ("Laptop", &h.fingerprint()));
    assert_eq!(status(&p, &p.hosts).await.unwrap(), 200);
    assert!(pair(&code, "Another", None).await.is_err(), "the code worked twice");

    // Another server at a known address: it doesn't get the key and the next one is tried.
    let impostor = start(&other).await;
    let r = status(&p, &[addr(&impostor)]).await;
    assert!(matches!(r, Err(Error::WrongServer)), "accepted an impostor: {r:?}");
    assert_eq!(status(&p, &[addr(&impostor), p.hosts[0].clone()]).await.unwrap(), 200);

    // The identity survives a restart.
    h.close().await;
    let h2 = start(&dir).await;
    assert_eq!(h2.fingerprint(), p.fingerprint, "the identity changed");
    assert_eq!(status(&p, &[addr(&h2)]).await.unwrap(), 200);
    h2.close().await;
    impostor.close().await;
}

/// An error while opening has to come back as an error and release the data, not crash
/// the program.
#[tokio::test]
async fn open_failure_releases_everything() {
    let dir = rustbox_testutil::dir();
    {
        // Nobody waits for it anymore, though it may already have started.
        let mut opening = std::pin::pin!(Host::open(&dir));
        let _ = std::future::poll_fn(|cx| Poll::Ready(opening.as_mut().poll(cx))).await;
    }
    open_soon(&dir).await.close().await;

    let db = dir.join("rustbox.db");
    for f in ["rustbox.db-wal", "rustbox.db-shm"] {
        let _ = fs::remove_file(dir.join(f));
    }
    fs::write(&db, "this is not a database ".repeat(500)).unwrap();
    for _ in 0..2 {
        let e = Host::open(&dir).await.err().expect("opened a damaged database");
        assert_eq!(e.to_string(), "open the database");
    }
}

#[tokio::test]
async fn invites() {
    let dir = rustbox_testutil::dir();
    let h = start(&dir).await;
    let port = h.port();
    let code = h.invite(&["10.0.0.1".into(), "fd00::1".into()], &["home.example.net:443".into()]).await.unwrap();
    assert_eq!(code.parse::<Invite>().unwrap().hosts, [format!("10.0.0.1:{port}"), format!("[fd00::1]:{port}"), "home.example.net:443".into()]);
    for (ips, extra, message) in [
        (vec![], vec![], "this device isn't connected to any network"),
        (vec![LOCAL.to_owned()], vec!["home".to_owned()], r#"invalid address: "home" (it has to be name:port)"#),
    ] {
        assert_eq!(h.invite(&ips, &extra).await.unwrap_err().to_string(), message);
    }
    h.close().await;
}

#[tokio::test]
async fn listens_somewhere_else() {
    let dir = rustbox_testutil::dir();
    let h = start(&dir).await;
    let p = paired(&h).await;
    let before = addr(&h);
    h.listen("127.0.0.1:0").await.unwrap();
    assert_eq!(status(&p, &[addr(&h)]).await.unwrap(), 200);
    // The same port, right after letting go of it.
    h.listen(&addr(&h)).await.unwrap();
    assert_eq!(status(&p, &[addr(&h)]).await.unwrap(), 200);
    if before != addr(&h) {
        assert!(status(&p, &[before]).await.is_err(), "it still listens at the previous address");
    }
    assert!(h.listen("nonsense").await.is_err());
    h.close().await;
}

#[tokio::test]
async fn dropping_stops_serving() {
    let dir = rustbox_testutil::dir();
    let h = start(&dir).await;
    let p = paired(&h).await;
    drop(h);
    let r = status(&p, &p.hosts).await;
    assert!(matches!(r, Err(Error::Unreachable(_))), "it's still serving: {r:?}");
    open_soon(&dir).await.close().await;
}

struct Upload {
    dir: TestDir,
    client: Client,
    token: String,
}

impl Upload {
    fn request(&self, name: &str, data: &[u8]) -> hyper::http::request::Builder {
        let q = rustbox_api::query([("path", name), ("base", "0")]);
        let sha: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
        let req = Request::put(format!("{BASE_URL}{}?{q}", route::CONTENT)).header("authorization", format!("Bearer {}", self.token));
        req.header(header::SHA256, sha).header("content-length", data.len())
    }
}

async fn upload(h: &Host, dir: TestDir) -> Upload {
    let p = paired(h).await;
    Upload { dir, client: Client::new(&p.hosts, &p.fingerprint, None).unwrap(), token: p.token }
}

/// A device that stops in the middle of an upload can't keep the server from closing,
/// and the data can be opened again right after.
#[tokio::test]
async fn closing_cuts_a_stuck_upload() {
    let dir = rustbox_testutil::dir();
    let h = start(&dir).await;
    let up = upload(&h, dir).await;
    let mut first = Some(Ok(Frame::data(b"half".as_slice().into())));
    let (started, mut asked) = tokio::sync::mpsc::unbounded_channel();
    let stuck = StreamBody::new(Chunks(move || {
        let _ = started.send(());
        first.take().map_or(Poll::Pending, |f| Poll::Ready(Some(f)))
    }));
    let req = up.request("a.txt", b"half and half").body(stuck.boxed_unsync()).unwrap();
    let client = up.client.clone();
    let sending = tokio::spawn(async move { client.request(req).await });
    asked.recv().await.unwrap();
    asked.recv().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    // `net` checks how long it takes to cut it. Here the disk also counts, and when it's busy
    // it may take many seconds.
    tokio::time::timeout(PATIENCE, h.close()).await.expect("it never closed");
    let h = Host::open(&up.dir).await.expect("the data is still in use");
    assert!(h.meta.get("a.txt").is_err());
    h.close().await;
    assert!(sending.await.unwrap().is_err());
}

struct Chunks<F>(F);
impl<F: FnMut() -> Poll<Option<T>> + Unpin, T> futures_core::Stream for Chunks<F> {
    type Item = T;
    fn poll_next(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> Poll<Option<T>> {
        (self.0)()
    }
}

/// The server answers without reading the content. If the connection were just cut, the
/// device would see a network error instead of the reason.
#[tokio::test]
async fn a_refusal_gets_through() {
    let dir = rustbox_testutil::dir();
    let h = start(&dir).await;
    let up = upload(&h, dir).await;
    let data = vec![7; 256 << 10];
    for i in 0..200 {
        let mut req = up.request("a.txt", &data);
        req.headers_mut().unwrap().insert("authorization", "Bearer nobody".parse().unwrap());
        let res = up.client.request(req.body(body(data.clone())).unwrap()).await.unwrap_or_else(|e| panic!("attempt {i}: {e} {e:?}"));
        assert_eq!(res.status(), 401);
        assert!(!res.into_body().collect().await.unwrap().to_bytes().is_empty());
    }
    h.close().await;
}

#[tokio::test]
async fn cleans_one_at_a_time() {
    let dir = rustbox_testutil::dir();
    let h = Host::open(&dir).await.unwrap();
    let turn = h.cleaning.clone().lock_owned().await;
    assert!(tokio::time::timeout(Duration::from_millis(100), h.clean(0)).await.is_err(), "two cleanups at once");
    drop(turn);
    for keep_days in [0, 30, u32::MAX] {
        assert_eq!(h.clean(keep_days).await.unwrap(), 0);
    }
    h.close().await;
}

/// Written by the Go version: the devices linked to it have to go on recognizing the
/// server.
#[tokio::test]
async fn opens_an_identity_from_go() {
    let dir = rustbox_testutil::dir();
    let files = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata");
    fs::copy(files.join("go-identity.pem"), dir.join("identity.pem")).unwrap();
    let h = start(&dir).await;
    assert_eq!(h.fingerprint(), fs::read_to_string(files.join("go-fingerprint.txt")).unwrap().trim());
    let p = paired(&h).await;
    assert_eq!(status(&p, &p.hosts).await.unwrap(), 200);
    h.close().await;
}
