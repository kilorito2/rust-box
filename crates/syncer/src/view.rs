//! What is stored where the files are encrypted end to end, for the interface. The server
//! can't put these answers together, because it doesn't know what it has.

use std::collections::HashMap;
use std::collections::hash_map::Entry as Slot;
use std::sync::Arc;

use anyhow::anyhow;
use bytes::{Bytes, BytesMut};
use data_encoding::HEXLOWER;
use http_body_util::BodyExt;
use hyper::Method;
use hyper::header::HeaderMap;
use rustbox_api::parts::{MAX_ASK, MAX_CHUNK};
use rustbox_api::{Changes, Entry, FileList, Fingerprint, Invite, InviteRequest, Status, code, header, key, route};
use rustbox_link::{Body, Client, body};
use rustbox_vault::{Key, Name, Vault};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::sync::{Mutex, mpsc};
use tokio::task::spawn_blocking;
use tokio::time::timeout;

use crate::decide::DIR_HASH;
use crate::fault::Fault;
use crate::remote::{Cached, JSON_TIMEOUT, Outgoing, QUEUE, Remote, fill, panicked, read_names, text, too_slow};
use crate::scan::Found;

/// The most that a list shows.
const LIMIT: usize = 2000;

pub const OFFLINE: &str = "can't reach the device that stores the files: check that it's on and connected";

/// Reads and manages files that are encrypted end to end.
#[derive(Clone)]
pub struct View {
    pub(crate) remote: Remote,
    vault: Arc<Vault>,
    catalog: Arc<Mutex<Catalog>>,
}

/// Every path of the server, to be able to search. It's asked for the first time it's
/// needed; then, only what changed.
#[derive(Default)]
struct Catalog {
    server: String,
    seq: i64,
    entries: HashMap<String, Entry>,
}

/// The message is for people.
fn explain(fault: Fault) -> anyhow::Error {
    match fault {
        Fault::Unreachable(err) => {
            tracing::debug!(err = format!("{err:#}"), "the server doesn't answer");
            anyhow!(OFFLINE)
        }
        fault => anyhow!(fault.reason()),
    }
}

