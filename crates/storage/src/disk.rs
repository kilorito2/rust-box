use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use data_encoding::HEXLOWER;
use sha2::{Digest, Sha256};

use crate::{Error, Result};

const TEMP_PREFIX: &str = "upload-";

/// A content-addressed store in a local folder. The key is the SHA-256 in
/// hexadecimal, so an object never changes or gets overwritten.
#[derive(Clone)]
pub struct Disk {
    dir: PathBuf,
    tmp: PathBuf,
}

impl Disk {
    /// Prepares the folder and discards uploads that were left half done.
    pub fn new(dir: &Path) -> Result<Disk> {
        let tmp = dir.join("tmp");
        create_dir(&tmp)?;
        for f in fs::read_dir(&tmp)?.flatten() {
            if f.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
                let _ = fs::remove_file(f.path()); // a stray temporary file is no reason not to start
            }
        }
        Ok(Disk { dir: dir.to_owned(), tmp })
    }

    fn path(&self, sha: &str) -> Result<PathBuf> {
        if !rustbox_api::valid_sha256(sha) {
            return Err(anyhow::anyhow!("invalid hash").into());
        }
        Ok(self.dir.join(&sha[..2]).join(sha))
    }

    /// Starts receiving a content.
    pub fn upload(&self, sha: &str) -> Result<Upload> {
        let dst = self.path(sha)?;
        let temp = self.tmp.join(format!("{TEMP_PREFIX}{:032x}", rand::random::<u128>()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = Some(options.open(&temp)?);
        Ok(Upload { file, temp, dst, sha: sha.to_owned(), hash: Sha256::new(), size: 0 })
    }

    pub fn open(&self, sha: &str) -> Result<File> {
        match File::open(self.path(sha)?) {
            Err(e) if e.kind() == ErrorKind::NotFound => Err(Error::NotFound),
            r => Ok(r?),
        }
    }

    /// The size of a content, if it's stored.
    pub fn has(&self, sha: &str) -> Result<Option<u64>> {
        match fs::metadata(self.path(sha)?) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            r => Ok(Some(r?.len())),
        }
    }

    /// Removes a piece of content; it doesn't fail if missing. Only the cleanup uses it,
    /// after confirming that no version needs it.
    pub fn delete(&self, sha: &str) -> Result<()> {
        match fs::remove_file(self.path(sha)?) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            r => Ok(r?),
        }
    }
}

/// Creates a folder that only its owner can read, and those that contain it.
fn create_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// A content being received, in a temporary file. Dropping it leaves no trace.
pub struct Upload {
    /// `None` once closed.
    file: Option<File>,
    temp: PathBuf,
    dst: PathBuf,
    sha: String,
    hash: Sha256,
    size: u64,
}

