use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Instant;
use std::{fs, thread};

use rustbox_testutil::TestDir;
use serde_json::{Value, json};

use super::*;
use crate::panel::KEY_HEADER;
use crate::remote::{Answer, send};
use crate::state::SUMMARY_TTL;

/// Those that open servers look for free ports from the same number on: one at a time.
static SERVERS: Mutex<()> = Mutex::new(());

/// A whole device driven the way a person would: through the panel.
struct Machine {
    app: Option<App>,
    home: PathBuf,
    dir: PathBuf,
    key: String,
    addr: String,
    _root: TestDir,
}

fn options(home: &Path) -> Options {
    Options { home: home.to_owned(), panel: "127.0.0.1:0".into(), lan_host: "127.0.0.1".into(), version: "0.0.1".into(), desktop: Desktop::default() }
}

impl Machine {
    fn new() -> Machine {
        Machine::with(Desktop::default())
    }

    fn with(desktop: Desktop) -> Machine {
        let root = rustbox_testutil::dir();
        let mut m = Machine { app: None, home: root.join("home"), dir: root.join("Cloud"), key: String::new(), addr: String::new(), _root: root };
        m.start_with(desktop);
        m
    }

    fn start(&mut self) {
        self.start_with(Desktop::default());
    }

    fn start_with(&mut self, desktop: Desktop) {
        let app = App::new(Options { desktop, ..options(&self.home) }).unwrap();
        self.addr = app.panel.addr.clone();
        let url = app.enter_url();
        self.app = Some(app);
        let code = url.split_once("#c=").unwrap().1;
        let (status, out) = self.call("POST", "/api/enter", json!({ "code": code }));
        assert_eq!(status, 200, "enter: {out}");
        self.key = out["key"].as_str().unwrap().to_owned();
        assert_eq!(self.call("POST", "/api/enter", json!({ "code": code })).0, 401, "the entry code worked twice");
    }

    fn stop(&mut self) {
        self.app = None;
    }

    fn restart(&mut self) {
        self.stop();
        self.start();
    }

    fn app(&self) -> &App {
        self.app.as_ref().unwrap()
    }

    fn raw(&self, method: &str, route: &str, body: &[u8]) -> Answer {
        send(&self.addr, method, route, &[(KEY_HEADER, &self.key)], body, Duration::from_secs(60)).unwrap()
    }

    fn call(&self, method: &str, route: &str, body: Value) -> (u16, Value) {
        let res = self.raw(method, route, body.to_string().as_bytes());
        let out = serde_json::from_slice(&res.body).unwrap_or_else(|_| panic!("{route}: {}", String::from_utf8_lossy(&res.body)));
        (res.status, out)
    }

    fn get(&self, route: &str) -> Value {
        self.call("GET", route, Value::Null).1
    }

    /// Fails the test if the request doesn't succeed.
    fn post(&self, route: &str, body: Value) -> Value {
        let (status, out) = self.call("POST", route, body);
        assert_eq!(status, 200, "{route}: {out}");
        out
    }

    fn refuse(&self, route: &str, body: Value, want: &str) {
        let (status, out) = self.call("POST", route, body);
        let error = out["error"].as_str().unwrap_or_default();
        assert!(status == 422 && error.contains(want), "{route}: {status} {error:?}; expected a rejection with {want:?}");
    }

    fn state(&self) -> Value {
        self.get("/api/state")
    }

    fn phase(&self) -> String {
        self.state()["sync"]["phase"].as_str().unwrap().to_owned()
    }

    #[track_caller]
    fn wait(&self, what: &str, ok: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if ok() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("didn't happen in time: {what} ({})", self.state()["sync"]);
    }

    #[track_caller]
    fn ready(&self) {
        self.wait("gets up to date", || self.phase() == "ok");
    }

