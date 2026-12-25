//! Keeps file contents, identified by their hash. Every operation blocks.

use std::fs::File;
use std::path::Path;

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

/// A content-addressed store in a local folder. The key is the SHA-256 in
/// hexadecimal, so an object never changes or gets overwritten.
#[derive(Clone)]
pub struct Disk {}

#[allow(unused_variables)]
impl Disk {
    /// Prepares the folder and discards uploads that were left half done.
    pub fn new(dir: &Path) -> Result<Disk> {
        todo!()
    }
    /// Starts receiving a content.
    pub fn upload(&self, sha: &str) -> Result<Upload> {
        todo!()
    }
    pub fn open(&self, sha: &str) -> Result<File> {
        todo!()
    }
    /// The size of a content, if it's stored.
    pub fn has(&self, sha: &str) -> Result<Option<u64>> {
        todo!()
    }
    /// Removes a piece of content; it doesn't fail if missing.
    pub fn delete(&self, sha: &str) -> Result<()> {
        todo!()
    }
}

/// A content being received, in a temporary file. Dropping it leaves no trace.
pub struct Upload {}

#[allow(unused_variables)]
impl Upload {
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        todo!()
    }
    /// Publishes the content, only if its hash is the declared one. Returns its size.
    pub fn finish(self) -> Result<u64> {
        todo!()
    }
}
