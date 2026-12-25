//! Keeps two programs from using the same data at once.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

use fs4::{FileExt, TryLockError};

/// Why the lock couldn't be taken.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another program holds it.
    #[error("another program is already using this data")]
    Held,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Held until it's dropped. The system releases it on its own if the program dies.
#[derive(Debug)]
pub struct Lock {
    _file: File,
}

/// Takes the lock at `path`, creating the file if it's missing.
pub fn acquire(path: &Path) -> Result<Lock, Error> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    match FileExt::try_lock(&file) {
        Ok(()) => Ok(Lock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(Error::Held),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_at_a_time() {
        let file = std::env::temp_dir().join(format!("rustbox-lock-{}", std::process::id()));
        let first = acquire(&file).unwrap();
        assert!(matches!(acquire(&file), Err(Error::Held)));
        drop(first);
        drop(acquire(&file).unwrap());
        std::fs::remove_file(file).unwrap();
    }
}