    /// Waits for the server's summary, which is cached, to satisfy `ok`.
    #[track_caller]
    fn server(&self, what: &str, ok: impl Fn(&Value) -> bool) {
        self.wait(what, || {
            let server = &self.state()["server"];
            !server.is_null() && ok(server)
        });
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn has(&self, rel: &str, text: &str) -> bool {
        fs::read(self.dir.join(rel)).is_ok_and(|b| b == text.as_bytes())
    }

    fn gone(&self, rel: &str) -> bool {
        fs::metadata(self.dir.join(rel)).is_err()
    }

    fn setup_host(&self) {
        self.post("/api/setup", json!({ "role": "host", "dir": self.dir, "name": "Home PC" }));
        self.ready();
    }

    fn invite(&self) -> String {
        if self.state()["host"]["lan"] == false {
            self.post("/api/settings", json!({ "lan": true }));
        }
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let (status, out) = self.call("POST", "/api/invite", Value::Null);
            if status == 200 {
                return out["code"].as_str().unwrap().to_owned();
            }
            assert!(Instant::now() < end, "there is no code: {out}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn files(n: i64) -> impl Fn(&Value) -> bool {
    move |s| s["fileCount"] == n
}

fn count(list: &Value) -> usize {
    list.as_array().map_or(0, Vec::len)
}

#[test]
fn whole_product() {
    let _alone = lock(&SERVERS);
    let (mut a, mut b) = (Machine::new(), Machine::new());
    let s = a.state();
    assert!(s["role"] == "" && s["suggest"]["name"].as_str().is_some_and(|n| !n.is_empty()), "wizard: {s}");
    a.refuse("/api/setup", json!({ "role": "host", "dir": "relative", "name": "x" }), "full path");
    a.refuse("/api/setup", json!({ "role": "host", "dir": a.home.join("x"), "name": "x" }), "can't be inside");
    a.refuse("/api/setup", json!({ "role": "host", "dir": a.dir, "name": "../x" }), "name can have");
    a.setup_host();
    a.refuse("/api/setup", json!({ "role": "host", "dir": a.dir, "name": "x" }), "already set up");
    a.refuse("/api/invite", Value::Null, "allowed to connect");

    b.refuse("/api/setup", json!({ "role": "member", "dir": b.dir, "name": "Laptop", "code": "RUST1ABC" }), "code");
    let code = a.invite();
    b.post("/api/setup", json!({ "role": "member", "dir": b.dir, "name": "Laptop", "code": code }));
    b.ready();
    b.refuse("/api/invite", Value::Null, "stores the files");

    a.write("docs/note.txt", "one");
    b.wait("reaches the laptop", || b.has("docs/note.txt", "one"));
    b.write("docs/note.txt", "two");
    a.wait("comes back to the PC", || a.has("docs/note.txt", "two"));
    b.ready();
    b.server("summary", |s| s["fileCount"] == 1 && count(&s["devices"]) == 2);
    assert!(b.state()["host"].is_null(), "the laptop says it stores the files");

    // Versions, download and restore, from the device that doesn't store the files.
    let list = b.get("/api/versions?path=docs/note.txt");
    assert_eq!(count(&list["files"]), 2, "versions: {list}");
    let url = b.post("/api/download", json!({ "path": "docs/note.txt", "version": 1 }))["url"].as_str().unwrap().to_owned();
    let res = send(&b.addr, "GET", &url, &[], b"", Duration::from_secs(20)).unwrap();
    assert!(res.body == b"one" && res.head.contains("attachment; filename=note.txt"), "download: {:?} {}", res.body, res.head);
    assert!(res.head.to_lowercase().contains("content-length: 3"), "{}", res.head);
    let again = send(&b.addr, "GET", &url, &[], b"", Duration::from_secs(20)).unwrap();
    assert_eq!(again.status, 410, "the download link worked twice");
    b.post("/api/restore", json!({ "path": "docs/note.txt", "version": 1 }));
    a.wait("restored version", || a.has("docs/note.txt", "one"));
    b.wait("restored version", || b.has("docs/note.txt", "one"));

    // Trash.
    fs::remove_dir_all(a.dir.join("docs")).unwrap();
    b.wait("gets deleted", || b.gone("docs"));
    let list = b.get("/api/trash");
    assert_eq!(count(&list["files"]), 1, "trash: {list}");
    b.post("/api/restore", json!({ "path": "docs/note.txt", "version": list["files"][0]["version"] }));
    a.wait("comes out of the trash", || a.has("docs/note.txt", "one"));
    // Otherwise "gone" would already be true below, before the deletion reaches the server.
    b.wait("comes out of the trash", || b.has("docs/note.txt", "one"));
    fs::remove_file(a.dir.join("docs/note.txt")).unwrap();
    b.wait("gets deleted again", || b.gone("docs/note.txt"));
    b.refuse("/api/trash/empty", json!({ "all": true }), "stores the files");
    a.refuse("/api/trash/empty", json!({}), "file is missing");
    assert!(a.post("/api/trash/empty", json!({ "all": true }))["freedBytes"].is_u64());
    assert_eq!(count(&a.get("/api/trash")["files"]), 0);

    // Pause.
    b.post("/api/pause", json!({ "paused": true }));
    b.wait("stops", || lock(&b.app().core.running().unwrap().now).sync.is_none());
    a.write("during.txt", "x");
    a.ready();
    thread::sleep(Duration::from_millis(300));
    assert!(b.gone("during.txt"), "synced while paused");
    b.restart(); // the pause and the configuration survive a restart
    assert_eq!(b.state()["paused"], true, "lost the pause");
    b.post("/api/pause", json!({ "paused": false }));
    b.wait("catches up", || b.has("during.txt", "x"));

    // The main device goes off and comes back.
    a.stop();
    b.wait("reports being offline", || b.phase() == "offline");
    b.write("offline.txt", "pending");
    a.start();
    a.wait("gets what was pending", || a.has("offline.txt", "pending"));

    // Unlink.
    b.ready();
    a.server("lists the devices", |s| count(&s["devices"]) == 2);
    for d in a.state()["server"]["devices"].as_array().unwrap() {
        if d["name"] == "Home PC" {
            a.refuse("/api/devices/remove", json!({ "id": d["id"] }), "from itself");
        } else {
            a.post("/api/devices/remove", json!({ "id": d["id"] }));
        }
    }
    b.wait("finds out", || b.phase() == "unlinked");
    b.post("/api/disconnect", Value::Null);
    let s = b.state();
    assert!(s["role"] == "" && b.has("offline.txt", "pending"), "after disconnecting: {s}");
    let code = a.invite();
    b.post("/api/setup", json!({ "role": "member", "dir": b.dir, "name": "Laptop", "code": code }));
    b.ready();
    let s = b.state();
    assert_eq!(count(&s["sync"]["problems"]), 0, "problems left: {s}");
    thread::sleep(SUMMARY_TTL);
    a.server("linking again with files doesn't create copies", files(2));
}

#[test]
fn folder_deleted_is_not_a_mass_deletion() {
    let _alone = lock(&SERVERS);
    let mut a = Machine::new();
    a.setup_host();
    a.write("important.txt", "x");
    a.server("uploads", files(1));
    a.stop();
    fs::remove_dir_all(&a.dir).unwrap();
    a.start();
    a.wait("reports it missing", || a.state()["isFolderMissing"] == true);
    assert!(fs::metadata(&a.dir).is_err(), "created the folder without asking");
    a.server("the deletion doesn't spread", files(1));
    a.dir.set_file_name("Cloud new");
    a.post("/api/folder", json!({ "dir": a.dir }));
    a.wait("is downloaded again", || a.has("important.txt", "x"));
}

/// Windows was reinstalled: the main copy is there, but its key isn't readable anymore.
#[test]
fn recovers_the_main_copy_with_its_key() {
    let _alone = lock(&SERVERS);
    let mut a = Machine::new();
    a.refuse("/api/recovery-key", Value::Null, "stores the files");
    a.setup_host();
    a.write("note.txt", "one");
    a.server("uploads", files(1));
    let key = a.post("/api/recovery-key", Value::Null)["key"].as_str().unwrap().to_owned();
    let s = a.state();
    assert!(s["host"]["storedBytes"].as_u64() > Some(0) && s["host"]["isKeySaved"] == false && s["host"]["needsKey"] == false, "{s}");
    a.post("/api/settings", json!({ "keySaved": true }));
    assert!(a.state()["host"]["isKeySaved"] == true);
    let data = PathBuf::from(s["host"]["dataDir"].as_str().unwrap());
    a.stop();
    fs::write(data.join("store.key"), "dpapi:AAAA").unwrap();
    a.start();
    a.wait("asks for the key", || a.state()["host"]["needsKey"] == true);
    a.refuse("/api/recover", json!({ "code": "RUSTKEY1" }), "recovery key isn't valid");
    let other = "RUSTKEY1-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAG-M2D2"; // 32 zeros
    a.refuse("/api/recover", json!({ "code": other }), "doesn't open this store");
    assert_eq!(fs::read_to_string(data.join("store.key")).unwrap(), "dpapi:AAAA");
    a.post("/api/recover", json!({ "code": key }));
    a.wait("opens it again", || a.state()["host"]["needsKey"] == false && a.state()["server"]["fileCount"] == 1);
    fs::remove_file(a.dir.join("note.txt")).unwrap();
    a.server("the deletion arrives", files(0));
    a.post("/api/restore", json!({ "path": "note.txt", "version": 1 }));
    a.wait("the history can be read", || a.has("note.txt", "one"));
}

/// A server that only keeps the files, encrypted end to end: like one that is rented.
struct Rented {
    host: Option<rustbox_host::Host>,
    runtime: tokio::runtime::Runtime,
}

impl Rented {
    fn open(dir: &Path) -> Rented {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let host = runtime.block_on(async {
            let host = rustbox_host::Host::open_as(dir, true).await.unwrap();
            host.listen("127.0.0.1:0").await.unwrap();
            host
        });
        Rented { host: Some(host), runtime }
    }

    fn invite(&self) -> String {
        self.runtime.block_on(self.host.as_ref().unwrap().invite(&["127.0.0.1".into()], &[])).unwrap()
    }
}

impl Drop for Rented {
    fn drop(&mut self) {
        self.runtime.block_on(self.host.take().unwrap().close());
    }
}

#[test]
fn encrypted_end_to_end() {
    let _alone = lock(&SERVERS);
    let data = rustbox_testutil::dir();
    let server = Rented::open(&data.join("data"));
    let (mut a, b) = (Machine::new(), Machine::new());
    a.post("/api/setup", json!({ "role": "member", "dir": a.dir, "name": "Home PC", "code": server.invite() }));
    a.ready();
    let s = a.state();
    assert_eq!((&s["host"], &s["vault"]), (&Value::Null, &json!({ "needsKey": false, "isKeySaved": false })));
    let config = fs::read_to_string(a.home.join("config.json")).unwrap();
    assert!(config.contains("vaultKey") && (!cfg!(windows) || config.contains("dpapi:")), "{config}");
    let key = a.post("/api/recovery-key", Value::Null)["key"].as_str().unwrap().to_owned();
    a.post("/api/settings", json!({ "keySaved": true }));
    assert_eq!(a.state()["vault"]["isKeySaved"], true);

    // The codes of the server don't carry the key; those of a device do.
    let join = |code: &str, key: &str| json!({ "role": "member", "dir": b.dir, "name": "Laptop", "code": code, "key": key });
    let code = server.invite();
    b.refuse("/api/setup", join(&code, ""), "recovery key");
    b.refuse("/api/setup", join(&code, "RUSTKEY1"), "recovery key isn't valid");
    b.post("/api/setup", join(&code, &key));
    b.ready();
    b.post("/api/disconnect", Value::Null);
    let code = a.post("/api/invite", Value::Null)["code"].as_str().unwrap().to_owned();
    assert!(code.starts_with("RUST2"));
    b.post("/api/setup", join(&code, ""));
    b.ready();

    a.write("Docs/plan.txt", "one");
    b.wait("reaches the laptop", || b.has("Docs/plan.txt", "one"));
    b.write("Docs/plan.txt", "three");
    a.wait("comes back to the PC", || a.has("Docs/plan.txt", "three"));
    a.server("summary", |s| s["fileCount"] == 1 && count(&s["devices"]) == 3 && s["activity"][0]["path"] == "Docs/plan.txt");
    assert_eq!(b.get("/api/files")["files"][0]["path"], "Docs");
    assert_eq!(b.get("/api/files?folder=Docs")["files"][0]["size"], 5);
    assert_eq!(count(&b.get("/api/files?q=PLAN")["files"]), 1);
    assert_eq!(count(&b.get("/api/history?days=14&offset=0")["rows"]), 2);
    assert_eq!(count(&b.get("/api/versions?path=Docs/plan.txt")["files"]), 2);
    let url = b.post("/api/download", json!({ "path": "Docs/plan.txt", "version": 1 }))["url"].as_str().unwrap().to_owned();
    let res = send(&b.addr, "GET", &url, &[], b"", Duration::from_secs(20)).unwrap();
    assert!(res.body == b"one" && res.head.to_lowercase().contains("content-length: 3"), "{:?} {}", res.body, res.head);
    b.post("/api/restore", json!({ "path": "Docs/plan.txt", "version": 1 }));
    a.wait("restored version", || a.has("Docs/plan.txt", "one"));

    fs::remove_dir_all(a.dir.join("Docs")).unwrap();
    b.wait("gets deleted", || b.gone("Docs"));
    let list = b.get("/api/trash");
    assert_eq!(list["files"][0]["path"], "Docs/plan.txt");
    b.post("/api/restore", json!({ "path": "Docs/plan.txt", "version": list["files"][0]["version"] }));
    a.wait("comes out of the trash", || a.has("Docs/plan.txt", "one"));
    b.wait("comes out of the trash", || b.has("Docs/plan.txt", "one"));
    fs::remove_file(a.dir.join("Docs/plan.txt")).unwrap();
    b.wait("gets deleted again", || b.gone("Docs/plan.txt"));
    assert!(b.post("/api/trash/empty", json!({ "all": true }))["freedBytes"].is_u64());
    assert_eq!(count(&b.get("/api/trash")["files"]), 0);

    // This Windows account can't read the key anymore.
    a.stop();
    let mut config: Value = serde_json::from_slice(&fs::read(a.home.join("config.json")).unwrap()).unwrap();
    config["vaultKey"] = "dpapi:AAAA".into();
    fs::write(a.home.join("config.json"), config.to_string()).unwrap();
    a.start();
    a.wait("asks for the key", || a.state()["vault"]["needsKey"] == true);
    assert_eq!(a.phase(), "error");
    let other = "RUSTKEY1-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAG-M2D2"; // 32 zeros
    a.refuse("/api/recover", json!({ "code": other }), "key");
    assert_eq!(a.state()["vault"]["needsKey"], true);
    a.write("new.txt", "x");
    a.post("/api/recover", json!({ "code": key }));
    a.ready();
    b.wait("carries on", || b.has("new.txt", "x"));

    let devices = b.state()["server"]["devices"].clone();
    let home = devices.as_array().unwrap().iter().find(|d| d["name"] == "Home PC").unwrap();
    b.post("/api/devices/remove", json!({ "id": home["id"] }));
    a.wait("finds out", || a.phase() == "unlinked");
}

#[test]
fn panel_is_private() {
    let mut a = Machine::new();
    let key = std::mem::replace(&mut a.key, "another".into());
    for route in ["/api/state", "/api/files", "/api/trash"] {
        assert_eq!(a.call("GET", route, Value::Null).0, 401, "{route} without a key");
    }
    for route in ["/api/setup", "/api/quit", "/api/code", "/api/disconnect", "/api/open"] {
        assert_eq!(a.call("POST", route, Value::Null).0, 401, "{route} without a key");
    }
    assert!(!a.app().quitting());
    // A site pointing its name at 127.0.0.1.
    let res = send(&a.addr, "GET", "/api/state", &[(KEY_HEADER, &key), ("Host", "evil.example.net")], b"", Duration::from_secs(5)).unwrap();
    assert_eq!(res.status, 421, "answered to another name");
    let root = rustbox_testutil::dir();
    let error = App::new(Options { panel: "0.0.0.0:0".into(), ..options(&root.join("h")) }).err().expect("the panel agreed to listen on the whole network");
    assert!(format!("{error:#}").contains("only listen on 127.0.0.1"), "{error:#}");
}

#[test]
fn second_instance() {
    let a = Machine::new();
    let error = App::new(options(&a.home)).err().expect("it opened twice");
    assert!(matches!(error.downcast_ref(), Some(rustbox_lock::Error::Held)), "{error:#}");
    let remote = Remote::find(&a.home).unwrap();
    let url = remote.enter_url().unwrap();
    assert!(url.starts_with(&format!("http://{}/#c=", a.addr)), "{url}");
    let (tell, told) = mpsc::channel();
    thread::scope(|s| {
        s.spawn(|| {
            a.app().wait();
            tell.send(()).unwrap();
        });
        assert!(told.recv_timeout(Duration::from_millis(50)).is_err() && !a.app().quitting());
        remote.quit().unwrap();
        told.recv_timeout(Duration::from_secs(2)).expect("it didn't close");
    });
    assert!(a.app().quitting());
}

#[test]
fn damaged_config_is_not_overwritten() {
    let home = rustbox_testutil::dir();
    let file = home.join("config.json");
    fs::write(&file, "{broken").unwrap();
    assert!(App::new(options(&home)).is_err(), "ignored a damaged configuration");
    assert_eq!(fs::read_to_string(&file).unwrap(), "{broken", "overwrote the damaged configuration");
    fs::remove_file(&file).unwrap();
    App::new(options(&home)).expect("the failed attempt left it locked");
}

/// Changing settings while it is still starting must not break anything.
#[test]
fn settings_while_starting() {
    let _alone = lock(&SERVERS);
    let a = Machine::new();
    a.post("/api/setup", json!({ "role": "host", "dir": a.dir, "name": "Home PC" }));
    for i in 0..40 {
        a.post("/api/settings", json!({ "lan": i % 2 == 0 }));
        thread::sleep(Duration::from_millis(i));
    }
    a.write("x.txt", "x");
    a.server("keeps working", files(1));
}

#[test]
fn bad_code_leaves_no_folder() {
    let a = Machine::new();
    let setup = json!({ "role": "member", "dir": a.dir, "name": "Laptop", "code": "hello" });
    a.refuse("/api/setup", setup.clone(), "code");
    assert!(!a.dir.exists(), "the empty folder was left behind");
    fs::create_dir_all(&a.dir).unwrap();
    a.refuse("/api/setup", setup, "code");
    assert!(a.dir.exists(), "deleted a folder that was already there");
}

#[test]
fn page_and_routes() {
    let a = Machine::new();
    for (route, kind, content) in [
        ("/", "text/html; charset=utf-8", "<!doctype html>"),
        ("/app.js", "text/javascript; charset=utf-8", "rustbox-panel"),
        ("/theme.js", "text/javascript; charset=utf-8", "rustbox-theme"),
        ("/style.css", "text/css; charset=utf-8", "{"),
        ("/icon.svg", "image/svg+xml", "<svg"),
    ] {
        let res = send(&a.addr, "GET", route, &[], b"", Duration::from_secs(5)).unwrap();
        assert!(res.status == 200 && String::from_utf8_lossy(&res.body).to_lowercase().contains(content), "{route}: {}", res.head);
        let head = res.head.to_lowercase();
        assert!(head.contains(&format!("content-type: {kind}\r\n")), "{route}: {head}");
        for header in [
            "content-security-policy: default-src 'none'; script-src 'self'",
            "x-content-type-options: nosniff",
            "referrer-policy: no-referrer",
            "cache-control: no-store",
        ] {
            assert!(head.contains(header), "{route}: {header} is missing");
        }
    }
    for (method, route, status) in [
        ("GET", "/nothing", 404),
        ("GET", "/api/setup", 404),
        ("GET", "/../config.json", 404),
        ("GET", "/index.html", 301),
        ("POST", "/", 405),
        ("POST", "/api/state", 405),
        ("DELETE", "/api/setup", 405),
        ("GET", "/download/x/y", 410),
        ("GET", "/download/x", 404),
    ] {
        assert_eq!(a.raw(method, route, b"").status, status, "{method} {route}");
    }
    let mut conn = TcpStream::connect(&a.addr).unwrap();
    write!(conn, "HEAD /app.js HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", a.addr).unwrap();
    let mut head = String::new();
    conn.read_to_string(&mut head).unwrap();
    assert!(head.starts_with("HTTP/1.1 200") && head.ends_with("\r\n\r\n"), "{head}");
}

#[test]
fn bad_requests() {
    let a = Machine::new();
    for body in ["", "{", "[]", r#"{"paused":"yes"}"#] {
        let res = a.raw("POST", "/api/pause", body.as_bytes());
        assert_eq!((res.status, String::from_utf8_lossy(&res.body).trim()), (422, r#"{"error":"invalid request"}"#), "{body:?}");
    }
    assert_eq!(a.raw("POST", "/api/enter", b"").status, 401);
    a.post("/api/pause", Value::Null); // like {}
    assert_eq!(a.raw("POST", "/api/sync", b"").status, 200, "this one needs no body");
    a.refuse("/api/invite", Value::Null, "stores the files");
    a.refuse("/api/restore", json!({ "path": "x", "version": 1 }), "isn't set up yet");
    a.refuse("/api/folder", json!({ "dir": "x" }), "isn't set up yet");
    a.refuse("/api/pick-folder", json!({}), "by hand");
    a.refuse("/api/unblock", json!({}), "not available");
    a.refuse("/api/open", json!({ "what": "sync" }), "can't be opened");
    a.refuse("/api/settings", json!({ "keepDays": -1 }), "number of days");
    a.refuse("/api/settings", json!({ "publicHost": "x" }), "name:port");
    let url = a.post("/api/download", json!({ "path": "docs/año 1.txt" }))["url"].as_str().unwrap().to_owned();
    assert!(url.ends_with("/a%C3%B1o%201.txt"), "{url}");
    let res = a.raw("GET", &url, b"");
    assert_eq!((res.status, res.body.as_slice()), (502, &b"this device isn't set up yet\n"[..]));
    // Too long: it answers without reading it to the end or doesn't answer at all.
    let long = vec![b' '; (1 << 20) + 1];
    if let Ok(res) = send(&a.addr, "POST", "/api/pause", &[(KEY_HEADER, &a.key)], &long, Duration::from_secs(5)) {
        assert_eq!(res.status, 422);
    }
}

/// The fields the page uses, before setting up.
#[test]
fn state_before_setting_up() {
    let a = Machine::with(Desktop {
        autostart: Some(Box::new(|()| Ok(true))),
        pick_folder: Some(Box::new(|start| Ok(Some(start.join("x"))))),
        ..Desktop::default()
    });
    let mut s = a.state();
    let suggest = s["suggest"].take();
    assert!(suggest["name"].is_string() && suggest["dir"].is_string());
    assert_eq!(suggest["dataDir"], json!(a.home.join("server")));
    let want = json!({
        "version": "0.0.1", "os": std::env::consts::OS, "role": "", "device": "", "dir": "", "paused": false,
        "sync": { "phase": "starting", "total": 0, "done": 0, "current": "", "problems": [], "error": "", "held": null, "lastOk": null },
        "server": null, "host": null, "vault": null, "isFolderMissing": false, "keepDays": 0, "neverHold": false, "skip": [], "autostart": true, "canPickFolder": true, "canUpdate": false, "updating": null, "suggest": null,
    });
    assert_eq!(s, want);
    assert_eq!(a.app().summary(), (None, "Not set up yet"));
    assert_eq!(a.post("/api/pick-folder", json!({ "start": "base" }))["path"], json!(Path::new("base").join("x")));
}

#[test]
fn key_and_address_survive_a_restart() {
    let root = rustbox_testutil::dir();
    let read = || serde_json::from_slice::<Value>(&fs::read(root.join("panel.json")).unwrap()).unwrap();
    drop(App::new(options(&root)).unwrap());
    let first = read();
    assert_eq!(first["key"].as_str().unwrap().len(), 52);
    drop(App::new(Options { panel: String::new(), ..options(&root) }).unwrap());
    assert_eq!(read(), first);
    fs::write(root.join("panel.json"), r#"{"addr":"10.0.0.1:1","key":"short"}"#).unwrap();
    let app = App::new(Options { panel: String::new(), ..options(&root) }).unwrap();
    assert!(app.panel.addr.starts_with("127.0.0.1:") && read()["key"].as_str().unwrap().len() == 52);
}

/// An update waits for this: idle connections, a dialog left open or a running request
/// don't hold it back, and the data is free when it ends.
#[test]
fn closes_soon() {
    let (tell, told) = mpsc::channel();
    let open = Arc::new(AtomicBool::new(true));
    let dialog = open.clone();
    let pick = move |_| {
        tell.send(()).unwrap();
        while dialog.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(None)
    };
    let mut a = Machine::with(Desktop { pick_folder: Some(Box::new(pick)), ..Desktop::default() });
    let mut idle = TcpStream::connect(&a.addr).unwrap();
    let mut asking = TcpStream::connect(&a.addr).unwrap();
    write!(asking, "POST /api/pick-folder HTTP/1.1\r\nHost: {}\r\n{KEY_HEADER}: {}\r\nContent-Length: 2\r\n\r\n{{}}", a.addr, a.key).unwrap();
    told.recv_timeout(Duration::from_secs(5)).unwrap();

    let began = Instant::now();
    a.stop();
    let took = began.elapsed();
    drop(rustbox_lock::acquire(&a.home.join("program.lock")).expect("it's still locked"));
    // The dialog never closes by itself and an idle connection lasts a minute: waiting for
    // either would go well past this. It's generous because a busy disk can stall
    // everything for several seconds.
    assert!(took < Duration::from_secs(30), "it took {took:?}");
    idle.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert!(!matches!(idle.read(&mut [0; 16]), Ok(1..)), "the idle connection is still answering");
    open.store(false, Ordering::Relaxed);
}

/// The panel goes on with whatever else there is when a system call fails badly.
#[test]
fn a_panic_is_an_error() {
    let a = Machine::with(Desktop { unblock: Some(Box::new(|()| panic!("broken"))), ..Desktop::default() });
    a.refuse("/api/unblock", json!({}), "internal error: broken");
    assert_eq!(a.state()["role"], "");
}

/// Setting up goes on to the end even if nobody waits for the answer.
#[test]
fn the_browser_hangs_up_while_setting_up() {
    let _alone = lock(&SERVERS);
    let a = Machine::new();
    let body = json!({ "role": "host", "dir": a.dir, "name": "Home PC" }).to_string();
    let mut conn = TcpStream::connect(&a.addr).unwrap();
    write!(conn, "POST /api/setup HTTP/1.1\r\nHost: {}\r\n{KEY_HEADER}: {}\r\nContent-Length: {}\r\n\r\n{body}", a.addr, a.key, body.len()).unwrap();
    a.wait("starts", || a.dir.exists());
    drop(conn);
    a.ready();
    a.write("x.txt", "x");
    a.server("works", files(1));
}

/// Closing doesn't wait for a device that doesn't answer, and leaves everything as it was.
#[test]
fn closes_while_linking() {
    // They accept the connection, but never say anything.
    let silent: Vec<_> = (0..8).map(|_| TcpListener::bind("127.0.0.1:0").unwrap()).collect();
    let hosts: Vec<_> = silent.iter().map(|l| l.local_addr().unwrap().to_string()).collect();
    let code = rustbox_api::Invite::new(&[7; 32], &hosts).to_string();
    let mut a = Machine::new();
    let body = json!({ "role": "member", "dir": a.dir, "name": "Laptop", "code": code }).to_string();
    let mut conn = TcpStream::connect(&a.addr).unwrap();
    write!(conn, "POST /api/setup HTTP/1.1\r\nHost: {}\r\n{KEY_HEADER}: {}\r\nContent-Length: {}\r\n\r\n{body}", a.addr, a.key, body.len()).unwrap();
    a.wait("starts", || a.dir.exists());
    a.stop();
    assert!(!a.dir.exists(), "the empty folder was left behind");
    a.start();
    assert_eq!(a.state()["role"], "");
}

/// The panel's way through going back in time, too much changing at once and phones.
#[test]
fn undoing_disasters() {
    let _alone = lock(&SERVERS);
    let (mut a, b) = (Machine::new(), Machine::new());
    a.setup_host();
    let code = a.invite();
    b.post("/api/setup", json!({ "role": "member", "dir": b.dir, "name": "Laptop", "code": code }));
    b.ready();
    for i in 0..50 {
        a.write(&format!("d/{i}.txt"), &format!("text {i}"));
    }
    b.wait("gets them all", || b.has("d/49.txt", "text 49"));
    b.server("knows them all", files(50));
    b.ready();
    let then = b.get("/api/moment?to=0")["upto"].clone();

    // Something scrambles the laptop.
    for i in 0..50 {
        b.write(&format!("d/{i}.txt"), "scrambled");
    }
    b.wait("stops", || b.phase() == "held");
    let held = b.state()["sync"]["held"].clone();
    assert!(held["changed"].as_u64().unwrap() + held["sent"].as_u64().unwrap() <= 50 && count(&held["examples"]) == 8, "{held}");
    assert_eq!(b.app().summary().1, "Many files changed at once: open the panel");
    b.refuse("/api/held", json!({ "what": "x" }), "invalid request");
    a.refuse("/api/held", json!({ "what": "undo" }), "nothing is waiting");
    b.post("/api/held", json!({ "what": "undo" }));
    b.ready();
    b.wait("has them back", || (0..50).filter(|i| b.has(&format!("d/{i}.txt"), &format!("text {i}"))).count() >= 50 - held["sent"].as_u64().unwrap() as usize);

    // Without the question, everything goes, and going back fixes it from any device.
    b.post("/api/settings", json!({ "neverHold": true }));
    assert_eq!(b.state()["neverHold"], true);
    b.ready();
    fs::remove_dir_all(b.dir.join("d")).unwrap();
    a.wait("loses them", || a.gone("d"));
    b.ready();
    let seen = b.get(&format!("/api/moment?to={then}"));
    assert_eq!(seen["totals"]["recovered"], 50, "{seen}");
    b.refuse("/api/go-back", json!({ "to": then }), "invalid request");
    let done = b.post("/api/go-back", json!({ "to": then, "upto": seen["upto"], "path": "" }));
    assert_eq!(done["totals"]["recovered"], 50, "{done}");
    for m in [&a, &b] {
        m.wait("has them again", || (0..50).all(|i| m.has(&format!("d/{i}.txt"), &format!("text {i}"))));
    }

    // A phone.
    b.refuse("/api/share", json!({ "path": "d", "what": "get", "minutes": 10 }), "stores the files");
    a.refuse("/api/share", json!({ "path": "d", "what": "get" }), "24 hours");
    a.refuse("/api/share", json!({ "path": "d", "what": "x", "minutes": 10 }), "invalid request");
    let link = a.post("/api/share", json!({ "path": "d", "what": "put", "minutes": 10 }));
    let url = link["places"][0]["url"].as_str().unwrap();
    assert!(url.starts_with("https://127.0.0.1:") && url.contains("/s/") && link["places"][0]["qr"]["path"].as_str().unwrap().starts_with("M0 0h7"), "{link}");
    let listed = a.state()["host"]["links"].clone();
    assert_eq!((&listed[0]["path"], &listed[0]["isTaking"], &listed[0]["minutesLeft"]), (&json!("d"), &json!(true), &json!(10)));
    assert!(!listed.to_string().contains(url.rsplit('/').next().unwrap()), "the secret is in the list");
    a.post("/api/unshare", json!({ "id": link["id"] }));
    assert_eq!(count(&a.state()["host"]["links"]), 0);
    a.post("/api/settings", json!({ "lan": false }));
    a.wait("restarts", || {
        a.call("POST", "/api/share", json!({ "path": "", "what": "get", "minutes": 10 })).1["error"].as_str().is_some_and(|e| e.contains("allowed to connect"))
    });
    a.stop();
}

/// Folders that a device doesn't keep, from the panel.
#[test]
fn choosing_folders() {
    let _alone = lock(&SERVERS);
    let (mut a, mut b) = (Machine::new(), Machine::new());
    a.setup_host();
    let code = a.invite();
    b.post("/api/setup", json!({ "role": "member", "dir": b.dir, "name": "Laptop", "code": code }));
    for (path, text) in [("Big/a.txt", "1"), ("Big/In/b.txt", "2"), ("Docs/c.txt", "3")] {
        a.write(path, text);
    }
    b.wait("gets them all", || b.has("Big/a.txt", "1") && b.has("Big/In/b.txt", "2") && b.has("Docs/c.txt", "3"));
    b.ready();
    b.refuse("/api/settings", json!({ "skip": ["../x"] }), "path");
    b.post("/api/settings", json!({ "skip": ["Big/In", "docs/sub", "Big", "BIG/other", "Bigger"] }));
    assert_eq!(b.state()["skip"], json!(["Big", "Bigger", "docs/sub"]));
    b.wait("takes it out", || b.gone("Big"));
    b.ready();
    b.stop();
    b.start();
    b.ready();
    assert!(b.gone("Big") && b.has("Docs/c.txt", "3") && a.has("Big/In/b.txt", "2"));

    // The computer with the main copy can do it too: that's where the files take up twice.
    a.post("/api/settings", json!({ "skip": ["Big"] }));
    a.wait("takes it out", || a.gone("Big"));
    assert_eq!(count(&a.get("/api/files?folder=Big")["files"]), 2);
    b.post("/api/settings", json!({ "skip": [] }));
    b.wait("has it again", || b.has("Big/a.txt", "1") && b.has("Big/In/b.txt", "2"));
    assert!(a.gone("Big"));
    a.stop();
}

/// The button that brings a newer version, against a page of releases on this computer.
#[test]
fn updating() {
    let program = b"MZ the next version";
    let sum = "44e70844681ced9e471c1b56c8a74fccbac531b8b09276408b5d3de0879fdebc";
    let page = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", page.local_addr().unwrap());
    thread::spawn(move || {
        for conn in page.incoming() {
            let mut conn = conn.unwrap();
            let asked: Vec<String> = BufReader::new(&conn).lines().map(Result::unwrap).take_while(|l| !l.is_empty()).collect();
            let body = match asked[0].split(' ').nth(1).unwrap() {
                "/list" => {
                    format!(r#"[{{"tag_name":"v99.1.0","assets":[{{"name":"{0}"}},{{"name":"SHA256SUMS.txt"}}]}}]"#, rustbox_update::PROGRAM).into_bytes()
                }
                "/files/download/v99.1.0/SHA256SUMS.txt" => format!("{sum}  {}\n", rustbox_update::PROGRAM).into_bytes(),
                _ => program.to_vec(),
            };
            write!(conn, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            conn.write_all(&body).unwrap();
            let _ = conn.shutdown(std::net::Shutdown::Write);
        }
    });
    let got = Arc::new(Mutex::new(None));
    let kept = got.clone();
    let replace = move |file: PathBuf| {
        *lock(&kept) = Some(fs::read(file)?);
        Ok(())
    };
    let versions = rustbox_update::Source::local(&url);
    let mut a = Machine::with(Desktop { update: Some(Box::new(replace)), versions: versions.clone(), ..Desktop::default() });
    assert_eq!(a.state()["canUpdate"], true);
    assert_eq!(a.post("/api/newest", json!({})), json!({ "version": "99.1.0", "page": format!("{url}/files/tag/v99.1.0") }));
    a.post("/api/update", json!({}));
    assert_eq!(lock(&got).take().unwrap(), program);
    assert!(a.home.join("update").exists());
    a.stop();
    a.start();
    assert!(!a.home.join("update").exists(), "it was left behind");

    let b = Machine::with(Desktop { versions, ..Desktop::default() });
    b.refuse("/api/update", json!({}), "not available");
}
