//! The program people use: a panel in the browser, a tray icon and syncing in the
//! background.
// Without a console window. Debug builds keep it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg_attr(windows, path = "system_windows.rs")]
#[cfg_attr(not(windows), path = "system_other.rs")]
mod system;

use std::any::Any;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, anyhow};
use rustbox_app::{App, LogFile, Options, Remote};
use rustbox_flags::Flags;
use tracing_subscriber::fmt::writer::{BoxMakeWriter, MakeWriterExt};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
#[cfg_attr(not(windows), allow(dead_code))] // some only matter where there is an installer
struct Args {
    home: String,
    panel: String,
    lan: String,
    background: bool,
    no_tray: bool,
    portable: bool,
    uninstall: bool,
    update: bool,
    quiet: bool,
    allow: bool,
    version: bool,
}

fn main() -> ExitCode {
    system::borrow_console();
    let mut args = Args::default();
    Flags::new()
        .text("home", &mut args.home, "configuration folder (default: the user's)")
        .text("panel", &mut args.panel, "panel address, for example 127.0.0.1:8080")
        .switch("background", &mut args.background, "start without opening the panel")
        .switch("no-tray", &mut args.no_tray, "don't show the icon next to the clock")
        .text("lan", &mut args.lan, "own address where other devices are accepted (default: all)")
        .switch("portable", &mut args.portable, "run the program from where it is, without installing")
        .switch("uninstall", &mut args.uninstall, "remove the program from this device")
        .switch("update", &mut args.update, "replace the installed program with this one, without asking")
        .switch("quiet", &mut args.quiet, "install, or uninstall with -uninstall, without showing anything")
        .switch("allow-network", &mut args.allow, "allow connections in Windows Firewall (as administrator)")
        .switch("version", &mut args.version, "show the version")
        .parse();
    if args.version {
        say(VERSION);
        return ExitCode::SUCCESS;
    }
    let quiet = args.quiet;
    // The log already keeps the details of a panic, but nobody would see that it ended.
    let done = catch_unwind(AssertUnwindSafe(|| run(args))).unwrap_or_else(|panic| Err(anyhow!("something failed inside the program: {}", message(&*panic))));
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e:#}");
            if !quiet {
                system::tell(&e);
            }
            ExitCode::FAILURE
        }
    }
}

/// Prints a line, if there is anywhere to print it.
fn say(text: &str) {
    let _ = writeln!(io::stdout(), "{text}");
}

fn message(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("no message")
}

fn run(args: Args) -> anyhow::Result<()> {
    let custom = !args.home.is_empty(); // a test or a separate setup: no installing
    let home = if custom { PathBuf::from(&args.home) } else { rustbox_app::default_home()? };
    if !custom {
        system::leave_console();
        if system::install(&args, &home)? {
            return Ok(());
        }
    }

    let file = LogFile::open(&home).with_context(|| format!("can't write to {}", home.display()))?;
    let file = move || file.clone();
    let out = if custom { BoxMakeWriter::new(file.and(io::stderr)) } else { BoxMakeWriter::new(file) };
    tracing_subscriber::fmt().with_ansi(false).with_writer(out).init();
    tracing::info!(version = VERSION, "starting");

    let options = Options { home: home.clone(), panel: args.panel, lan_host: args.lan, version: VERSION.into(), desktop: system::features(custom) };
    let app = match App::new(options) {
        Ok(app) => app,
        Err(e) if e.chain().any(|c| matches!(c.downcast_ref(), Some(rustbox_lock::Error::Held))) => return show_running(&home, args.background),
        Err(e) => {
            tracing::error!(err = format!("{e:#}"), "can't start");
            return Err(e);
        }
    };
    let quit = app.quitter();
    if let Err(err) = ctrlc::set_handler(move || quit()) {
        tracing::warn!(%err, "Ctrl+C won't close it cleanly");
    }
    if !args.background {
        let url = app.enter_url();
        if let Err(e) = rustbox_desktop::open(&url) {
            tracing::warn!(err = format!("{e:#}"), "the browser didn't open");
            say(&format!("Open this address in your browser: {url}"));
        }
    }
    system::wait(&app, args.no_tray);
    tracing::info!("closing");
    Ok(())
}

/// Brings the program that was already open to the front.
fn show_running(home: &Path, background: bool) -> anyhow::Result<()> {
    if background {
        return Ok(());
    }
    let running = Remote::find(home).map_err(|_| anyhow!("the program is already open but isn't responding: close it from Task Manager and try again"))?;
    rustbox_desktop::open(&running.enter_url()?)
}
