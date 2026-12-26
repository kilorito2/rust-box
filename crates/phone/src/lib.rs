//! The part of the Android app that isn't Android: the same connection, encryption and
//! rules as on a computer, behind one function that takes and returns JSON.

mod code;
#[cfg(target_os = "android")]
mod java;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, anyhow, bail};
use rustbox_api::{Entry, FileList, tidy};
use rustbox_link::{Client, Paired};
use rustbox_syncer::{Pocket, View};
use rustbox_vault::Key;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

pub use code::read_code;

/// What has to be saved to connect again. The phone encrypts it before writing it down.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    link: Paired,
    /// The key of the files, if they are encrypted end to end, as it would be typed.
    key: String,
}

/// What each request may bring. They are few and small: one type is enough.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Ask {
    dir: String,
    session: Session,
    code: String,
    name: String,
    key: String,
    path: String,
    to: String,
    file: String,
    text: String,
    mtime_ms: i64,
    version: i64,
    on: bool,
}

struct Open {
    pocket: Arc<Pocket>,
    session: Arc<Mutex<Session>>,
    sealed: bool,
}

/// The app's connection to the files. Its calls block.
pub struct Phone {
    runtime: Runtime,
    open: Mutex<Option<Arc<Open>>>,
}

fn clean(list: FileList) -> Value {
    let row = |e: Entry| {
        json!({ "path": e.path, "isDir": e.is_dir, "size": e.size, "version": e.version, "mtimeMs": e.mtime,
        "at": e.modified_at.unix_timestamp(), "client": e.client, "isDeleted": e.deleted })
    };
    json!({ "files": list.files.into_iter().map(row).collect::<Vec<_>>(), "hasMore": list.more })
}

impl Phone {
    pub fn new() -> anyhow::Result<Phone> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(16).enable_all().build()?;
        Ok(Phone { runtime, open: Mutex::default() })
    }

    /// Does what `what` says. Both the answer and the failure are for the interface.
    pub fn call(&self, what: &str, ask: &str) -> Result<String, String> {
        let ask = serde_json::from_str(ask).map_err(|e| format!("internal error: {e}"))?;
        self.runtime.block_on(self.answer(what, ask)).map(|v| v.to_string()).map_err(|e| e.to_string())
    }

    fn current(&self) -> anyhow::Result<Arc<Open>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner).clone().context("this phone isn't linked yet")
    }

    async fn answer(&self, what: &str, ask: Ask) -> anyhow::Result<Value> {
        let done = Ok(json!({}));
        match what {
            "pair" => {
                let key = if ask.key.trim().is_empty() { None } else { Some(ask.key.parse::<Key>()?) };
                let mut link = rustbox_link::pair(ask.code.trim(), &ask.name, key).await?;
                let key = link.vault.take().map(|k| k.recovery_text()).unwrap_or_default();
                return Ok(serde_json::to_value(Session { link, key })?);
            }
            "open" => return self.connect(ask.session, &PathBuf::from(ask.dir)),
            "close" => {
                self.open.lock().unwrap_or_else(PoisonError::into_inner).take();
                return done;
            }
            // Android allows names that Windows doesn't.
            "tidy" => return Ok(json!({ "name": tidy(&ask.name) })),
            _ => {}
        }
        let open = self.current()?;
        let pocket = &open.pocket;
        match what {
            // The addresses change when the computer moves to another network.
            "session" => Ok(serde_json::to_value(&*open.session.lock().unwrap_or_else(PoisonError::into_inner))?),
            "status" => {
                let status = pocket.view.status().await?;
                let activity = clean(FileList { files: status.activity, more: false });
                let name = open.session.lock().unwrap_or_else(PoisonError::into_inner).link.name.clone();
                Ok(json!({ "name": name, "isSealed": open.sealed, "fileCount": status.file_count, "totalBytes": status.total_bytes,
                    "devices": status.devices, "activity": activity["files"] }))
            }
            "list" => Ok(clean(pocket.view.list(&ask.path).await?)),
            "search" => Ok(clean(pocket.view.search(&ask.text).await?)),
            "trash" => Ok(clean(pocket.view.trash().await?)),
            "versions" => Ok(clean(pocket.view.versions(&ask.path).await?)),
            "restore" => pocket.view.restore(&ask.path, ask.version).await.map(|_| json!({})),
            "fetch" => {
                let (kept, at, fresh) = pocket.fetch(&ask.path).await?;
                Ok(
                    json!({ "file": at, "size": kept.size, "version": kept.version, "mtimeMs": kept.mtime, "path": kept.path, "isFresh": fresh, "isPinned": kept.pinned }),
                )
            }
            "send" => {
                let e = pocket.send(&ask.file, &ask.path, ask.mtime_ms, ask.version).await?;
                Ok(json!({ "path": e.path }))
            }
            "folder" => pocket.make_folder(&ask.path).await.map(|()| json!({})),
            "remove" => pocket.remove(&ask.path).await.map(|()| json!({})),
            "rename" => pocket.rename(&ask.path, &ask.to).await.map(|()| json!({})),
            "pin" => pocket.pin(&ask.path, ask.on).await.map(|()| json!({})),
            "refresh" => Ok(json!({ "changed": pocket.refresh().await? })),
            "clear" => pocket.clear().map(|()| json!({})),
            "kept" => Ok(json!({ "files": pocket.kept() })),
            "going" => Ok(json!({ "files": pocket.going() })),
            _ => bail!("internal error: {what}"),
        }
    }

    fn connect(&self, session: Session, dir: &Path) -> anyhow::Result<Value> {
        if session.link.token.is_empty() {
            bail!("this phone isn't linked yet");
        }
        let key = if session.key.is_empty() { None } else { Some(session.key.parse::<Key>().map_err(|e| anyhow!("{e}"))?) };
        let (link, sealed) = (session.link.clone(), key.is_some());
        let session = Arc::new(Mutex::new(session));
        let known = session.clone();
        let changed = Box::new(move |hosts| known.lock().unwrap_or_else(PoisonError::into_inner).link.hosts = hosts);
        let client = Client::new(&link.hosts, &link.fingerprint, Some(changed))?;
        let view = match key {
            Some(key) => View::new(client, link.token, key),
            None => View::plain(client, link.token),
        };
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        *open = None; // it lets go of the folder before opening it again
        let pocket = Arc::new(Pocket::open(view, dir)?);
        let outbox = pocket.outbox();
        *open = Some(Arc::new(Open { pocket, session, sealed }));
        Ok(json!({ "name": link.name, "isSealed": sealed, "outbox": outbox }))
    }
}

#[cfg(test)]
mod tests;
