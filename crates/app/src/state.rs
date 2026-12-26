use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::{Body, Incoming};
use hyper::header::AUTHORIZATION;
use hyper::{Method, Request, Response, StatusCode};
use rustbox_api::route;
use rustbox_syncer::{OFFLINE, Phase, Status};
use serde::Serialize;
use serde_json::Value;
use tracing::debug;

use crate::config::{Role, device_name, suggest_dir};
use crate::core::{Core, Running, blocking};
use crate::lock;
use crate::share::Link;

/// How long the answers of the server and the firewall are good for.
pub const SUMMARY_TTL: Duration = Duration::from_secs(3);

const UNEXPECTED: &str = "unexpected response from the server";
/// It doesn't know what it was asked for.
const OLD_SERVER: &str = "the device that stores the files has an earlier version of Rust Box: update it first";

/// Everything the panel shows.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    version: String,
    os: &'static str,
    role: Role,
    device: String,
    dir: String,
    paused: bool,
    sync: Status,
    /// `None` if it couldn't be queried.
    server: Option<Value>,
    /// `None` if another device stores the files.
    host: Option<HostState>,
    /// `None` if the files aren't encrypted end to end.
    vault: Option<VaultState>,
    /// Asks to choose the synced folder again.
    is_folder_missing: bool,
    keep_days: i64,
    never_hold: bool,
    skip: Vec<String>,
    /// `None` = not available.
    autostart: Option<bool>,
    can_pick_folder: bool,
    /// It can replace itself with a newer version.
    can_update: bool,
    /// How much of the newer version is here, in hundredths.
    updating: Option<u8>,
    /// Only before setting up.
    suggest: Option<Suggested>,
}

/// What is specific to the device that stores the files.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostState {
    data_dir: String,
    port: u16,
    lan: bool,
    public_host: String,
    /// -1 = unknown.
    free_bytes: i64,
    /// The firewall keeps the other devices out.
    is_blocked: bool,
    /// What the main copy takes up. `None` if it isn't open.
    stored_bytes: Option<u64>,
    /// The history can't be opened without its recovery key.
    needs_key: bool,
    is_key_saved: bool,
    /// Those a phone can open.
    links: Vec<Link>,
}

/// What is specific to files that are encrypted end to end.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VaultState {
    /// This device can't read their key anymore.
    needs_key: bool,
    is_key_saved: bool,
}

/// The wizard's initial values.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Suggested {
    name: String,
    dir: String,
    data_dir: String,
}

impl Core {
    /// Builds a snapshot of the program, including what has to be asked of the server.
    pub async fn state(self: &Arc<Self>) -> anyhow::Result<State> {
        let run = self.running();
        let (core, current) = (self.clone(), run.clone());
        let mut state = blocking(move || Ok(core.local_state(current.as_deref()))).await?;
        if let Some(run) = run.filter(|_| state.role != Role::Unset) {
            state.server = self.server_status(&run).await;
        }
        Ok(state)
    }

