//! Contents in chunks, to move only those the other end doesn't have. Everything here
//! blocks.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use bytes::{Buf, Bytes};
use data_encoding::HEXLOWER;
use rustbox_api::parts::{MAX_CHUNK, encode_list};
use rustbox_vault::{Cutter, Cutting, Name, Vault};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::fault::Fault;
use crate::files::Folder;

/// How much is read at a time to cut a file.
const READ: usize = 1 << 20;

/// Where a chunk is in a file.
#[derive(Clone, Copy)]
struct Place {
    at: u64,
    size: usize,
}

/// A file of the folder, cut into chunks.
pub struct Cut {
    file: File,
    /// In order.
    chunks: Vec<(Name, Place)>,
    pub hash: String,
    cutter: Cutter,
    _folder: Arc<Folder>,
}

impl Cut {
    pub fn new(folder: Arc<Folder>, path: &str, cutter: Cutter, stop: &CancellationToken) -> Result<Cut, Fault> {
        let mut file = folder.root.open_file(path)?;
        let (mut hash, mut cutting, mut chunks, mut at) = (Sha256::new(), Cutting::new(&cutter), Vec::new(), 0);
        let mut add = |chunk: &[u8]| {
            chunks.push((cutter.name(chunk), Place { at, size: chunk.len() }));
            at += chunk.len() as u64;
            Ok::<_, Fault>(())
        };
        let mut data = vec![0; READ];
        loop {
            if stop.is_cancelled() {
                return Err(Fault::Canceled);
            }
            match file.read(&mut data) {
                Ok(0) => break,
                Ok(n) => {
                    hash.update(&data[..n]);
                    cutting.push(&data[..n], &mut add)?;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        cutting.finish(&mut add)?;
        Ok(Cut { file, chunks, hash: HEXLOWER.encode(&hash.finalize()), cutter, _folder: folder })
    }

    /// The names of the chunks, without repeating any.
    pub fn names(&self) -> Vec<Name> {
        let mut seen = HashSet::new();
        self.chunks.iter().map(|(name, _)| *name).filter(|n| seen.insert(*n)).collect()
    }

    /// Reads a chunk, if it's still what it was.
    fn read(&self, name: &Name, place: Place) -> Result<Vec<u8>, Fault> {
        let data = read_at(&self.file, place).map_err(|e| if e.kind() == ErrorKind::UnexpectedEof { Fault::Changing } else { e.into() })?;
        if self.cutter.name(&data) == *name { Ok(data) } else { Err(Fault::Changing) }
    }
}

fn read_at(mut file: &File, place: Place) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; place.size];
    file.seek(SeekFrom::Start(place.at))?;
    file.read_exact(&mut data)?;
    Ok(data)
}

/// An upload: the list of chunks and those that the server lacks.
pub struct Sending {
    cut: Arc<Cut>,
    /// The ones to be sent. They go away as they are.
    missing: HashSet<Name>,
    vault: Option<Arc<Vault>>,
    began: bool,
    next: usize,
}

impl Sending {
    pub fn new(cut: Arc<Cut>, missing: HashSet<Name>, vault: Option<Arc<Vault>>) -> Self {
        Self { cut, missing, vault, began: false, next: 0 }
    }

    /// The next piece of the body.
    pub fn read(&mut self) -> Result<Option<Bytes>, Fault> {
        if !self.began {
            self.began = true;
            let list: Vec<_> = self.cut.chunks.iter().map(|(name, _)| (*name, self.missing.contains(name))).collect();
            return Ok(Some(encode_list(&list).into()));
        }
        while let Some((name, place)) = self.cut.chunks.get(self.next) {
            self.next += 1;
            if !self.missing.remove(name) {
                continue;
            }
            let mut data = self.cut.read(name, *place)?;
            if let Some(vault) = &self.vault {
                data = vault.seal_chunk(name, &data)?;
            }
            return Ok(Some([&(data.len() as u32).to_le_bytes()[..], &data].concat().into()));
        }
        Ok(None)
    }
}

/// What is needed to put a content together.
pub struct Recipe {
    /// Every chunk, in order.
    pub names: Vec<Name>,
    /// A local file that has some of them.
    pub old: Option<Cut>,
    pub vault: Option<Arc<Vault>>,
}

impl Recipe {
    /// The chunks that have to come from the server, in the order they are needed.
    pub fn missing(&self) -> Vec<Name> {
        let mut seen: HashSet<Name> = self.old.iter().flat_map(|old| old.chunks.iter().map(|(name, _)| *name)).collect();
        self.names.iter().copied().filter(|n| seen.insert(*n)).collect()
    }

    /// Hands over the content in order. `written` is what was already handed over, to
    /// take from there what is repeated. The chunks that are missing arrive through
    /// `queue`, which ends in `None`.
    pub fn follow(&self, written: &File, queue: mpsc::Receiver<Option<Bytes>>, mut each: impl FnMut(&[u8]) -> Result<(), Fault>) -> Result<(), Fault> {
        let have: HashMap<Name, Place> = self.old.iter().flat_map(|old| old.chunks.iter().copied()).collect();
        let (mut arrived, mut frames, mut at) = (HashMap::new(), Frames { queue, now: Bytes::new() }, 0);
        for name in &self.names {
            let data = if let (Some(old), Some(place)) = (&self.old, have.get(name)) {
                old.read(name, *place)?
            } else if let Some(place) = arrived.get(name) {
                read_at(written, *place)?
            } else {
                let mut data = frames.next()?;
                if let Some(vault) = &self.vault {
                    data = vault.open_chunk(name, &data).context("the downloaded content arrived damaged")?;
                }
                arrived.insert(*name, Place { at, size: data.len() });
                data
            };
            each(&data)?;
            at += data.len() as u64;
        }
        frames.end()
    }
}

/// Reads chunks as they arrive, each one with its size in front.
struct Frames {
    queue: mpsc::Receiver<Option<Bytes>>,
    now: Bytes,
}

fn damaged() -> Fault {
    anyhow!("the downloaded content arrived damaged").into()
}

impl Frames {
    /// `false` if there is nothing left. If it's cut before that, whoever was sending gave up.
    fn more(&mut self) -> Result<bool, Fault> {
        while self.now.is_empty() {
            match self.queue.blocking_recv().ok_or(Fault::Canceled)? {
                Some(data) => self.now = data,
                None => return Ok(false),
            }
        }
        Ok(true)
    }

    fn fill(&mut self, mut out: &mut [u8]) -> Result<(), Fault> {
        while !out.is_empty() {
            if !self.more()? {
                return Err(damaged());
            }
            let n = out.len().min(self.now.len());
            self.now.copy_to_slice(&mut out[..n]);
            out = &mut out[n..];
        }
        Ok(())
    }

    fn next(&mut self) -> Result<Vec<u8>, Fault> {
        let mut size = [0; 4];
        self.fill(&mut size)?;
        let size = u32::from_le_bytes(size) as usize;
        if size > MAX_CHUNK {
            return Err(damaged());
        }
        let mut data = vec![0; size];
        self.fill(&mut data)?;
        Ok(data)
    }

    fn end(&mut self) -> Result<(), Fault> {
        if self.more()? { Err(damaged()) } else { Ok(()) }
    }
}
