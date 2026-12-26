use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fs, thread};

use anyhow::bail;
use rustbox_app::{App, Desktop, Remote};
use rustbox_desktop::{Answer, Installer, Mood, Page, Setup, Startup, Tray};
use rustbox_syncer::Phase;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, FreeConsole, GetStdHandle, STD_OUTPUT_HANDLE};
use windows_registry::CURRENT_USER;

use crate::{Args, VERSION};

/// The program has no console of its own, so what it prints only reaches whoever gave it
/// a pipe or a file. When started from a console, this makes it print there.
pub fn borrow_console() {
    // SAFETY: calls without pointers, before there are other threads.
    unsafe {
        let nowhere = GetStdHandle(STD_OUTPUT_HANDLE).map_or(true, |h| h.is_invalid());
        if nowhere && env::args_os().len() > 1 {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS); // fails if there isn't one
        }
    }
}

/// Closing the console would also close the program, which stays in the background.
pub fn leave_console() {
    if !cfg!(debug_assertions) {
        // SAFETY: a call without pointers. Release builds only have a borrowed console.
        let _ = unsafe { FreeConsole() };
    }
}

pub fn tell(err: &anyhow::Error) {
    rustbox_desktop::tell(VERSION, "Rust Box couldn't open", err);
}

pub fn features(custom: bool) -> Desktop {
    let mut desktop = Desktop {
        open: Some(Box::new(|dir| rustbox_desktop::open_folder(&dir))),
        pick_folder: Some(Box::new(|start| rustbox_desktop::pick_folder(&start))),
        free_space: Some(Box::new(|dir| rustbox_desktop::free_space(&dir))),
        ..Desktop::default()
    };
    let Ok(exe) = env::current_exe() else {
        return desktop;
    };
    let (blocked, unblock) = (exe.clone(), exe.clone());
    desktop.blocked = Some(Box::new(move |()| rustbox_desktop::firewall_blocks(&blocked)));
    desktop.unblock = Some(Box::new(move |()| rustbox_desktop::ask_firewall(&unblock)));
    if !custom {
        let startup = |exe: &Path| Startup { root: CURRENT_USER, exe: exe.to_owned() };
        let same = exe.clone();
        let mine = exe.clone();
        desktop.autostart = Some(Box::new(move |()| startup(&mine).enabled()));
        desktop.set_autostart = Some(Box::new(move |on| startup(&same).set(on)));
        if Installer::new(VERSION).is_ok_and(|i| same_path(&exe, &i.exe())) {
            desktop.update = Some(Box::new(|new| start(&new, &["-update"])));
        }
    }
    desktop
}

/// Offers to install or update when a downloaded copy is opened. `true` means this
/// process has nothing left to do.
pub fn install(args: &Args, home: &Path) -> anyhow::Result<bool> {
    let current = env::current_exe()?;
    if args.allow {
        return rustbox_desktop::allow_firewall(&current).map(|()| true);
    }
    let installer = Installer::new(VERSION)?;
    if args.quiet {
        return without_window(args, &installer, &current, home).map(|()| true);
    }
    if args.uninstall {
        uninstall(current, home.to_owned());
        return Ok(true);
    }
    if args.portable || same_path(&current, &installer.exe()) {
        return Ok(false);
    }
    let (installed, same) = installer.compare(&current)?;
    if same {
        return launch(&installer, &[]).map(|()| true);
    }
    let now = args.update && installed;
    let (answer, finished) = Setup { now, ..install_window(installed, current, home.to_owned()) }.run();
    if finished && answer == Answer::Yes {
        launch(&installer, &[])?;
    } else if installed && (finished || now) {
        launch(&installer, &["-background"])?; // it was closed to update it: syncing goes on
    }
    Ok(installed || finished || answer != Answer::No)
}

