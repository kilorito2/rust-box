//! Keeps a folder in sync without an interface. People use `rust-box`.

use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, absolute};
use std::process::{ExitCode, exit};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use rustbox_flags::Flags;
use rustbox_link::{Client, Paired, pair};
use rustbox_syncer::{Config, Syncer, View};
use rustbox_vault::Key;
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

struct Options {
    dir: String,
    code: String,
    name: String,
    poll: Duration,
    keep: u32,
    /// Asks for the recovery key.
    recover: bool,
    show_key: bool,
    invite: bool,
}

/// What is saved to connect again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Connection {
    #[serde(flatten)]
    link: Paired,
    /// The key of the files, if they are encrypted end to end, as [`Key::protect`] leaves it.
    #[serde(default, rename = "vaultKey", skip_serializing_if = "String::is_empty")]
    vault_key: String,
}

fn main() -> ExitCode {
    let (mut dir, mut code, mut name) = (String::new(), String::new(), rustbox_app::device_name());
    let (mut poll, mut keep) = ("2s".to_owned(), "0".to_owned());
    let (mut recover, mut show_key, mut invite) = (false, false, false);
    Flags::new()
        .text("dir", &mut dir, "folder to sync (required)")
        .text("code", &mut code, "link code, only needed the first time")
        .text("name", &mut name, "name of this device")
        .text("poll", &mut poll, "how often to check the server")
        .text("keep", &mut keep, "days to keep the local trash (0 = forever)")
        .switch("recover", &mut recover, "with -code, read the recovery key of the files from the standard input")
        .switch("key", &mut show_key, "show the recovery key of the files and finish")
        .switch("invite", &mut invite, "create a code to link another device and finish; only where the files are encrypted end to end")
        .parse();
    let poll = duration(&poll).unwrap_or_else(|| misused(&format!("-poll is a time like 500ms, 2s or 1m, not {poll:?}")));
    let keep = keep.parse().unwrap_or_else(|_| misused(&format!("-keep is a number, not {keep:?}")));
    tracing_subscriber::fmt().with_writer(io::stderr).with_ansi(io::stderr().is_terminal()).init();
    match run(Options { dir, code, name, poll, keep, recover, show_key, invite }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(err = format!("{err:#}"), "the client stopped");
            ExitCode::FAILURE
        }
    }
}

fn misused(message: &str) -> ! {
    eprintln!("{message}");
    exit(2)
}

/// Reads a time the way Go writes them: `500ms`, `1.5h`, `1m30s`. Zero isn't useful here.
fn duration(text: &str) -> Option<Duration> {
    let (mut rest, mut total) = (text, 0.0);
    while !rest.is_empty() {
        let (number, tail) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit() && c != '.')?);
        let (unit, tail) = tail.split_at(tail.find(|c: char| c.is_ascii_digit() || c == '.').unwrap_or(tail.len()));
        let seconds = match unit {
            "ns" => 1e-9,
            "us" | "µs" | "μs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        total += number.parse::<f64>().ok()? * seconds;
        rest = tail;
    }
    Duration::try_from_secs_f64(total).ok().filter(|d| !d.is_zero())
}

#[tokio::main]
async fn run(o: Options) -> anyhow::Result<()> {
    ensure!(!o.dir.is_empty(), "-dir is missing");
    let dir = absolute(&o.dir)?;
    let interrupted = interrupted()?;
    let stop = CancellationToken::new();
    let asked = stop.clone();
    tokio::spawn(async move {
        interrupted.await;
        asked.cancel();
    });

    let file = dir.join(rustbox_api::META_DIR).join("connection.json");
    let mut key = None;
    if o.recover {
        ensure!(!o.code.is_empty(), "-recover goes with -code");
        // Not as a parameter: those can be seen by the other users of the computer.
        eprintln!("Paste the recovery key and press Enter:");
        let mut text = String::new();
        io::stdin().read_line(&mut text)?;
        key = Some(text.parse()?);
    }
    let Some(saved) = stop.run_until_cancelled(connection(&file, &o.code, &o.name, key)).await.transpose()? else { return Ok(()) };
    let vault = if saved.vault_key.is_empty() { None } else { Some(Key::unprotect(&saved.vault_key).context("read the key of the files")?) };
    let p = saved.link;
    let client = Client::new(&p.hosts, &p.fingerprint, None)?;
    if o.show_key || o.invite {
        let key = vault.context("the files of that server aren't encrypted end to end: that is done from the server")?;
        if o.show_key {
            println!("{}", key.recovery_text());
        }
        if o.invite {
            println!("{}", View::new(client, p.token, key).invite(&p.hosts, &p.fingerprint).await?);
        }
        return Ok(());
    }
    if vault.is_some() && !o.code.is_empty() {
        eprintln!("The files are encrypted end to end. Keep their recovery key somewhere safe: -key shows it.");
    }
    let config = Config { poll: o.poll, trash_days: o.keep, vault, ..Config::new(dir.clone(), client, p.token, p.name.clone()) };
    let mut syncer = Syncer::open(config).await?;
    tracing::info!(dir = %dir.display(), client = p.name, "syncing");
    let result = syncer.run(stop).await;
    syncer.close().await;
    Ok(result?)
}