fn altered() -> Fault {
    anyhow!("the server answered about something else").into()
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

impl View {
    pub fn new(client: Client, token: String, vault: Key) -> View {
        let vault = Arc::new(Vault::new(vault));
        View { remote: Remote::new(client, token, Some(vault.clone()), false), vault, catalog: Arc::default() }
    }

    async fn ask<T: DeserializeOwned>(&self, method: Method, route: &str, params: &[(&str, &str)], data: Vec<u8>) -> Result<T, Fault> {
        let ask = async { crate::remote::decode(self.remote.send(method, route, params, HeaderMap::new(), body(data)).await?, self.remote.stall).await };
        timeout(JSON_TIMEOUT, ask).await.unwrap_or_else(|_| Err(too_slow()))
    }

    async fn entries(&self, route: &str, params: &[(&str, &str)]) -> Result<FileList, Fault> {
        let list: FileList = self.ask(Method::GET, route, params, Vec::new()).await?;
        Ok(FileList { files: list.files.into_iter().map(|e| self.remote.open(e)).collect::<Result<_, _>>()?, more: list.more })
    }

    /// What the server says about itself without knowing what the files are.
    pub async fn history(&self, params: &[(&str, &str)]) -> anyhow::Result<Value> {
        self.ask(Method::GET, route::HISTORY, params, Vec::new()).await.map_err(explain)
    }

    pub async fn status(&self) -> anyhow::Result<Status> {
        let mut status: Status = self.ask(Method::GET, route::STATUS, &[], Vec::new()).await.map_err(explain)?;
        // Syncing already warns about what was altered.
        status.activity = status.activity.into_iter().filter_map(|e| self.remote.open(e).ok()).collect();
        Ok(status)
    }

    /// What is inside a folder; "" is the main one.
    pub async fn list(&self, folder: &str) -> anyhow::Result<FileList> {
        self.list_now(folder).await.map_err(explain)
    }

    async fn list_now(&self, folder: &str) -> Result<FileList, Fault> {
        let at = if folder.is_empty() { String::new() } else { self.remote.at(folder)? };
        let mut list = self.entries(route::FILES, &[("folder", &at)]).await?;
        let within = key(folder);
        if list.more {
            // The server chose which ones fit without knowing their names.
            return self.pick(|k| parent(k) == within).await;
        }
        if list.files.iter().any(|e| e.deleted || key(parent(&e.path)) != within) {
            return Err(altered());
        }
        sort(&mut list.files);
        Ok(list)
    }

    /// The files and folders that have `text` in their path.
    pub async fn search(&self, text: &str) -> anyhow::Result<FileList> {
        let text = key(text);
        self.pick(|k| k.contains(&text)).await.map_err(explain)
    }

    async fn pick(&self, fits: impl Fn(&str) -> bool) -> Result<FileList, Fault> {
        let mut catalog = self.catalog.lock().await;
        self.update(&mut catalog).await?;
        let mut files: Vec<_> = catalog.entries.iter().filter(|(k, e)| !e.deleted && fits(k)).map(|(_, e)| e.clone()).collect();
        drop(catalog);
        sort(&mut files);
        let more = files.len() > LIMIT;
        files.truncate(LIMIT);
        Ok(FileList { files, more })
    }

    async fn update(&self, catalog: &mut Catalog) -> Result<(), Fault> {
        loop {
            let page: Changes = self.remote.changes(catalog.seq).await?;
            if page.server_id != catalog.server || page.latest_seq < catalog.seq {
                // It's another one, or an old copy was put back.
                let fresh = catalog.seq == 0;
                *catalog = Catalog { server: page.server_id.clone(), ..Catalog::default() };
                if !fresh {
                    continue;
                }
            }
            let before = catalog.seq;
            for e in page.changes {
                catalog.seq = catalog.seq.max(e.seq);
                catalog.entries.insert(key(&e.path), Entry { sha256: String::new(), ..e }); // it takes up room, and nobody asks for it
            }
            if !page.has_more {
                return Ok(());
            }
            if catalog.seq == before {
                return Err(altered()); // it would never end
            }
        }
    }

    /// The deleted files that can be recovered.
    pub async fn trash(&self) -> anyhow::Result<FileList> {
        self.entries(route::TRASH, &[]).await.map_err(explain)
    }

    pub async fn versions(&self, path: &str) -> anyhow::Result<FileList> {
        self.versions_now(path).await.map_err(explain)
    }

    async fn versions_now(&self, path: &str) -> Result<FileList, Fault> {
        let list = self.entries(route::VERSIONS, &[("path", &self.remote.at(path)?)]).await?;
        if list.files.iter().any(|e| key(&e.path) != key(path)) {
            return Err(altered());
        }
        Ok(list)
    }

    /// Creates a new version with the content of an earlier one.
    pub async fn restore(&self, path: &str, version: i64) -> anyhow::Result<Entry> {
        self.restore_now(path, version).await.map_err(explain)
    }

    async fn restore_now(&self, path: &str, version: i64) -> Result<Entry, Fault> {
        let versions = self.versions_now(path).await?.files;
        let old = versions.iter().find(|e| e.version == version && !e.is_dir).ok_or_else(|| anyhow!("that version is no longer there"))?;
        let base = versions.iter().map(|e| e.version).max().unwrap_or(0);
        // New mtime: restoring is a change made today, and programs notice it that way.
        let mtime = OffsetDateTime::now_utc().unix_timestamp_nanos().try_into().unwrap_or(0);
        let file = Cached { found: Found { path: old.path.clone(), is_dir: false, size: old.size, mtime }, hash: old.sha256.clone(), cuts: None };
        match self.remote.put(base, &file).await {
            Err(e) if e.has_code(code::FOLDER_MISSING) => {}
            result => return result,
        }
        let mut catalog = self.catalog.lock().await;
        self.update(&mut catalog).await?;
        for (i, _) in old.path.match_indices('/') {
            let folder = &old.path[..i];
            let base = match catalog.entries.entry(key(folder)) {
                Slot::Occupied(e) if !e.get().deleted => continue,
                Slot::Occupied(e) => e.get().version,
                Slot::Vacant(_) => 0,
            };
            let found = Found { path: folder.to_owned(), is_dir: true, ..Found::default() };
            self.remote.put(base, &Cached { found, hash: DIR_HASH.into(), cuts: None }).await?;
        }
        drop(catalog);
        self.remote.put(base, &file).await
    }

    /// Permanently removes a deleted file, or all of them if `path` is "". Returns how much
    /// space it freed.
    pub async fn empty_trash(&self, path: &str) -> anyhow::Result<u64> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Freed {
            freed_bytes: u64,
        }
        let ask = async {
            let at = if path.is_empty() { String::new() } else { self.remote.at(path)? };
            let which = if path.is_empty() { ("all", "1") } else { ("path", at.as_str()) };
            // It may have a lot to tidy up.
            let res = self.remote.send(Method::DELETE, route::TRASH, &[which], HeaderMap::new(), body("")).await?;
            crate::remote::decode::<Freed>(res, self.remote.stall).await
        };
        Ok(ask.await.map_err(explain)?.freed_bytes)
    }

    pub async fn unlink(&self, device: i64) -> anyhow::Result<()> {
        self.ask::<Value>(Method::DELETE, route::DEVICES, &[("id", &device.to_string())], Vec::new()).await.map_err(explain)?;
        Ok(())
    }

    /// Generates a code to link another device, with the key of the files in it.
    pub async fn invite(&self, hosts: &[String], fingerprint: &str) -> anyhow::Result<String> {
        let fingerprint: Fingerprint = HEXLOWER.decode(fingerprint.as_bytes())?.try_into().map_err(|_| anyhow!("the server's fingerprint is damaged"))?;
        let invite = Invite::new(&fingerprint, hosts).with_vault(*self.vault.key().bytes());
        let ask = serde_json::to_vec(&InviteRequest { secret: invite.secret_text() })?;
        self.ask::<Value>(Method::POST, route::INVITES, &[], ask).await.map_err(explain)?;
        Ok(invite.to_string())
    }

    /// The content of a file and its size; `version` 0 is the current one. It's cut before
    /// the end if it turns out not to be what a device wrote.
    pub async fn content(&self, path: &str, version: i64) -> anyhow::Result<(u64, Body)> {
        self.content_now(path, version).await.map_err(explain)
    }

    async fn content_now(&self, path: &str, version: i64) -> Result<(u64, Body), Fault> {
        let (at, wanted) = (self.remote.at(path)?, version.to_string());
        let mut params = vec![("path", at.as_str()), ("parts", "list")];
        if version > 0 {
            params.push(("version", &wanted));
        }
        let res = self.remote.send(Method::GET, route::CONTENT, &params, HeaderMap::new(), body("")).await?;
        let base = self.remote.received(&at, &res)?.base;
        if (version > 0 && base.version != version) || text(&res, header::PARTS) != "list" {
            return Err(altered());
        }
        let size = self.vault.open(&at, base.version, text(&res, header::SEALED))?.size.unsigned_abs();
        let (names, _) = read_names(&mut res.into_body(), self.remote.stall).await?;
        if names.is_empty() != (size == 0) {
            return Err(altered());
        }
        let (queue, chunks) = mpsc::channel(QUEUE);
        let (view, path) = (self.clone(), path.to_owned());
        tokio::spawn(async move {
            if let Err(err) = view.deliver(&names, size, &base.hash, &queue).await {
                tracing::warn!(path, %err, "the download was cut");
            }
        });
        Ok((size, Outgoing { chunks, left: Some(size) }.boxed_unsync()))
    }

    /// Hands over a content in order. The last piece waits until everything is known to be
    /// right: without it, nobody takes the file for a complete one.
    async fn deliver(&self, names: &[Name], size: u64, hash: &str, queue: &mpsc::Sender<Option<Bytes>>) -> Result<(), Fault> {
        let (mut sum, mut total, mut held) = (Sha256::new(), 0, None);
        for some in names.chunks(MAX_ASK) {
            let ask = body(some.as_flattened().to_vec());
            let mut from = self.remote.send(Method::POST, route::CHUNKS, &[], HeaderMap::new(), ask).await?.into_body();
            let mut data = BytesMut::new();
            for name in some {
                fill(&mut from, &mut data, 4, self.remote.stall).await?;
                let length = data.split_to(4).iter().rev().fold(0, |n, b| n << 8 | usize::from(*b));
                if length > MAX_CHUNK {
                    return Err(altered());
                }
                fill(&mut from, &mut data, length, self.remote.stall).await?;
                let (vault, name, sealed) = (self.vault.clone(), *name, data.split_to(length));
                let open = move || {
                    let chunk = vault.open_chunk(&name, &sealed)?;
                    sum.update(&chunk);
                    anyhow::Ok((sum, chunk))
                };
                let chunk;
                (sum, chunk) = spawn_blocking(open).await.map_err(panicked)??;
                total += chunk.len() as u64;
                if let Some(ready) = held.replace(Bytes::from(chunk))
                    && queue.send(Some(ready)).await.is_err()
                {
                    return Ok(()); // nobody wants it anymore
                }
            }
        }
        if total != size || HEXLOWER.encode(&sum.finalize()) != hash {
            return Err(altered());
        }
        let _ = queue.send(held).await;
        Ok(())
    }
}

/// Folders first, and then by name.
fn sort(files: &mut [Entry]) {
    files.sort_by_cached_key(|e| (!e.is_dir, key(&e.path)));
}
