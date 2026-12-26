//! What is stored where the files are encrypted end to end, for the interface. The server
//! can't put these answers together, because it doesn't know what it has. A phone also uses
//! it with the other servers, which know more but answer the same questions.

use std::cmp::Reverse;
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
use rustbox_api::{Changes, Difference, Entry, FileList, Fingerprint, Invite, InviteRequest, Moment, Rewound, Status, Totals, code, header, key, route};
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

/// Reads and manages files without having them, encrypted end to end or not.
#[derive(Clone)]
pub struct View {
    pub(crate) remote: Remote,
    pub(crate) catalog: Arc<Mutex<Catalog>>,
}

/// Every path of the server, to be able to search. It's asked for the first time it's
/// needed; then, only what changed.
#[derive(Default)]
pub(crate) struct Catalog {
    server: String,
    seq: i64,
    pub(crate) entries: HashMap<String, Entry>,
}

/// The message is for people.
pub(crate) fn explain(fault: Fault) -> anyhow::Error {
    match fault {
        Fault::Unreachable(err) => {
            tracing::debug!(err = format!("{err:#}"), "the server doesn't answer");
            anyhow!(OFFLINE)
        }
        fault => anyhow!(fault.reason()),
    }
}

pub(crate) fn altered() -> Fault {
    anyhow!("the server answered about something else").into()
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

impl View {
    pub fn new(client: Client, token: String, vault: Key) -> View {
        View { remote: Remote::new(client, token, Some(Arc::new(Vault::new(vault))), false), catalog: Arc::default() }
    }

    /// The same for a server that can read the files.
    pub fn plain(client: Client, token: String) -> View {
        View { remote: Remote::new(client, token, None, false), catalog: Arc::default() }
    }

    fn vault(&self) -> anyhow::Result<Arc<Vault>> {
        self.remote.vault.clone().ok_or_else(|| anyhow!("these files aren't encrypted end to end"))
    }

    pub(crate) async fn ask<T: DeserializeOwned>(&self, method: Method, route: &str, params: &[(&str, &str)], data: Vec<u8>) -> Result<T, Fault> {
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
        if list.more && self.remote.vault.is_some() {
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
        if self.remote.vault.is_none() {
            return self.entries(route::FILES, &[("q", text)]).await.map_err(explain);
        }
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

    pub(crate) async fn update(&self, catalog: &mut Catalog) -> Result<(), Fault> {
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

    pub(crate) async fn versions_now(&self, path: &str) -> Result<FileList, Fault> {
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
        self.write(base, &file).await
    }

    /// Writes a version, bringing back the folders it's in if they were deleted.
    async fn write(&self, base: i64, file: &Cached) -> Result<Entry, Fault> {
        match self.remote.put(base, file).await {
            Err(e) if e.has_code(code::FOLDER_MISSING) => {}
            result => return result,
        }
        self.make_parents(&file.found.path).await?;
        self.remote.put(base, file).await
    }

    /// Creates the folders that `path` is in, if they aren't there.
    pub(crate) async fn make_parents(&self, path: &str) -> Result<(), Fault> {
        let mut catalog = self.catalog.lock().await;
        self.update(&mut catalog).await?;
        for (i, _) in path.match_indices('/') {
            let folder = &path[..i];
            let base = match catalog.entries.entry(key(folder)) {
                Slot::Occupied(e) if !e.get().deleted => continue,
                Slot::Occupied(e) => e.get().version,
                Slot::Vacant(_) => 0,
            };
            let found = Found { path: folder.to_owned(), is_dir: true, ..Found::default() };
            self.remote.put(base, &Cached { found, hash: DIR_HASH.into(), cuts: None }).await?;
        }
        Ok(())
    }

    /// A page of what isn't as it was at some moment. `params` are those of
    /// [`route::MOMENT`], with the folder as people see it.
    pub async fn moment(&self, params: &[(&str, &str)]) -> anyhow::Result<Moment> {
        self.moment_now(params).await.map_err(explain)
    }

    async fn moment_now(&self, params: &[(&str, &str)]) -> Result<Moment, Fault> {
        let folder = params.iter().find(|(name, _)| *name == "folder").map_or("", |(_, v)| *v);
        let at = if folder.is_empty() { String::new() } else { self.remote.at(folder)? };
        let params: Vec<_> = params.iter().map(|(name, v)| (*name, if *name == "folder" { at.as_str() } else { *v })).collect();
        let mut moment: Moment = self.ask(Method::GET, route::MOMENT, &params, Vec::new()).await?;
        let within = |e: &Entry| folder.is_empty() || key(&e.path) == key(folder) || key(&e.path).starts_with(&format!("{}/", key(folder)));
        let open = |d: Difference| {
            let d = Difference { now: self.remote.open(d.now)?, was: d.was.map(|w| self.remote.open(w)).transpose()?, lost: d.lost };
            let same = d.was.as_ref().is_none_or(|w| key(&w.path) == key(&d.now.path));
            if same && within(&d.now) { Ok(d) } else { Err(altered()) }
        };
        moment.differences = moment.differences.into_iter().map(open).collect::<Result<_, _>>()?;
        Ok(moment)
    }

    /// Puts everything back as it was. The server can't do it on its own, so here it isn't
    /// all at once: if it's cut, asking again goes on with what is left.
    pub async fn go_back(&self, to: i64, upto: i64, folder: &str) -> anyhow::Result<Rewound> {
        self.go_back_now(to, upto, folder).await.map_err(explain)
    }

    async fn go_back_now(&self, to: i64, upto: i64, folder: &str) -> Result<Rewound, Fault> {
        let (to, upto) = (to.to_string(), upto.to_string());
        let (mut all, mut after) = (Vec::new(), 0);
        loop {
            let from = after.to_string();
            let page = self.moment_now(&[("to", &to), ("upto", &upto), ("folder", folder), ("after", &from)]).await?;
            let last = page.differences.last().map_or(0, |d| d.now.seq);
            all.extend(page.differences);
            if !page.has_more {
                break;
            }
            if last <= after {
                return Err(altered()); // it would never end
            }
            after = last;
        }
        let latest = || async { Ok::<_, Fault>(self.moment_now(&[("to", "0"), ("after", &i64::MAX.to_string())]).await?.upto) };
        let before = latest().await?;
        let mut totals = Totals::default();
        all.retain(|d| {
            if d.lost {
                totals.count(d);
            }
            !d.lost
        });
        // First goes what makes room, from the inside out.
        all.sort_by_cached_key(|d| (d.now.is_dir, Reverse(key(&d.now.path))));
        let mut versions = HashMap::new();
        for d in &all {
            let mut version = d.now.version;
            if !d.now.deleted && d.was.as_ref().is_none_or(|w| w.is_dir != d.now.is_dir) {
                match self.remote.delete(&d.now).await {
                    Ok(e) => {
                        version = e.version;
                        if d.was.is_none() {
                            totals.count(d);
                        }
                    }
                    Err(e) if e.has_code(code::PATH_COLLISION) || e.has_code(code::VERSION_CONFLICT) => totals.kept += 1,
                    Err(e) => return Err(e),
                }
            }
            versions.insert(key(&d.now.path), version);
        }
        all.sort_by_cached_key(|d| (!d.was.as_ref().is_some_and(|w| w.is_dir), key(&d.now.path)));
        for d in &all {
            let Some(was) = &d.was else { continue };
            let base = versions.get(&key(&was.path)).copied().unwrap_or(0);
            let found = Found { path: was.path.clone(), is_dir: was.is_dir, size: was.size, mtime: was.mtime.saturating_mul(1_000_000) };
            let hash = if was.is_dir { DIR_HASH.into() } else { was.sha256.clone() };
            match self.write(base, &Cached { found, hash, cuts: None }).await {
                Ok(_) => totals.count(d),
                // A folder may have come back with what is inside.
                Err(e) if e.has_code(code::VERSION_CONFLICT) && was.is_dir => {}
                Err(e) if e.has_code(code::PATH_COLLISION) || e.has_code(code::VERSION_CONFLICT) => totals.kept += 1,
                Err(e) if e.has_code(code::CONTENT_MISSING) => totals.lost += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(Rewound { before, after: latest().await?, totals })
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
        let invite = Invite::new(&fingerprint, hosts).with_vault(*self.vault()?.key().bytes());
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
        let vault = self.vault()?;
        let size = vault.open(&at, base.version, text(&res, header::SEALED))?.size.unsigned_abs();
        let (names, _) = read_names(&mut res.into_body(), self.remote.stall).await?;
        if names.is_empty() != (size == 0) {
            return Err(altered());
        }
        let (queue, chunks) = mpsc::channel(QUEUE);
        let (view, path) = (self.clone(), path.to_owned());
        tokio::spawn(async move {
            if let Err(err) = view.deliver(&vault, &names, size, &base.hash, &queue).await {
                tracing::warn!(path, %err, "the download was cut");
            }
        });
        Ok((size, Outgoing { chunks, left: Some(size) }.boxed_unsync()))
    }

    /// Hands over a content in order. The last piece waits until everything is known to be
    /// right: without it, nobody takes the file for a complete one.
    async fn deliver(&self, vault: &Arc<Vault>, names: &[Name], size: u64, hash: &str, queue: &mpsc::Sender<Option<Bytes>>) -> Result<(), Fault> {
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
                let (vault, name, sealed) = (vault.clone(), *name, data.split_to(length));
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