/// Reads how to connect, or finds out with a code the first time.
async fn connection(file: &Path, code: &str, name: &str, key: Option<Key>) -> anyhow::Result<Connection> {
    let path = file.to_owned();
    if code.is_empty() {
        return match spawn_blocking(move || fs::read(path)).await? {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => bail!("this folder isn't linked yet: -code is required"),
            Err(e) => Err(e.into()),
        };
    }
    let mut link = pair(code, name, key).await?;
    let vault_key = link.vault.take().map(|key| key.protect()).transpose()?.unwrap_or_default();
    let p = Connection { link, vault_key };
    let data = serde_json::to_vec(&p)?;
    spawn_blocking(move || save(&path, &data)).await?.context("save the connection")?;
    Ok(p)
}

/// Temporary file and rename: the code can't be used again, so losing this would mean
/// linking the device from the start.
fn save(file: &Path, data: &[u8]) -> io::Result<()> {
    let mut folder = fs::DirBuilder::new();
    folder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.create(file.parent().unwrap_or(Path::new(".")))?;

    let tmp = file.with_extension("json.tmp");
    let _ = fs::remove_file(&tmp); // left by a write that was cut short
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.open(&tmp)?;
    out.write_all(data)?;
    out.sync_all()?;
    drop(out);
    fs::rename(&tmp, file)
}

/// Finishes when someone asks the program to end. It listens from the moment it's called.
#[cfg(windows)]
fn interrupted() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
    let (mut c, mut brk, mut close, mut logoff, mut shutdown) = (ctrl_c()?, ctrl_break()?, ctrl_close()?, ctrl_logoff()?, ctrl_shutdown()?);
    Ok(async move {
        tokio::select! { _ = c.recv() => {} _ = brk.recv() => {} _ = close.recv() => {} _ = logoff.recv() => {} _ = shutdown.recv() => {} }
    })
}

/// Finishes when someone asks the program to end. It listens from the moment it's called.
#[cfg(unix)]
fn interrupted() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let (mut int, mut term) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
    Ok(async move {
        tokio::select! { _ = int.recv() => {} _ = term.recv() => {} }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        for (text, ms) in [("500ms", 500), ("2s", 2000), ("1m", 60_000), ("1m30s", 90_000), ("1.5h", 5_400_000), (".5s", 500)] {
            assert_eq!(duration(text), Some(Duration::from_millis(ms)), "{text}");
        }
        for bad in ["", "0", "0s", "2", "s", "-1s", "2 s", "2x", "1..2s", "1s2", "99999999999999999999h"] {
            assert_eq!(duration(bad), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn remembers_the_connection() {
        let dir = rustbox_testutil::dir();
        let file = dir.join(".rustbox").join("connection.json");
        let e = connection(&file, "", "pc", None).await.unwrap_err();
        assert_eq!(e.to_string(), "this folder isn't linked yet: -code is required");
        let link = Paired { name: "pc".into(), token: "t".into(), hosts: vec!["127.0.0.1:1".into()], fingerprint: "ab".into(), vault: None };
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, r#"{"name":"pc","token":"t","hosts":["127.0.0.1:1"],"fingerprint":"ab"}"#).unwrap(); // of an earlier version
        assert_eq!(connection(&file, "", "pc", None).await.unwrap(), Connection { link: link.clone(), vault_key: String::new() });
        let p = Connection { link, vault_key: "plain:x".into() };
        for _ in 0..2 {
            save(&file, &serde_json::to_vec(&p).unwrap()).unwrap();
            assert_eq!(connection(&file, "", "pc", None).await.unwrap(), p);
        }
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
        assert!(connection(&file, "RUST1", "pc", None).await.is_err());
        assert_eq!(connection(&file, "", "pc", None).await.unwrap(), p, "a wrong code erased the connection");
    }
}
