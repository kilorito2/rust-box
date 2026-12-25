//! A pack that small contents share. With a file for each one, storing it would mean
//! creating a file, waiting for the disk and having the antivirus look at it, and a
//! hundred thousand contents would be a hundred thousand files more.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use rustbox_flush::Flusher;

/// Once it reaches this size, another one is started.
const FULL: u64 = 16 << 20;

pub struct Shelf {
    pub name: String,
    file: File,
    /// The same file, opened again to flush it. Windows does one thing at a time for each
    /// time a file is opened: with a single one, nobody could write during a flush, and each
    /// flush would serve only one.
    flushing: File,
    end: Mutex<u64>,
    /// The same, for those that only want to look.
    size: AtomicU64,
    flusher: Flusher,
}

impl Shelf {
    pub fn create(path: &Path, name: String) -> io::Result<Shelf> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(path)?;
        let flushing = OpenOptions::new().write(true).open(path)?;
        #[cfg(unix)]
        for dir in path.ancestors().skip(1).take(2) {
            File::open(dir)?.sync_all()?;
        }
        Ok(Shelf { name, file, flushing, end: Mutex::new(0), size: AtomicU64::new(0), flusher: Flusher::default() })
    }

    pub fn is_full(&self) -> bool {
        self.size.load(Ordering::Relaxed) >= FULL
    }

    /// Adds data and returns where it starts, once it's safe on the disk.
    pub fn add(&self, data: &[u8]) -> io::Result<u64> {
        let (start, write) = {
            let mut end = self.end.lock().unwrap_or_else(PoisonError::into_inner);
            let start = *end;
            // If it's cut half way, the next one writes over it.
            (&self.file).seek(SeekFrom::Start(start))?;
            (&self.file).write_all(data)?;
            *end += data.len() as u64;
            self.size.store(*end, Ordering::Relaxed);
            (start, self.flusher.wrote())
        };
        self.flusher.wait(write, || self.flushing.sync_all())?;
        Ok(start)
    }
}
