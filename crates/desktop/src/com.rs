//! COM calls: the folder picker and the shortcuts.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};
use std::time::Duration;
use std::{ffi::OsString, os::windows::ffi::OsStringExt, thread};

use anyhow::{Context, anyhow, bail};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, IShellLinkW, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DestroyWindow, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, SM_CXSCREEN, SM_CYSCREEN,
    SetForegroundWindow, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{HSTRING, Interface, PWSTR, w};

use crate::os::{open, plain};

/// Undoes `CoInitializeEx` when it's dropped, on the thread that called it.
struct Com;

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: it only exists after a successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() };
    }
}

/// Runs `f` on its own thread with COM initialized.
pub(crate) fn with_com<T: Send>(f: impl FnOnce() -> anyhow::Result<T> + Send) -> anyhow::Result<T> {
    let work = || {
        // SAFETY: the thread is new and has no COM yet.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok().map_err(plain)?;
        let _com = Com;
        f()
    };
    thread::scope(|s| s.spawn(work).join()).unwrap_or_else(|_| Err(anyhow!("a call to Windows failed")))
}

/// An invisible window that always stays in front. Owning the dialog, it keeps it from
/// getting lost behind the browser, without tying it to a window of another process.
pub(crate) struct FrontWindow(HWND);

impl FrontWindow {
    pub(crate) fn new() -> windows::core::Result<FrontWindow> {
        // SAFETY: plain calls; the window belongs to this thread, which also destroys it.
        unsafe {
            // The folder dialog opens where its owner is: towards the center of the screen.
            let (x, y) = (GetSystemMetrics(SM_CXSCREEN) / 5, GetSystemMetrics(SM_CYSCREEN) / 6);
            let (style, ex) = (WS_POPUP | WS_VISIBLE, WS_EX_TOOLWINDOW | WS_EX_TOPMOST);
            let window = CreateWindowExW(ex, w!("STATIC"), w!("Rust Box"), style, x, y, 0, 0, None, None, None, None)?;
            // The foreground belongs to the browser, where the person just clicked the
            // button. Windows only gives it up to whoever shares its input; without this,
            // the administrator prompt is left blinking on the taskbar.
            let (this, front) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), None));
            let shared = front != 0 && front != this && AttachThreadInput(this, front, true).as_bool();
            let _ = SetForegroundWindow(window);
            if shared {
                let _ = AttachThreadInput(this, front, false);
            }
            Ok(FrontWindow(window))
        }
    }

    pub(crate) fn handle(&self) -> HWND {
        self.0
    }
}

impl Drop for FrontWindow {
    fn drop(&mut self) {
        // SAFETY: HWND isn't Send, so this is the thread that created it.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// Opens a folder in front of the browser it was requested from. With a plain
/// [`open`], Explorer stays behind and it looks like nothing happened.
pub fn open_folder(dir: &Path) -> anyhow::Result<()> {
    let front = FrontWindow::new().map_err(plain)?;
    const ANY_PROCESS: u32 = u32::MAX;
    // SAFETY: a call without pointers.
    let _ = unsafe { AllowSetForegroundWindow(ANY_PROCESS) };
    open(&dir.to_string_lossy())?;
    // The borrowed window only gives way once the other one has shown up.
    for _ in 0..20 {
        // SAFETY: a call without pointers.
        if unsafe { GetForegroundWindow() } != front.handle() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Shows the Windows dialog to choose a folder, starting at one. It returns `None` if
/// canceled.
pub fn pick_folder(start: &Path) -> anyhow::Result<Option<PathBuf>> {
    static PICKING: Mutex<()> = Mutex::new(());
    let _one = match PICKING.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => bail!("a window to choose a folder is already open: look for it on the taskbar"),
    };
    with_com(|| pick(start).map_err(plain))
}

fn pick(start: &Path) -> windows::core::Result<Option<PathBuf>> {
    // SAFETY: COM is initialized on this thread and every pointer outlives its call.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        let _ = dialog.SetTitle(w!("Choose a folder"));
        // The closest folder that exists. Windows doesn't understand paths with "/".
        let start: PathBuf = start.components().collect();
        if let Some(dir) = start.ancestors().find(|p| p.is_absolute() && p.is_dir())
            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(dir), None)
        {
            let _ = dialog.SetFolder(&item);
        }
        let owner = FrontWindow::new()?;
        match dialog.Show(Some(owner.handle())) {
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            r => r?,
        }
        Ok(Some(take_path(dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?)))
    }
}

/// Copies a path that Windows allocated and frees it.
///
/// # Safety
/// `text` has to come from a function that hands over its memory (`CoTaskMemAlloc`).
pub(crate) unsafe fn take_path(text: PWSTR) -> PathBuf {
    // SAFETY: it ends in zero, and nobody else uses it.
    unsafe {
        let path = OsString::from_wide(text.as_wide()).into();
        CoTaskMemFree(Some(text.0 as _));
        path
    }
}

/// Creates a shortcut to `target`.
pub(crate) fn write_shortcut(file: &Path, target: &Path, description: &str) -> anyhow::Result<()> {
    // SAFETY: COM is initialized on this thread and every pointer outlives its call.
    let write = || unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target))?;
        link.SetDescription(&HSTRING::from(description))?;
        link.SetWorkingDirectory(&HSTRING::from(target.parent().unwrap_or(target)))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(file), true)
    };
    with_com(|| write().map_err(plain)).context("create the shortcut")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_does_not_escape_the_com_thread() {
        let e = with_com::<()>(|| panic!("on purpose")).unwrap_err();
        assert_eq!(e.to_string(), "a call to Windows failed");
    }
}
