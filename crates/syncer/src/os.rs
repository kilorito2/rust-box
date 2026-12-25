//! What each system says in its own way.

use std::io;
use std::path::Path;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    ERROR_DIRECTORY, ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL, ERROR_LOCK_VIOLATION, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
};

#[cfg(windows)]
fn is_any(e: &io::Error, codes: &[u32]) -> bool {
    e.raw_os_error().is_some_and(|code| codes.contains(&(code as u32)))
}

/// Recognizes "a/b" when "a" is a file.
pub fn is_not_dir(e: &io::Error) -> bool {
    #[cfg(windows)]
    if is_any(e, &[ERROR_DIRECTORY, ERROR_PATH_NOT_FOUND]) {
        return true;
    }
    e.kind() == io::ErrorKind::NotADirectory
}

/// Tells whether the error means that there's nothing with that name.
pub fn is_missing(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || is_not_dir(e)
}

/// Recognizes a file another program has open without sharing.
#[cfg(windows)]
pub fn in_use(e: &io::Error) -> bool {
    is_any(e, &[ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION])
}

#[cfg(not(windows))]
pub fn in_use(_: &io::Error) -> bool {
    false
}

pub fn disk_full(e: &io::Error) -> bool {
    #[cfg(windows)]
    if is_any(e, &[ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL]) {
        return true;
    }
    matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}

/// Hides the internal folder in Explorer. It is cosmetic.
#[cfg(windows)]
pub fn hide(dir: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, SetFileAttributesW};
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `path` ends in zero and outlives both calls.
    unsafe {
        let attributes = GetFileAttributesW(path.as_ptr());
        if attributes != INVALID_FILE_ATTRIBUTES {
            SetFileAttributesW(path.as_ptr(), attributes | FILE_ATTRIBUTE_HIDDEN);
        }
    }
}

#[cfg(not(windows))]
pub fn hide(_: &Path) {} // the leading dot already hides it
