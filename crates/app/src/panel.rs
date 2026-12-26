use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{fs, io};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use rustbox_api::{attachment, escape, route};
use rustbox_syncer::Answer;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error};

use crate::config::{decode, write_file};
use crate::core::{Core, Settings, blocking, finish, guard, local_addr};
use crate::state::read;
use crate::{DEFAULT_PANEL_PORT, lock};

const CODE_TTL: Duration = Duration::from_secs(2 * 60);
const TICKET_TTL: Duration = Duration::from_secs(60);
pub const KEY_HEADER: &str = "X-Rustbox-Panel";
const MAX_BODY: usize = 1 << 20;

const CONTENT_POLICY: &str =
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const LOCKED: &str = "Open the panel from the program's icon.";
const USED: &str = "That link was already used. Open the panel from the program's icon.";

type Body = UnsyncBoxBody<Bytes, io::Error>;

const GETS: [&str; 6] = ["/api/state", "/api/files", "/api/versions", "/api/trash", "/api/history", "/api/moment"];
const POSTS: [&str; 24] = [
    "/api/setup",
    "/api/pick-folder",
    "/api/restore",
    "/api/go-back",
    "/api/held",
    "/api/download",
    "/api/trash/empty",
    "/api/invite",
    "/api/share",
    "/api/unshare",
    "/api/recovery-key",
    "/api/recover",
    "/api/devices/remove",
    "/api/settings",
    "/api/pause",
    "/api/folder",
    "/api/unblock",
    "/api/open",
    "/api/sync",
    "/api/disconnect",
    "/api/quit",
    "/api/code",
    "/api/newest",
    "/api/update",
];

/// The files of the page: address, type and content.
const WEB: [(&str, &str, &[u8]); 5] = [
    ("/", "text/html; charset=utf-8", include_bytes!("../web/index.html")),
    ("/app.js", "text/javascript; charset=utf-8", include_bytes!("../web/app.js")),
    ("/theme.js", "text/javascript; charset=utf-8", include_bytes!("../web/theme.js")),
    ("/style.css", "text/css; charset=utf-8", include_bytes!("../web/style.css")),
    ("/icon.svg", "image/svg+xml", include_bytes!("../web/icon.svg")),
];

/// The local page. It only listens on this device, and it also requires a key: other
/// users or web pages can reach 127.0.0.1 too. The key travels in a custom header, so no
/// foreign page can send it.
pub struct Panel {
    core: Arc<Core>,
    key: String,
    pub addr: String,
    /// Single-use entry codes and when they expire.
    codes: Mutex<HashMap<String, Instant>>,
    /// Authorized downloads.
    tickets: Mutex<HashMap<String, Ticket>>,
}

struct Ticket {
    path: String,
    version: i64,
    until: Instant,
}

/// Tells a second process how to talk to the one already open.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Instance {
    pub addr: String,
    pub key: String,
}

impl Instance {
    fn file(home: &Path) -> PathBuf {
        home.join("panel.json")
    }

    pub fn read(home: &Path) -> anyhow::Result<Instance> {
        let data = fs::read(Instance::file(home))?;
        Ok(decode(serde_json::from_slice(&data)?)?)
    }
}

/// The fields of every request; each route looks at its own. It is read through
/// [`decode`], which lowercases the names.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Input {
    role: String,
    dir: String,
    #[serde(rename = "datadir")]
    data_dir: String,
    name: String,
    code: String,
    /// A recovery key.
    key: String,
    #[serde(rename = "keepdays")]
    keep_days: Option<i64>,
    start: String,
    path: String,
    version: i64,
    all: bool,
    to: i64,
    upto: i64,
    id: i64,
    minutes: i64,
    lan: Option<bool>,
    #[serde(rename = "neverhold")]
    never_hold: Option<bool>,
    skip: Option<Vec<String>>,
    #[serde(rename = "publichost")]
    public_host: Option<String>,
    autostart: Option<bool>,
    #[serde(rename = "keysaved")]
    key_saved: Option<bool>,
    paused: bool,
    what: String,
}

/// Reads the first JSON value of a body; what follows it doesn't matter.
fn parse(body: &[u8]) -> Option<Input> {
    let text = String::from_utf8_lossy(body);
    let value = serde_json::Deserializer::from_str(&text).into_iter::<Value>().next()?.ok()?;
    decode(value).ok()
}

