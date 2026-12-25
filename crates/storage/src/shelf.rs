//! A pack that small contents share. With a file for each one, storing it would mean
//! creating a file, waiting for the disk and having the antivirus look at it, and a
//! hundred thousand contents would be a hundred thousand files more.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use rustbox_flush::Flusher;

/// Once it reaches this size, another one is started.
const FULL: u64 = 16 << 20;

pub struct Shelf {
    pub name: String,
    file: File,
    end: Mutex<u64>,
    flusher: Flusher,
}

impl Shelf {
    pub fn create(path: &Path, name: String) -> io::Result<Shelf> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(path)?;
        #[cfg(unix)]
        for dir in path.ancestors().skip(1).take(2) {
            File::open(dir)?.sync_all()?;
        }
        Ok(Shelf { name, file, end: Mutex::new(0), flusher: Flusher::default() })
    }

    pub fn is_full(&self) -> bool {
        *self.end.lock().unwrap_or_else(PoisonError::into_inner) >= FULL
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
            (start, self.flusher.wrote())
        };
        self.flusher.wait(write, || self.file.sync_all())?;
        Ok(start)
    }
}
