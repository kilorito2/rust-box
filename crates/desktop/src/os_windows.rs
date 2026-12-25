use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HWND};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{MB_SETFOREGROUND, MB_TOPMOST, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW, SHOW_WINDOW_CMD, SW_SHOWNORMAL};
use windows::core::{Error, HSTRING, Result};
use windows_registry::Key;

use crate::{APP_NAME, Page, Setup};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Opens a folder or a web address with the appropriate program.
pub fn open(target: &str) -> anyhow::Result<()> {
    execute(None, "open", target.as_ref(), "", SW_SHOWNORMAL).map_err(plain).with_context(|| format!("couldn't open {target}"))
}

pub(crate) fn execute(owner: Option<HWND>, verb: &str, file: &Path, args: &str, show: SHOW_WINDOW_CMD) -> Result<()> {
    // SAFETY: the strings live until the call returns.
    let r = unsafe { ShellExecuteW(owner, &HSTRING::from(verb), &HSTRING::from(file), &HSTRING::from(args), None, show) };
    // It isn't a real handle: up to 32 it's an error.
    if r.0 as usize > 32 { Ok(()) } else { Err(Error::from_thread()) }
}

/// Leaves only the message of a Windows error, which is what people can read.
pub(crate) fn plain(e: Error) -> anyhow::Error {
    anyhow!(e.message())
}

/// Tells whether a registry key or value doesn't exist.
pub(crate) fn missing(e: &Error) -> bool {
    [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].iter().any(|code| e.code() == code.to_hresult())
}

/// The free bytes on the disk of a folder.
pub fn free_space(dir: &Path) -> anyhow::Result<u64> {
    let mut free = 0;
    // SAFETY: `free` outlives the call.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None) }.map_err(plain)?;
    Ok(free)
}

/// Reports a problem in the program's own window.
pub fn tell(version: &str, title: &str, err: &anyhow::Error) {
    let ask = Page { title: title.into(), text: sentence(err), main: "Close".into(), ..Page::default() };
    Setup { version: version.into(), ask, bad: true, ..Setup::default() }.run();
}

/// Writes an error the way people read it.
pub(crate) fn sentence(err: &anyhow::Error) -> String {
    let mut text = format!("{err:#}");
    // Rust adds the number to the system's errors, which already end with a period.
    if let Some(at) = text.rfind(" (os error ").filter(|_| text.ends_with(')')) {
        text.truncate(at);
    }
    let text = text.trim_end_matches('.');
    let mut letters = text.chars();
    letters.next().map(|first| format!("{}{}.", first.to_ascii_uppercase(), letters.as_str())).unwrap_or_default()
}

pub(crate) fn message_box(title: &str, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    // SAFETY: the strings live until the person closes the message.
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), style | MB_SETFOREGROUND | MB_TOPMOST) }
}

/// Manages the automatic start at sign-in.
pub struct Startup<'a> {
    /// [`windows_registry::CURRENT_USER`], except in tests.
    pub root: &'a Key,
    pub exe: PathBuf,
}

impl Startup<'_> {
    fn command(&self) -> String {
        format!("\"{}\" -background", self.exe.display())
    }

    /// Tells whether it's turned on for this executable.
    pub fn enabled(&self) -> anyhow::Result<bool> {
        match self.root.open(RUN_KEY).and_then(|k| k.get_string(APP_NAME)) {
            Ok(v) => Ok(v == self.command()),
            Err(e) if missing(&e) => Ok(false),
            Err(e) => Err(plain(e)),
        }
    }

    /// Turns the automatic start on or off.
    pub fn set(&self, on: bool) -> anyhow::Result<()> {
        let key = self.root.create(RUN_KEY).map_err(plain)?;
        let done = if on { key.set_string(APP_NAME, self.command()) } else { key.remove_value(APP_NAME) };
        match done {
            Err(e) if on || !missing(&e) => Err(plain(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn errors_as_sentences() {
        assert_eq!(sentence(&anyhow!("the configuration is damaged")), "The configuration is damaged.");
        assert_eq!(sentence(&anyhow!("")), "");
        assert_eq!(sentence(&anyhow!("ñandú (os error)")), "ñandú (os error).");
        let e = anyhow::Error::from(io::Error::from_raw_os_error(112)).context("copy the program");
        let text = sentence(&e);
        assert!(text.starts_with("Copy the program: ") && !text.contains("os error") && !text.ends_with(".."), "{text}");
    }

    #[test]
    fn opening_something_that_does_not_exist() {
        let target = rustbox_testutil::dir().join("missing").display().to_string();
        let e = open(&target).unwrap_err();
        assert!(format!("{e:#}").starts_with(&format!("couldn't open {target}: ")), "{e:#}");
    }
}
