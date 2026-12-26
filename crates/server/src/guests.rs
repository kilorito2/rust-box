//! Links for someone without Rust Box, such as a phone: a page that hands over a file or a
//! folder, or that takes files into one. They only live in memory, for a limited time.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use bytes::Bytes;
use hyper::StatusCode;
use hyper::header::{ALLOW, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, HeaderValue, REFERRER_POLICY};
use hyper::http::request::Parts;
use rustbox_api::{Entry, attachment, validate_path};
use rustbox_meta::Write;
use serde::Serialize;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::spawn_blocking;

use crate::body::{self, Received};
use crate::fail::{Fail, invalid, not_found};
use crate::query::Query;
use crate::{LIST_LIMIT, Reply, Server, UPLOAD_QUEUE, blocking, download, feed, lock, ok};

/// Where they are. What follows is the secret.
pub const PREFIX: &str = "/s/";
/// Who the history says that sent a file.
pub const NAME: &str = "Phone link";
const MAX_LINKS: usize = 50;
/// The longest a link can last.
pub const MAX_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How many `name (2)` to try before giving up.
const MAX_COPIES: usize = 10_000;

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const PAGE: &str = include_str!("../web/guest.html");
const STYLE: &str = include_str!("../web/guest.css");
const SCRIPT: &str = include_str!("../web/guest.js");

#[derive(Clone, Debug)]
pub struct Guest {
    pub id: u64,
    /// The file or folder, "" being the whole folder.
    pub path: String,
    pub is_dir: bool,
    /// It takes files instead of handing them over.
    pub takes: bool,
    pub until: Instant,
}

#[derive(Default)]
pub struct Guests {
    links: HashMap<String, Guest>,
    last: u64,
}

/// A row of the page, with the path inside what is shared.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    path: String,
    is_dir: bool,
    size: i64,
}

impl Server {
    /// Creates a link to a file or folder and returns its secret. It blocks.
    pub fn share(&self, path: &str, takes: bool, ttl: Duration) -> anyhow::Result<(Guest, String)> {
        anyhow::ensure!(!self.meta.sealed(), "the files are encrypted end to end: only your devices can read them");
        anyhow::ensure!(!ttl.is_zero() && ttl <= MAX_TTL, "a link lasts up to 24 hours");
        let (path, is_dir) = if path.is_empty() {
            (String::new(), true)
        } else {
            let entry = self.meta.get(path).ok().filter(|e| !e.deleted).context("that isn't in the folder anymore")?;
            (entry.path, entry.is_dir)
        };
        anyhow::ensure!(is_dir || !takes, "files can only be received in a folder");
        let secret = crate::hex(&rand::random::<[u8; 20]>());
        let mut guests = lock(&self.guests);
        guests.sweep();
        anyhow::ensure!(guests.links.len() < MAX_LINKS, "there are too many open links: stop one first");
        guests.last += 1;
        let guest = Guest { id: guests.last, path, is_dir, takes, until: Instant::now() + ttl };
        guests.links.insert(secret.clone(), guest.clone());
        Ok((guest, secret))
    }

    /// The links that still work, the oldest first.
    pub fn shared_links(&self) -> Vec<Guest> {
        let mut guests = lock(&self.guests);
        guests.sweep();
        let mut list: Vec<_> = guests.links.values().cloned().collect();
        list.sort_by_key(|g| g.id);
        list
    }

    /// Ends a link. What is being sent through it finishes.
    pub fn unshare(&self, id: u64) {
        lock(&self.guests).links.retain(|_, g| g.id != id);
    }

    fn guest(&self, secret: &str) -> Option<Guest> {
        let mut guests = lock(&self.guests);
        guests.sweep();
        guests.links.get(secret).cloned()
    }

    /// Answers whoever has a link. `rest` is the address after [`PREFIX`].
    pub(crate) async fn visit(self: &Arc<Self>, head: &Parts, rest: &str, received: &mut Received) -> Reply {
        let mut reply = self.serve(head, rest, received).await.unwrap_or_else(|fail| fail.about(head, "/s"));
        reply.headers_mut().insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
        reply.headers_mut().insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        Ok(reply)
    }

