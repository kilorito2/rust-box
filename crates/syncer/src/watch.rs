//! Reports changes at any level of the folder. Other watchers open each subfolder
//! separately, and on Windows that prevents renaming the ones that contain them; a single
//! recursive watch on the root bothers nobody.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::thread;

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{ERROR_NOTIFY_ENUM_DIR, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, ReadDirectoryChangesW,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};

use crate::files::Folder;

/// The maximum for network folders.
const BUFFER: usize = 64 << 10;

pub struct Watcher {
    /// Relative paths; "" if notifications were lost.
    pub events: mpsc::Receiver<String>,
    stop: Arc<Event>,
}

impl Watcher {
    pub fn new(dir: &Path, folder: Arc<Folder>) -> io::Result<Watcher> {
        let dir = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
            .open(dir)?;
        let (send, events) = mpsc::channel(256);
        let (stop, ready) = (Arc::new(Event::new()?), Event::new()?);
        let stopped = stop.clone();
        thread::Builder::new().name("watcher".into()).spawn(move || {
            if let Err(err) = watch(&dir, &stopped, &ready, &send) {
                tracing::warn!(%err, "change notifications stopped: rescanning only");
            }
            drop(dir);
            drop(folder); // last: it tells that nothing uses the folder anymore
        })?;
        Ok(Watcher { events, stop })
    }

    /// Everything is already watched.
    pub async fn refresh(&self) {}
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: the event is open.
        unsafe { SetEvent(self.stop.0.as_raw_handle()) };
    }
}

struct Event(OwnedHandle);

impl Event {
    fn new() -> io::Result<Event> {
        // SAFETY: the handle is new and has no other owner.
        unsafe {
            let handle = CreateEventW(null(), 1, 0, null());
            if handle.is_null() { Err(io::Error::last_os_error()) } else { Ok(Event(OwnedHandle::from_raw_handle(handle))) }
        }
    }
}

fn watch(dir: &File, stop: &Event, ready: &Event, events: &mpsc::Sender<String>) -> io::Result<()> {
    let mut buf = vec![0u32; BUFFER / size_of::<u32>()]; // aligned, as the system wants it
    // Doesn't block: with the queue full there's already a pending cycle that will see it.
    let send = |p: String| drop(events.try_send(p));
    while let Some(n) = read(dir, stop, ready, &mut buf)? {
        // SAFETY: any bytes are valid, and they are the ones of `buf`.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), BUFFER) };
        match bytes.get(..n) {
            None | Some([]) => send(String::new()), // there were more changes than fit
            Some(bytes) => parse(bytes, send),
        }
    }
    Ok(())
}

/// Waits for changes and returns how many bytes describe them. `None` = it has to stop.
fn read(dir: &File, stop: &Event, ready: &Event, buf: &mut [u32]) -> io::Result<Option<usize>> {
    const CHANGES: u32 = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
    let (dir, ready) = (dir.as_raw_handle(), ready.0.as_raw_handle());
    let mut overlapped = OVERLAPPED { hEvent: ready, ..Default::default() };
    let mut n = 0;
    // SAFETY: the handles are open, and `buf` and `overlapped` aren't touched or released
    // until GetOverlappedResult confirms that the system finished with them.
    let (stopped, ok) = unsafe {
        if ReadDirectoryChangesW(dir, buf.as_mut_ptr().cast(), size_of_val(buf) as u32, 1, CHANGES, null_mut(), &mut overlapped, None) == 0 {
            return Err(io::Error::last_os_error());
        }
        let stopped = WaitForMultipleObjects(2, [stop.0.as_raw_handle(), ready].as_ptr(), 0, INFINITE) != WAIT_OBJECT_0 + 1;
        if stopped {
            CancelIoEx(dir, &overlapped);
        }
        (stopped, GetOverlappedResult(dir, &overlapped, &mut n, 1) != 0)
    };
    if stopped {
        return Ok(None);
    }
    if ok {
        return Ok(Some(n as usize));
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(ERROR_NOTIFY_ENUM_DIR as i32) => Ok(Some(0)),
        e => Err(e),
    }
}

/// Reads a chain of `FILE_NOTIFY_INFORMATION`: offset of the next one, action, size of
/// the name and name.
fn parse(mut bytes: &[u8], send: impl Fn(String)) {
    let number = |bytes: &[u8], at: usize| bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    while let Some(name) = number(bytes, 8).and_then(|size| bytes.get(12..12 + size as usize)) {
        let name: Vec<u16> = name.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        send(String::from_utf16_lossy(&name).replace('\\', "/"));
        match number(bytes, 0) {
            Some(next) if next > 0 => bytes = bytes.get(next as usize..).unwrap_or_default(),
            _ => return,
        }
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