impl Upload {
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        let file = self.file.as_mut().ok_or_else(|| anyhow::anyhow!("the upload is closed"))?;
        file.write_all(data)?;
        self.hash.update(data);
        self.size += data.len() as u64;
        Ok(())
    }

    /// Publishes the content, only if its hash is the declared one. Returns its size.
    pub fn finish(mut self) -> Result<u64> {
        if HEXLOWER.encode(&self.hash.finalize_reset()) != self.sha {
            return Err(Error::HashMismatch);
        }
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        if self.stored() {
            return Ok(self.size);
        }
        if let Some(parent) = self.dst.parent() {
            create_dir(parent)?;
        }
        // On Windows, antivirus software may hold on to a freshly written file.
        let mut tries = 0;
        while let Err(e) = fs::rename(&self.temp, &self.dst) {
            if self.stored() {
                break; // another upload of the same content got there first
            }
            if tries == 10 {
                return Err(e.into());
            }
            tries += 1;
            thread::sleep(Duration::from_millis(50));
        }
        Ok(self.size)
    }

    fn stored(&self) -> bool {
        fs::metadata(&self.dst).is_ok_and(|m| m.len() == self.size)
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        self.file = None; // closed before removing it
        let _ = fs::remove_file(&self.temp); // gone already once it has been renamed
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn sum(s: &str) -> String {
        HEXLOWER.encode(&Sha256::digest(s))
    }

    fn put(d: &Disk, sha: &str, data: &str) -> Result<u64> {
        let mut u = d.upload(sha)?;
        for part in data.as_bytes().chunks(2) {
            u.write(part)?;
        }
        u.finish()
    }

    fn read(d: &Disk, sha: &str) -> String {
        let mut got = String::new();
        d.open(sha).unwrap().read_to_string(&mut got).unwrap();
        got
    }

    fn temporary(dir: &Path) -> usize {
        fs::read_dir(dir.join("tmp")).unwrap().count()
    }

    #[test]
    fn disk() {
        let dir = rustbox_testutil::dir();
        let d = Disk::new(&dir).unwrap();
        for _ in 0..2 {
            assert_eq!(put(&d, &sum("hello"), "hello").unwrap(), 5); // idempotent
        }
        assert_eq!(read(&d, &sum("hello")), "hello");

        assert!(matches!(put(&d, &sum("another"), "corrupt"), Err(Error::HashMismatch)));
        assert!(matches!(d.open(&sum("another")), Err(Error::NotFound)), "should not have been published");
        assert!(d.open("../../secret").is_err(), "accepted a hash that is a path");
        assert!(d.upload("../../secret").is_err(), "accepted a hash that is a path");
        assert_eq!(temporary(&dir), 0, "temporary files left");

        assert_eq!(d.has(&sum("hello")).unwrap(), Some(5));
        for _ in 0..2 {
            d.delete(&sum("hello")).unwrap();
        }
        assert_eq!(d.has(&sum("hello")).unwrap(), None, "it wasn't removed");
        assert_eq!(put(&d, &sum(""), "").unwrap(), 0);
        assert_eq!(d.has(&sum("")).unwrap(), Some(0));
    }

    #[test]
    fn dropping_an_upload_leaves_no_trace() {
        let dir = rustbox_testutil::dir();
        let d = Disk::new(&dir).unwrap();
        let mut u = d.upload(&sum("hello")).unwrap();
        u.write(b"hello").unwrap(); // complete, but nobody said it was over
        assert_eq!(temporary(&dir), 1);
        drop(u);
        assert_eq!(temporary(&dir), 0);
        assert_eq!(d.has(&sum("hello")).unwrap(), None);
    }

    #[test]
    fn starting_discards_half_done_uploads() {
        let dir = rustbox_testutil::dir();
        drop(Disk::new(&dir).unwrap());
        fs::write(dir.join("tmp").join("upload-123"), "half").unwrap(); // as Go names them
        fs::write(dir.join("tmp").join("notes.txt"), "not ours").unwrap();
        Disk::new(&dir).unwrap();
        assert_eq!(temporary(&dir), 1);
        assert!(dir.join("tmp").join("notes.txt").exists());
    }

    #[test]
    fn replaces_a_truncated_content() {
        let dir = rustbox_testutil::dir();
        let d = Disk::new(&dir).unwrap();
        put(&d, &sum("hello"), "hello").unwrap();
        fs::write(d.path(&sum("hello")).unwrap(), "he").unwrap();
        put(&d, &sum("hello"), "hello").unwrap();
        assert_eq!(read(&d, &sum("hello")), "hello");
    }

    #[test]
    fn same_content_at_once() {
        let dir = rustbox_testutil::dir();
        let d = Disk::new(&dir).unwrap();
        let data = "x".repeat(100_000);
        let sha = sum(&data);
        for _ in 0..5 {
            thread::scope(|s| {
                let all: Vec<_> = (0..8).map(|_| s.spawn(|| put(&d, &sha, &data).unwrap())).collect();
                for t in all {
                    assert_eq!(t.join().unwrap(), 100_000);
                }
            });
            assert_eq!(read(&d, &sha), data);
            assert_eq!(temporary(&dir), 0);
            d.delete(&sha).unwrap();
        }
    }
}