    /// What this device knows on its own. It blocks.
    fn local_state(&self, run: Option<&Running>) -> State {
        let (cfg, desktop) = (self.config(), &self.desktop);
        let (sync, is_folder_missing) = progress(run);
        let needs_key = run.is_some_and(|r| lock(&r.now).trouble.as_ref().is_some_and(|t| t.needs_key));
        let vault = (!cfg.vault_key.is_empty()).then_some(VaultState { needs_key, is_key_saved: cfg.key_saved });
        let host = (cfg.role == Role::Host).then(|| HostState {
            free_bytes: desktop
                .free_space
                .as_ref()
                .and_then(|free| free(PathBuf::from(&cfg.data_dir)).ok())
                .map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX)),
            is_blocked: cfg.lan && self.is_blocked(),
            stored_bytes: run.and_then(Running::stored),
            links: run.map(Running::links).unwrap_or_default(),
            needs_key,
            is_key_saved: cfg.key_saved,
            data_dir: cfg.data_dir,
            port: cfg.port,
            lan: cfg.lan,
            public_host: cfg.public_host,
        });
        State {
            version: self.version.clone(),
            os: std::env::consts::OS,
            role: cfg.role,
            device: cfg.link.name,
            dir: cfg.dir,
            paused: cfg.paused,
            sync,
            server: None,
            host,
            vault,
            is_folder_missing,
            keep_days: cfg.keep_days,
            never_hold: cfg.never_hold,
            skip: cfg.skip.clone(),
            autostart: desktop.autostart.as_ref().and_then(|on| on(()).ok()),
            can_pick_folder: desktop.pick_folder.is_some(),
            can_update: desktop.update.is_some(),
            updating: *lock(&self.updating),
            suggest: (cfg.role == Role::Unset).then(|| Suggested { name: device_name(), dir: suggest_dir(), data_dir: self.suggest_data_dir() }),
        }
    }

    fn is_blocked(&self) -> bool {
        let Some(blocked) = &self.desktop.blocked else { return false };
        let known = *lock(&self.firewall);
        if let Some((at, on)) = known
            && at.elapsed() < SUMMARY_TTL
        {
            return on;
        }
        let on = blocked(()).unwrap_or_else(|err| {
            debug!(err = format!("{err:#}"), "couldn't query the firewall");
            false
        });
        *lock(&self.firewall) = Some((Instant::now(), on));
        on
    }

    /// The server's summary goes to the page as it came.
    async fn server_status(&self, run: &Running) -> Option<Value> {
        let known = lock(&run.summary).clone();
        if let Some((at, status)) = known
            && at.elapsed() < SUMMARY_TTL
        {
            return status;
        }
        let ask = async {
            match &run.view {
                Some(view) => Ok(serde_json::to_value(view.status().await?)?),
                None => ask_with(run, &self.config().link.token, Method::GET, route::STATUS, &[]).await,
            }
        };
        let answer = tokio::time::timeout(Duration::from_secs(3), ask).await;
        let status = answer.ok().and_then(Result::ok).filter(Value::is_object);
        *lock(&run.summary) = Some((Instant::now(), status.clone()));
        status
    }

    /// Makes a request to the server with this device's key.
    pub async fn request(&self, method: Method, route: &str, params: &[(&str, &str)]) -> anyhow::Result<Response<Incoming>> {
        let run = self.running().context("this device isn't set up yet")?;
        request_with(&run, &self.config().link.token, method, route, params).await
    }

    /// The same, for answers in JSON.
    pub async fn ask(&self, method: Method, route: &str, params: &[(&str, &str)]) -> anyhow::Result<Value> {
        let run = self.running().context("this device isn't set up yet")?;
        ask_with(&run, &self.config().link.token, method, route, params).await
    }

    /// Sums up the state in one phrase. There is no phase when paused or not set up.
    pub fn summary(&self) -> (Option<Phase>, &'static str) {
        let cfg = self.config();
        if cfg.role == Role::Unset {
            return (None, "Not set up yet");
        }
        if cfg.paused {
            return (None, "Paused");
        }
        let (sync, _) = progress(self.running().as_deref());
        let text = match sync.phase {
            Phase::Ok if !sync.problems.is_empty() => "Some files aren't synced",
            Phase::Ok => "Up to date",
            Phase::Starting => "Checking the folder",
            Phase::Syncing => "Syncing",
            Phase::Offline => "Offline",
            Phase::Unlinked => "Device unlinked",
            Phase::Held => "Many files changed at once: open the panel",
            Phase::Error => "There is a problem",
        };
        (Some(sync.phase), text)
    }
}

/// How the syncing is going, and whether its folder is missing.
fn progress(run: Option<&Running>) -> (Status, bool) {
    let Some(run) = run else { return (Status::default(), false) };
    let (sync, trouble) = {
        let now = lock(&run.now);
        (now.sync.clone(), now.trouble.clone())
    };
    match (sync, trouble) {
        (Some(sync), _) => (sync.status(), false),
        (None, Some(t)) => (Status { phase: t.phase, error: t.text, ..Status::default() }, t.folder_missing),
        (None, None) => (Status::default(), false),
    }
}

async fn request_with(run: &Running, token: &str, method: Method, route: &str, params: &[(&str, &str)]) -> anyhow::Result<Response<Incoming>> {
    let client = run.client.as_ref().context("this device isn't set up yet")?;
    let address = format!("{}{route}?{}", rustbox_link::BASE_URL, rustbox_api::query(params.iter().copied()));
    let req = Request::builder().method(method).uri(address).header(AUTHORIZATION, format!("Bearer {token}")).body(rustbox_link::body(Bytes::new()))?;
    let res = client.request(req).await.map_err(|err| {
        debug!(%err, "the server doesn't answer");
        anyhow!(OFFLINE)
    })?;
    if res.status() == StatusCode::OK {
        return Ok(res);
    }
    let is_unknown = matches!(res.status(), StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED);
    let body = read(res.into_body(), 1 << 16).await.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    match body.as_ref().and_then(|b| b.pointer("/error/message")).and_then(Value::as_str) {
        Some(message) if !message.is_empty() => bail!("{message}"),
        _ => bail!(if is_unknown { OLD_SERVER } else { UNEXPECTED }),
    }
}

async fn ask_with(run: &Running, token: &str, method: Method, route: &str, params: &[(&str, &str)]) -> anyhow::Result<Value> {
    let res = request_with(run, token, method, route, params).await?;
    let body = read(res.into_body(), 64 << 20).await.map_err(|_| anyhow!(UNEXPECTED))?;
    serde_json::from_slice(&body).map_err(|_| anyhow!(UNEXPECTED))
}

/// Reads a whole body, up to `limit` bytes.
pub async fn read<B: Body<Error: Into<Box<dyn std::error::Error + Send + Sync>>>>(body: B, limit: usize) -> anyhow::Result<Bytes> {
    Limited::new(body, limit).collect().await.map(|b| b.to_bytes()).map_err(|e| anyhow!(e))
}