/// The panel answering requests.
pub struct Serving {
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Serving {
    pub async fn close(self) {
        self.stop.cancel();
        let _ = self.task.await;
    }
}

impl Panel {
    /// Takes the address and leaves it written for a second process.
    pub fn open(core: Arc<Core>, fixed: &str) -> anyhow::Result<(Arc<Panel>, TcpListener)> {
        // The key is kept: an open tab still works after a restart.
        let old = Instance::read(&core.home).unwrap_or_default();
        let key = if old.key.len() < 40 { random_text() + &random_text() } else { old.key };
        let listener = listen(fixed, &old.addr).context("open the panel")?;
        let addr = listener.local_addr()?.to_string();
        let instance = Instance { addr, key };
        write_file(&Instance::file(&core.home), &serde_json::to_vec(&instance)?).context("couldn't write panel.json")?;
        let Instance { addr, key } = instance;
        Ok((Arc::new(Panel { core, key, addr, codes: Mutex::default(), tickets: Mutex::default() }), listener))
    }

    /// Starts answering. It has to be called inside the runtime.
    pub fn serve(self: &Arc<Self>, listener: TcpListener) -> io::Result<Serving> {
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let stop = CancellationToken::new();
        let task = tokio::spawn(self.clone().accept(listener, stop.clone()));
        Ok(Serving { stop, task })
    }

    async fn accept(self: Arc<Self>, listener: tokio::net::TcpListener, stop: CancellationToken) {
        let graceful = GracefulShutdown::new();
        let mut connections = JoinSet::new();
        loop {
            let stream = tokio::select! {
                () = stop.cancelled() => break,
                Some(_) = connections.join_next() => continue,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => stream,
                    Err(err) => {
                        error!(%err, "the panel can't accept connections");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            let _ = stream.set_nodelay(true);
            let panel = self.clone();
            let service = service_fn(move |req| {
                let panel = panel.clone();
                async move { Ok::<_, Infallible>(panel.answer(req).await) }
            });
            // The limit also covers the time between requests, so it isn't too short.
            let connection =
                http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(60)).serve_connection(TokioIo::new(stream), service);
            let connection = graceful.watch(connection);
            connections.spawn(async move {
                if let Err(err) = connection.await {
                    debug!(%err, "panel connection");
                }
            });
        }
        drop(listener);
        // Browsers leave connections open without using them: there is no point in waiting
        // long, and an update is waiting for this. The rest is cut on return.
        let _ = tokio::time::timeout(Duration::from_millis(300), graceful.shutdown()).await;
    }

    /// The address carries a code that expires right away: even if it stays visible in
    /// the browser's command line, it is no longer any use.
    pub fn enter_url(&self) -> String {
        let (code, now) = (random_text(), Instant::now());
        let mut codes = lock(&self.codes);
        codes.retain(|_, until| now <= *until);
        codes.insert(code.clone(), now + CODE_TTL);
        format!("http://{}/#c={code}", self.addr)
    }

    async fn answer(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        // A site can point its own name at 127.0.0.1: only the real address is served.
        let host = req.uri().authority().map(|a| a.as_str().as_bytes()).or_else(|| req.headers().get(header::HOST).map(HeaderValue::as_bytes));
        let mut res = if host == Some(self.addr.as_bytes()) { self.route(req).await } else { plain(StatusCode::MISDIRECTED_REQUEST, "wrong address") };
        let headers = res.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CONTENT_POLICY));
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        res
    }

