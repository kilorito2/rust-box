use std::path::Path;

use anyhow::bail;
use rustbox_app::{App, Desktop};

use crate::Args;

pub fn borrow_console() {}

pub fn leave_console() {}

/// The error was already printed.
pub fn tell(_: &anyhow::Error) {}

pub fn features(_custom: bool) -> Desktop {
    Desktop {
        open: Some(Box::new(|dir| rustbox_desktop::open(&dir.to_string_lossy()))),
        free_space: Some(Box::new(|dir| rustbox_desktop::free_space(&dir))),
        ..Desktop::default()
    }
}

/// `true` means this process has nothing left to do.
pub fn install(args: &Args, _home: &Path) -> anyhow::Result<bool> {
    if args.uninstall {
        bail!("there is nothing to uninstall on this system: just delete the program file");
    }
    Ok(false)
}

pub fn wait(app: &App, _hidden: bool) {
    app.wait();
}