    async fn serve(self: &Arc<Self>, head: &Parts, rest: &str, received: &mut Received) -> Reply {
        let reading = matches!(head.method.as_str(), "GET" | "HEAD");
        match rest {
            "guest.css" if reading => return Ok(body::page(StatusCode::OK, "text/css; charset=utf-8", STYLE)),
            "guest.js" if reading => return Ok(body::page(StatusCode::OK, "text/javascript; charset=utf-8", SCRIPT)),
            _ => {}
        }
        let (secret, what) = rest.split_once('/').unwrap_or((rest, ""));
        let Some(guest) = self.guest(secret) else {
            if what.is_empty() && reading {
                return Ok(body::page(StatusCode::GONE, "text/html; charset=utf-8", PAGE)); // the page explains it
            }
            return Err(Fail::Known(StatusCode::GONE, "link_ended", "this link has ended".into()));
        };
        let (s, query) = (self.clone(), Query::parse(head.uri.query().unwrap_or_default()));
        match (head.method.as_str(), what) {
            ("GET" | "HEAD", "") => Ok(body::page(StatusCode::OK, "text/html; charset=utf-8", PAGE)),
            ("GET" | "HEAD", "list") => blocking(move || s.guest_list(&guest, &query)).await,
            ("GET" | "HEAD", "get") if !guest.takes => blocking(move || s.guest_get(&guest, &query)).await,
            ("PUT", "put") if guest.takes => self.guest_put(guest, &query, received).await,
            (_, "" | "list" | "get" | "put") => {
                let mut res = body::text(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed\n");
                res.headers_mut().insert(ALLOW, HeaderValue::from_static(if what == "put" { "PUT" } else { "GET, HEAD" }));
                Ok(res)
            }
            _ => Err(not_found()),
        }
    }

    fn guest_list(&self, guest: &Guest, query: &Query) -> Reply {
        let name = guest.path.rsplit('/').next().unwrap_or_default();
        let (mut rows, mut more) = (Vec::new(), false);
        if !guest.takes {
            let row = |e: Entry, path: &str| Row { path: path.to_owned(), is_dir: e.is_dir, size: e.size };
            if guest.is_dir {
                let list = self.meta.children(&guest.inside(&query.get("folder"))?, LIST_LIMIT)?;
                more = list.more;
                rows.extend(list.files.into_iter().filter_map(|e| Some(row(e.clone(), guest.outside(&e.path)?))));
            } else {
                rows.push(row(self.meta.get(&guest.path)?, name));
            }
        }
        let seconds = guest.until.saturating_duration_since(Instant::now()).as_secs();
        ok(&json!({ "name": name, "isDir": guest.is_dir, "isTaking": guest.takes, "secondsLeft": seconds, "files": rows, "hasMore": more }))
    }

    fn guest_get(&self, guest: &Guest, query: &Query) -> Reply {
        let path = if guest.is_dir { guest.inside(&query.get("path"))? } else { guest.path.clone() };
        let (entry, file) = self.open_current(&path)?;
        let name = entry.path.rsplit('/').next().unwrap_or_default().to_owned();
        let mut res = download(&entry, file, None)?;
        // Always saved, never shown: a page among the files would run with this address.
        res.headers_mut().insert(CONTENT_DISPOSITION, HeaderValue::from_str(&attachment(&name)).context("write the headers")?);
        Ok(res)
    }

    async fn guest_put(self: &Arc<Self>, guest: Guest, query: &Query, received: &mut Received) -> Reply {
        let mut put = Write { path: guest.inside(&tidy(&query.get("name")))?, client: NAME.into(), ..Write::default() };
        put.mtime = query.get("mtime").parse().ok().filter(|t| *t > 0).unwrap_or(0);
        let s = self.clone();
        let (queue, pieces) = mpsc::channel(UPLOAD_QUEUE);
        let (ready, accepted) = oneshot::channel();
        let work = spawn_blocking(move || s.guest_receive(put, ready, pieces));
        feed(received, queue, accepted).await;
        work.await.context("receive a content")?
    }

    fn guest_receive(&self, mut put: Write, ready: oneshot::Sender<()>, mut pieces: mpsc::Receiver<Option<Bytes>>) -> Reply {
        let mut upload = self.disk.upload_unknown();
        let _ = ready.send(());
        while let Some(data) = pieces.blocking_recv().ok_or_else(|| invalid("request interrupted"))? {
            upload.write(&data)?;
        }
        put.sha256 = upload.settle();
        let _hold = self.hold(&put.sha256);
        put.size = upload.finish()?.try_into().context("size of the content")?;
        let wanted = put.path.clone();
        for n in 1..MAX_COPIES {
            put.path = if n == 1 { wanted.clone() } else { numbered(&wanted, n) };
            if validate_path(&put.path).is_err() {
                break; // the number made it too long
            }
            match self.meta.get(&put.path) {
                Err(rustbox_meta::Error::NotFound) => put.base = 0,
                Ok(e) if e.deleted => put.base = e.version,
                // Sent again after a cut: it's already here.
                Ok(e) if !e.is_dir && e.sha256 == put.sha256 => put.path = e.path,
                Ok(_) => continue,
                Err(e) => return Err(e.into()),
            }
            match self.meta.put(&put) {
                Err(rustbox_meta::Error::VersionConflict | rustbox_meta::Error::PathCollision) => {} // somebody took it just now
                done => {
                    let name = done?.path;
                    return ok(&json!({ "name": name.rsplit('/').next() }));
                }
            }
        }
        self.leave(&put.sha256);
        Err(Fail::Known(StatusCode::CONFLICT, rustbox_api::code::PATH_COLLISION, "there is no free name for that file".into()))
    }
}

impl Guests {
    fn sweep(&mut self) {
        let now = Instant::now();
        self.links.retain(|_, g| now < g.until);
    }
}

impl Guest {
    /// Where something of the page really is. It can't get out of what is shared.
    fn inside(&self, path: &str) -> Result<String, Fail> {
        let full = match (self.path.as_str(), path) {
            (base, "") => return Ok(base.to_owned()),
            ("", path) => path.to_owned(),
            (base, path) => {
                validate_path(path).map_err(|_| not_found())?;
                format!("{base}/{path}")
            }
        };
        validate_path(&full).map_err(|e| invalid(e.to_string()))?;
        Ok(full)
    }