/// For the tools that install programs, and for whoever looks after many computers.
fn without_window(args: &Args, installer: &Installer, current: &Path, home: &Path) -> anyhow::Result<()> {
    if args.uninstall {
        close_running(home)?;
        return installer.uninstall(current);
    }
    let (installed, same) = installer.compare(current)?;
    if same {
        return Ok(());
    }
    if installed {
        close_running(home)?;
    }
    let result = installer.install(current, true, &|_| {});
    if installed {
        launch(installer, &["-background"])?; // it was closed to update it: syncing goes on
    }
    result
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn page(title: &str, text: &str, main: &str, other: &str) -> Page {
    Page { title: title.into(), text: text.into(), main: main.into(), other: other.into(), option: String::new() }
}

fn install_window(installed: bool, current: PathBuf, home: PathBuf) -> Setup {
    let work = move |autostart: bool, progress: &dyn Fn(f64)| {
        close_running(&home)?;
        Installer::new(VERSION)?.install(&current, autostart, &|p| progress(p * 0.9)) // the rest is registering it
    };
    let mut setup = Setup { version: VERSION.into(), work: Some(Arc::new(work)), ..Setup::default() };
    if installed {
        let text = format!("Version {VERSION} replaces the one you have. Your settings and your files stay as they are.");
        setup.ask = page("Update Rust Box", &text, "Update", "Not now");
        setup.busy = page("Updating", "This takes a few seconds.", "", "");
        setup.done = page("Rust Box is up to date", "It carries on syncing where it left off.", "Open Rust Box", "");
        setup.failed = "It couldn't be updated".into();
    } else {
        let text = "One folder, identical on all your computers. It goes in the Start menu, and you can uninstall it whenever you want.";
        setup.ask = page("Install Rust Box", text, "Install", "Use without installing");
        setup.ask.option = "Open it when the computer starts".into();
        setup.busy = page("Installing", "This takes a few seconds.", "", "");
        setup.done = page("Rust Box is ready", "Next, choose the folder you want on all your computers.", "Open Rust Box", "");
        setup.failed = "It couldn't be installed".into();
    }
    setup
}

fn launch(installer: &Installer, args: &[&str]) -> anyhow::Result<()> {
    start(&installer.exe(), args)
}

fn start(exe: &Path, args: &[&str]) -> anyhow::Result<()> {
    Command::new(exe).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    Ok(())
}

/// Closes the open program and waits for it to release its data.
fn close_running(home: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(home)?;
    for i in 0..100 {
        if rustbox_lock::acquire(&home.join("program.lock")).is_ok() {
            return Ok(());
        }
        if i % 20 == 0
            && let Ok(running) = Remote::find(home)
        {
            let _ = running.quit();
        }
        thread::sleep(Duration::from_millis(200));
    }
    bail!("couldn't close the version that is open: close it from its icon and try again")
}

fn uninstall(current: PathBuf, home: PathBuf) {
    let left = format!("The program's settings are still here, in case you want to delete them:\n{}", home.display());
    let text = "This computer stops syncing. Your files stay in their folder, and your settings too in case you come back.";
    let work = move |_: bool, progress: &dyn Fn(f64)| {
        close_running(&home)?;
        progress(0.5);
        Installer::new(VERSION)?.uninstall(&current)
    };
    let setup = Setup {
        version: VERSION.into(),
        ask: page("Uninstall Rust Box", text, "Uninstall", "Cancel"),
        busy: page("Uninstalling", "This takes a few seconds.", "", ""),
        work: Some(Arc::new(work)),
        done: page("Rust Box was uninstalled", &left, "Close", ""),
        failed: "It couldn't be uninstalled completely".into(),
        leaving: true,
        ..Setup::default()
    };
    setup.run();
}

pub fn wait(app: &App, hidden: bool) {
    if hidden {
        return app.wait();
    }
    let open_panel = || {
        if let Err(e) = rustbox_desktop::open(&app.enter_url()) {
            tracing::warn!(err = format!("{e:#}"), "the browser didn't open");
        }
    };
    let tray = Tray {
        look: Box::new(|| {
            let (phase, text) = app.summary();
            (mood(phase), text.to_owned(), app.paused())
        }),
        open_panel: Box::new(open_panel),
        open_folder: Box::new(move || {
            if app.open_folder().is_err() {
                open_panel();
            }
        }),
        pause: Box::new(|on| {
            if let Err(e) = app.set_paused(on) {
                tracing::warn!(err = format!("{e:#}"), on, "couldn't change the pause");
            }
        }),
        quit: Box::new(move || app.quitter()()),
        done: Box::new(|| app.quitting()),
    };
    if let Err(e) = tray.run() {
        tracing::warn!(err = format!("{e:#}"), "there is no icon");
        app.wait();
    }
}

fn mood(phase: Option<Phase>) -> Mood {
    match phase {
        Some(Phase::Ok) => Mood::Ok,
        Some(Phase::Syncing | Phase::Starting) => Mood::Busy,
        Some(Phase::Error | Phase::Unlinked) => Mood::Error,
        Some(Phase::Held) => Mood::Asking,
        Some(Phase::Offline) | None => Mood::Off,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_what_is_not_open() {
        let dir = rustbox_testutil::dir();
        let home = dir.join("not there yet");
        close_running(&home).unwrap();
        assert!(home.is_dir());
    }
}
