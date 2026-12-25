//! Stores the files without an interface, for a machine with no screen. People use
//! `rust-box`.

use std::io::{self, IsTerminal};
use std::net::IpAddr;
use std::path::Path;
use std::process::{ExitCode, exit};
use std::str::FromStr;
use std::time::Duration;

use rustbox_flags::Flags;
use rustbox_host::{DEFAULT_PORT, Host};
use tokio::time::sleep;

const CLEAN_EVERY: Duration = Duration::from_secs(12 * 60 * 60);

struct Options {
    addr: String,
    data: String,
    public: String,
    keep: u32,
    codes: usize,
    plain: bool,
    show_key: bool,
    recover: bool,
}

fn main() -> ExitCode {
    let mut o = Options {
        addr: format!("127.0.0.1:{DEFAULT_PORT}"),
        data: "data".into(),
        public: String::new(),
        keep: 0,
        codes: 0,
        plain: false,
        show_key: false,
        recover: false,
    };
    let (mut keep, mut codes) = ("0".to_owned(), "0".to_owned());
    Flags::new()
        .text("addr", &mut o.addr, "address to listen on")
        .text("data", &mut o.data, "data folder")
        .text("keep", &mut keep, "days to keep deleted files and earlier versions (0 = forever)")
        .text("codes", &mut codes, "how many link codes to show at startup")
        .text("public", &mut o.public, "public address (name:port) to add to the codes")
        .switch("plain", &mut o.plain, "when the data folder is created, let this server read the files instead of encrypting them end to end")
        .switch("key", &mut o.show_key, "show the recovery key of the data folder and finish")
        .switch("recover", &mut o.recover, "read a recovery key from the standard input, use it to open the data folder, and finish")
        .parse();
    (o.keep, o.codes) = (number("keep", &keep), number("codes", &codes));
    tracing_subscriber::fmt().with_writer(io::stderr).with_ansi(io::stderr().is_terminal()).init();
    match run(&o) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(err = format!("{err:#}"), "the server stopped");
            ExitCode::FAILURE
        }
    }
}

fn number<T: FromStr>(name: &str, text: &str) -> T {
    text.parse().unwrap_or_else(|_| {
        eprintln!("-{name} is a number, not {text:?}");
        exit(2)
    })
}

#[tokio::main]
async fn run(o: &Options) -> anyhow::Result<()> {
    let stop = interrupted()?;
    let data = Path::new(&o.data);
    if o.recover {
        // Not as a parameter: those can be seen by the other users of the computer.
        eprintln!("Paste the recovery key and press Enter:");
        let mut key = String::new();
        io::stdin().read_line(&mut key)?;
        Host::recover(data, key.parse()?).await?;
        eprintln!("The data folder can be opened again.");
        return Ok(());
    }
    let host = Host::open_as(data, !o.plain).await?;
    if host.is_sealed() {
        eprintln!("The files are encrypted end to end: only your devices can read them, with a key that this server never sees.");
    } else {
        eprintln!("The files aren't encrypted end to end: whoever controls this server can read them.");
    }
    if o.show_key {
        if host.is_sealed() {
            eprintln!("This key opens the data folder. To read the files, the recovery key that your devices show is needed too.");
        }
        println!("{}", host.recovery_key());
        host.close().await;
        return Ok(());
    }
    let result = tokio::select! {
        result = serve(&host, o) => result,
        () = stop => Ok(()),
    };
    host.close().await;
    result
}

/// Works until it's canceled.
async fn serve(host: &Host, o: &Options) -> anyhow::Result<()> {
    host.listen(&o.addr).await?;
    let extra: Vec<_> = Some(o.public.clone()).filter(|p| !p.is_empty()).into_iter().collect();
    if o.codes > 0 && host.is_sealed() && !host.server.devices()?.is_empty() {
        eprintln!("These codes don't carry the key of the files: they also need the recovery key. Those created on a linked device don't.");
    }
    for _ in 0..o.codes {
        println!("{}", host.invite(&addresses(&o.addr), &extra).await?);
    }
    loop {
        if let Err(err) = host.clean(o.keep).await {
            tracing::error!(err = format!("{err:#}"), "the cleanup failed");
        }
        sleep(CLEAN_EVERY).await;
    }
}

/// The addresses that go in the codes.
fn addresses(addr: &str) -> Vec<String> {
    let ip = addr.rsplit_once(':').map_or("", |(ip, _)| ip).trim_matches(['[', ']']);
    if !ip.is_empty() && !ip.parse::<IpAddr>().is_ok_and(|ip| ip.is_unspecified()) {
        return vec![ip.to_owned()];
    }
    rustbox_link::local_ips().iter().take(6).map(ToString::to_string).collect()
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
    fn addresses_for_the_codes() {
        for (addr, ip) in [("127.0.0.1:47600", "127.0.0.1"), ("[fd00::1]:1", "fd00::1"), ("nas.example.net:1", "nas.example.net")] {
            assert_eq!(addresses(addr), [ip]);
        }
        for all in [":47600", "0.0.0.0:47600", "[::]:47600"] {
            let ips = addresses(all);
            assert!(ips.len() <= 6 && ips.iter().all(|ip| !ip.parse::<IpAddr>().unwrap().is_unspecified()), "{ips:?}");
        }
    }
}