    async fn route(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        let path = req.uri().path().to_owned();
        let posts = path == "/api/enter" || POSTS.contains(&path.as_str());
        match *req.method() {
            Method::GET | Method::HEAD if GETS.contains(&path.as_str()) => self.serve_call(req).await,
            Method::GET | Method::HEAD => match path.strip_prefix("/download/").and_then(|rest| rest.split_once('/')) {
                Some((ticket, name)) if !name.contains('/') => self.download(ticket).await,
                _ => page(&path),
            },
            Method::POST if path == "/api/enter" => self.enter(req).await,
            Method::POST if posts => self.serve_call(req).await,
            _ => {
                let mut res = plain(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
                res.headers_mut().insert(header::ALLOW, HeaderValue::from_static(if posts { "GET, HEAD, POST" } else { "GET, HEAD" }));
                res
            }
        }
    }

    async fn serve_call(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        let sent = req.headers().get(KEY_HEADER).map_or(&b""[..], HeaderValue::as_bytes);
        if !bool::from(sent.ct_eq(self.key.as_bytes())) {
            return reply(StatusCode::UNAUTHORIZED, &json!({ "error": LOCKED }));
        }
        let route = req.uri().path().to_owned();
        let result = if *req.method() == Method::POST {
            // What doesn't need a body doesn't mind a bad one.
            let input = read(req.into_body(), MAX_BODY).await.ok().and_then(|b| parse(&b)).context("invalid request");
            finish(self.post(route, input)).await
        } else {
            guard(self.get(&route, req.uri().query())).await
        };
        match result {
            Ok(out) => reply(StatusCode::OK, &out),
            Err(err) => reply(StatusCode::UNPROCESSABLE_ENTITY, &json!({ "error": format!("{err:#}") })),
        }
    }

    async fn get(&self, route: &str, query: Option<&str>) -> anyhow::Result<Value> {
        let (remote, names): (_, &[&str]) = match route {
            "/api/state" => return Ok(serde_json::to_value(self.core.state().await?)?),
            "/api/files" => (route::FILES, &["folder", "q"]),
            "/api/versions" => (route::VERSIONS, &["path"]),
            "/api/trash" => (route::TRASH, &[]),
            "/api/history" => (route::HISTORY, &["days", "offset"]),
            "/api/moment" => (route::MOMENT, &["at", "to", "upto", "folder", "after"]),
            _ => bail!("unknown route"),
        };
        let values: Vec<_> = names.iter().map(|name| (*name, rustbox_api::param(query, name))).collect();
        let params: Vec<_> = values.iter().filter(|(_, v)| !v.is_empty()).map(|(name, v)| (*name, v.as_str())).collect();
        if let Some(view) = self.core.view() {
            let get = |name| rustbox_api::param(query, name);
            if route == "/api/moment" {
                return Ok(serde_json::to_value(view.moment(&params).await?)?);
            }
            let list = match route {
                "/api/files" if !get("q").is_empty() => view.search(&get("q")).await,
                "/api/files" => view.list(&get("folder")).await,
                "/api/versions" => view.versions(&get("path")).await,
                "/api/trash" => view.trash().await,
                _ => return view.history(&[("days", &get("days")), ("offset", &get("offset"))]).await,
            };
            return Ok(serde_json::to_value(list?)?);
        }
        self.core.ask(Method::GET, remote, &params).await
    }

    /// It runs to the end even if the browser hangs up.
    async fn post(self: Arc<Self>, route: String, input: anyhow::Result<Input>) -> anyhow::Result<Value> {
        let core = self.core.clone();
        match route.as_str() {
            "/api/setup" => {
                let i = input?;
                if i.role == "host" {
                    core.setup_host(i.dir, i.data_dir, i.name, i.keep_days.unwrap_or(0), i.code).await?;
                } else {
                    core.setup_member(i.dir, i.code, i.name, i.key).await?;
                }
            }
            "/api/pick-folder" => {
                let start = PathBuf::from(input?.start);
                let dir = blocking(move || core.desktop.pick_folder.as_ref().context("type the path by hand")?(start)).await?;
                return Ok(json!({ "path": dir.unwrap_or_default().to_string_lossy() }));
            }
            "/api/restore" => {
                let i = input?;
                let restored = match core.view() {
                    Some(view) => view.restore(&i.path, i.version).await.and_then(|e| Ok(serde_json::to_value(e)?)),
                    None => core.ask(Method::POST, route::RESTORE, &[("path", &i.path), ("version", &i.version.to_string())]).await,
                };
                core.sync_now();
                return restored;
            }
            "/api/go-back" => {
                let i = input?;
                if i.upto <= 0 {
                    bail!("invalid request"); // what was seen has to be told, so that nothing newer is touched
                }
                let done = match core.view() {
                    Some(view) => view.go_back(i.to, i.upto, &i.path).await.and_then(|done| Ok(serde_json::to_value(done)?)),
                    None => core.ask(Method::POST, route::MOMENT, &[("to", &i.to.to_string()), ("upto", &i.upto.to_string()), ("folder", &i.path)]).await,
                };
                core.sync_now();
                return done;
            }
            "/api/held" => match input?.what.as_str() {
                "send" => core.answer(Answer::Send)?,
                "undo" => core.answer(Answer::Undo)?,
                _ => bail!("invalid request"),
            },
            "/api/download" => {
                let i = input?;
                return Ok(json!({ "url": self.ticket(i.path, i.version) }));
            }
            "/api/trash/empty" => {
                let i = input?;
                // A forgotten field must not empty everything.
                if i.path.is_empty() && !i.all {
                    bail!("the file is missing");
                }
                return Ok(json!({ "freedBytes": core.empty_trash(i.path).await? }));
            }
            "/api/invite" => {
                let code = core.invite().await?;
                return Ok(json!({ "qr": crate::share::qr(&code)?, "code": code, "minutes": rustbox_host::INVITE_TTL.as_secs() / 60 }));
            }
            "/api/share" => {
                let i = input?;
                let takes = match i.what.as_str() {
                    "get" => false,
                    "put" => true,
                    _ => bail!("invalid request"),
                };
                return core.share(i.path, takes, i.minutes).await;
            }
            "/api/unshare" => core.unshare(input?.id).await?,
            "/api/recovery-key" => return Ok(json!({ "key": core.recovery_key().await? })),
            "/api/recover" => core.recover(input?.code).await?,
            "/api/devices/remove" => core.remove_device(input?.id).await?,
            "/api/settings" => {
                let i = input?;
                core.apply(Settings {
                    keep_days: i.keep_days,
                    never_hold: i.never_hold,
                    skip: i.skip,
                    lan: i.lan,
                    public_host: i.public_host,
                    autostart: i.autostart,
                    key_saved: i.key_saved,
                })
                .await?;
            }
            "/api/pause" => {
                let on = input?.paused;
                blocking(move || core.set_paused(on)).await?;
            }
            "/api/folder" => core.recreate_folder(input?.dir).await?,
            "/api/unblock" => blocking(move || core.desktop.unblock.as_ref().context("not available on this system")?(())).await?,
            "/api/open" => {
                let i = input?;
                blocking(move || core.open_folder(&i.what, &i.path)).await?;
            }
            "/api/sync" => core.sync_now(),
            "/api/disconnect" => core.disconnect().await?,
            "/api/quit" => core.quit.ask(),
            "/api/newest" => {
                let newest = core.newest().await?;
                let page = newest.as_ref().map(|v| core.desktop.versions.page(v));
                return Ok(json!({ "version": newest, "page": page }));
            }
            "/api/update" => core.get_newest().await?,
            // Used by a second process to show the panel of the one already open.
            "/api/code" => return Ok(json!({ "url": self.enter_url() })),
            _ => bail!("unknown route"),
        }
        Ok(json!({}))
    }

    /// Trades a single-use code for the panel key.
    async fn enter(&self, req: Request<Incoming>) -> Response<Body> {
        let code = read(req.into_body(), 4096).await.ok().and_then(|b| parse(&b)).map(|i| i.code);
        let until = code.and_then(|code| lock(&self.codes).remove(&code));
        match until {
            Some(until) if Instant::now() <= until => reply(StatusCode::OK, &json!({ "key": self.key })),
            _ => reply(StatusCode::UNAUTHORIZED, &json!({ "error": USED })),
        }
    }

    fn ticket(&self, path: String, version: i64) -> String {
        let (id, now) = (random_text(), Instant::now());
        let address = format!("/download/{id}/{}", escape(base(&path), b"-_.~$&+=:@", ""));
        let mut tickets = lock(&self.tickets);
        tickets.retain(|_, t| now <= t.until);
        tickets.insert(id, Ticket { path, version, until: now + TICKET_TTL });
        address
    }

    /// Sends a file to the browser. A link can't carry the key in a header, so it uses a
    /// single-use permit.
    async fn download(&self, ticket: &str) -> Response<Body> {
        let ticket = lock(&self.tickets).remove(ticket);
        let Some(ticket) = ticket.filter(|t| Instant::now() <= t.until) else {
            return plain(StatusCode::GONE, "The download expired. Go back to the panel and ask for it again.");
        };
        let (length, body) = match guard(self.content(&ticket)).await {
            Ok(content) => content,
            Err(err) => return plain(StatusCode::BAD_GATEWAY, &format!("{err:#}")),
        };
        let mut res = Response::new(body);
        let headers = res.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
        if let Some(length) = length {
            headers.insert(header::CONTENT_LENGTH, length);
        }
        if let Ok(value) = HeaderValue::from_str(&attachment(base(&ticket.path))) {
            headers.insert(header::CONTENT_DISPOSITION, value);
        }
        res
    }
}

impl Panel {
    /// The content of a file and its size, if it's known.
    async fn content(&self, ticket: &Ticket) -> anyhow::Result<(Option<HeaderValue>, Body)> {
        if let Some(view) = self.core.view() {
            let (size, body) = view.content(&ticket.path, ticket.version).await?;
            return Ok((Some(size.into()), body));
        }
        let version = ticket.version.to_string();
        let mut params = vec![("path", ticket.path.as_str())];
        if ticket.version > 0 {
            params.push(("version", &version));
        }
        let from = self.core.request(Method::GET, route::CONTENT, &params).await?;
        let length = from.headers().get(header::CONTENT_LENGTH).cloned();
        Ok((length, from.into_body().map_err(io::Error::other).boxed_unsync()))
    }
}

fn listen(fixed: &str, last: &str) -> anyhow::Result<TcpListener> {
    if !fixed.is_empty() {
        let addr = fixed.parse::<SocketAddr>().ok().filter(|a| a.ip().to_canonical().is_loopback());
        return Ok(TcpListener::bind(addr.context("the panel can only listen on 127.0.0.1")?)?);
    }
    let usual = (DEFAULT_PANEL_PORT..DEFAULT_PANEL_PORT + 30).map(local_addr);
    let mut failure = anyhow!("there are no free ports");
    for addr in std::iter::once(last.to_owned()).chain(usual).filter(|a| a.starts_with("127.0.0.1:")) {
        match TcpListener::bind(&addr) {
            Ok(listener) => return Ok(listener),
            Err(err) => failure = err.into(),
        }
    }
    Err(failure)
}

/// 130 random bits that can go anywhere.
fn random_text() -> String {
    rand::random::<[u8; 26]>().iter().map(|b| char::from(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[usize::from(b % 32)])).collect()
}

fn full(status: StatusCode, kind: &'static str, data: impl Into<Bytes>) -> Response<Body> {
    let mut res = Response::new(Full::new(data.into()).map_err(|never| match never {}).boxed_unsync());
    *res.status_mut() = status;
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    res
}

fn plain(status: StatusCode, text: &str) -> Response<Body> {
    full(status, "text/plain; charset=utf-8", format!("{text}\n"))
}

fn reply(status: StatusCode, value: &Value) -> Response<Body> {
    full(status, "application/json; charset=utf-8", format!("{value}\n"))
}

/// The files of the page.
fn page(path: &str) -> Response<Body> {
    if path == "/index.html" {
        let mut res = plain(StatusCode::MOVED_PERMANENTLY, "Moved Permanently");
        res.headers_mut().insert(header::LOCATION, HeaderValue::from_static("./"));
        return res;
    }
    match WEB.iter().find(|(address, ..)| *address == path) {
        Some((_, kind, data)) => full(StatusCode::OK, kind, *data),
        None => plain(StatusCode::NOT_FOUND, "404 page not found"),
    }
}

/// The last part of a path, as Go's `path.Base`.
fn base(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit('/').next() {
        Some(name) if !name.is_empty() => name,
        _ if path.is_empty() => ".",
        _ => "/",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs() {
        let i = parse(br#"{"ROLE":"host","dataDir":"d","DATADIR":null,"keepDays":30,"publicHost":"","lan":false,"other":[1]} trailing"#).unwrap();
        assert_eq!((i.role.as_str(), i.keep_days, i.public_host.as_deref(), i.lan, i.autostart), ("host", Some(30), Some(""), Some(false), None));
        assert_eq!(parse(br#"{"dataDir":"d"}"#).unwrap().data_dir, "d");
        assert!(parse(b"null").is_some() && parse(b"{}").is_some());
        for bad in ["", "[]", "\"x\"", "{", r#"{"version":"1"}"#, r#"{"version":1.5}"#, r#"{"all":1}"#] {
            assert!(parse(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    /// The expected values come from Go's `path.Base` and `url.PathEscape`.
    #[test]
    fn download_addresses() {
        for (path, want) in [
            ("docs/note.txt", "note.txt"),
            ("a", "a"),
            ("a/b/", "b"),
            ("", "."),
            ("//", "%2F"),
            ("x/ñ 1$&+=:@,;?!'()*~", "%C3%B1%201$&+=:@%2C%3B%3F%21%27%28%29%2A~"),
        ] {
            assert_eq!(escape(base(path), b"-_.~$&+=:@", ""), want, "{path}");
        }
    }

    #[test]
    fn codes_are_long_and_different() {
        let (a, b) = (random_text(), random_text());
        assert!(a != b && a.len() == 26 && a.bytes().all(|c| c.is_ascii_uppercase() || (b'2'..=b'7').contains(&c)));
    }
}
