//! Gathers what depends on the operating system: opening folders, dialogs, automatic
//! start, installation and the tray icon.

#[cfg(windows)]
mod canvas;
#[cfg(windows)]
mod com;
#[cfg(windows)]
mod firewall;
#[cfg(windows)]
mod install;
#[cfg_attr(windows, path = "os_windows.rs")]
#[cfg_attr(not(windows), path = "os_other.rs")]
mod os;
#[cfg(windows)]
mod setup;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod window;

pub use os::{free_space, open};

#[cfg(windows)]
pub use {
    com::{open_folder, pick_folder},
    firewall::{ALLOW_FLAG, allow_firewall, ask_firewall, firewall_blocks},
    install::Installer,
    os::{Startup, tell},
    setup::{Answer, Page, Setup, Work},
    tray::{Mood, Tray},
};

/// The program's name in the registry and in folders.
#[cfg(windows)]
const APP_NAME: &str = "RustBox";
/// The program's name for people.
#[cfg(windows)]
const DISPLAY_NAME: &str = "Rust Box";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_of_a_folder() {
        assert!(free_space(&rustbox_testutil::dir()).unwrap() > 0);
    }

    #[test]
    fn free_space_of_a_missing_folder() {
        assert!(free_space(&rustbox_testutil::dir().join("missing").join("folder")).is_err());
    }
}
