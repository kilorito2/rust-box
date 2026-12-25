//! Keeps file contents, identified by their hash. Every operation blocks.

mod disk;

pub use disk::{Disk, Upload};

use std::io;

/// What can go wrong; the caller tells the variants apart.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the content doesn't match the declared hash")]
    HashMismatch,
    #[error("content not found")]
    NotFound,
    #[error("the server's disk is full")]
    NoSpace,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A full disk is told apart, because the person can fix it. The standard library
/// already translates each system's codes.
impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        if matches!(err.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
            tracing::warn!(%err, "no space left to store a content");
            return Self::NoSpace;
        }
        Self::Other(err.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_disk() {
        #[cfg(windows)]
        let (full, other) = ([39, 112, 1295], 5); // HANDLE_DISK_FULL, DISK_FULL, DISK_QUOTA_EXCEEDED; ACCESS_DENIED
        #[cfg(target_os = "linux")]
        let (full, other) = ([28, 122], 13); // ENOSPC, EDQUOT; EACCES
        #[cfg(any(windows, target_os = "linux"))]
        {
            for code in full {
                assert!(matches!(io::Error::from_raw_os_error(code).into(), Error::NoSpace), "code {code}");
            }
            assert!(matches!(io::Error::from_raw_os_error(other).into(), Error::Other(_)));
        }
    }
}