    fn outside<'a>(&self, path: &'a str) -> Option<&'a str> {
        if self.path.is_empty() { Some(path) } else { path.get(self.path.len() + 1..) }
    }
}

/// Phones allow names that Windows doesn't, and none of them should be a reason to lose
/// a photo.
fn tidy(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = name.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    if validate_path(clean).is_ok() {
        return clean.to_owned();
    }
    let other = format!("file_{clean}");
    if !clean.is_empty() && validate_path(&other).is_ok() { other } else { "file".into() }
}

/// `photo.jpg` → `photo (2).jpg`.
fn numbered(path: &str, n: usize) -> String {
    let start = path.rfind('/').map_or(0, |i| i + 1);
    match path[start..].rfind('.').filter(|dot| *dot > 0) {
        Some(dot) => format!("{} ({n}){}", &path[..start + dot], &path[start + dot..]),
        None => format!("{path} ({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_a_phone() {
        for (name, want) in [
            ("IMG_1.HEIC", "IMG_1.HEIC"),
            ("a: b?.jpg", "a_ b_.jpg"),
            ("../../x.txt", "x.txt"),
            ("C:\\y\\x.txt", "x.txt"),
            ("", "file"),
            ("..", "file"),
            ("CON", "file_CON"),
            ("dots. ", "dots"),
            ("a\0b", "a_b"),
        ] {
            assert_eq!(tidy(name), want, "{name:?}");
        }
    }

    #[test]
    fn free_names() {
        for (path, want) in [("a.b/photo.jpg", "a.b/photo (2).jpg"), ("a.b/photo", "a.b/photo (2)"), (".hidden", ".hidden (2)"), ("x.tar.gz", "x.tar (2).gz")] {
            assert_eq!(numbered(path, 2), want);
        }
    }
}
