//! Contents in chunks, to move only those the other end doesn't have. Everything here
//! blocks.

use std::collections::{HashMap, HashSet, VecDeque};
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
use crate::root::{Stamp, stamp};

/// How much is read at a time to cut a file.
const READ: usize = 1 << 20;

/// Where a chunk is in a file.
#[derive(Clone, Copy, Debug)]
struct Place {
    at: u64,
    size: usize,
}

/// How a file is cut into chunks, in order, and what it was like at that moment.
#[derive(Debug)]
pub struct Cuts {
    chunks: Vec<(Name, Place)>,
    cutter: Cutter,
    stamp: Stamp,
}

/// A file of the folder, cut into chunks.
pub struct Cut {
    file: File,
    cuts: Arc<Cuts>,
    pub hash: String,
    _folder: Arc<Folder>,
}

impl Cut {
    pub fn new(folder: Arc<Folder>, path: &str, cutter: Cutter, stop: &CancellationToken) -> Result<Cut, Fault> {
        let mut file = folder.root.open_file(path)?;
        let stamp = stamp(&file)?;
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
            let n = read_some(&mut file, &mut data)?;
            if n == 0 {
                break;
            }
            hash.update(&data[..n]);
            cutting.push(&data[..n], &mut add)?;
        }
        cutting.finish(&mut add)?;
        Ok(Cut { file, cuts: Arc::new(Cuts { chunks, cutter, stamp }), hash: HEXLOWER.encode(&hash.finalize()), _folder: folder })
    }

    /// The same without reading the file again, if nobody touched it since then.
    pub fn again(folder: Arc<Folder>, path: &str, cuts: Arc<Cuts>, hash: String) -> Result<Cut, Fault> {
        let file = folder.root.open_file(path)?;
        if stamp(&file)? == cuts.stamp { Ok(Cut { file, cuts, hash, _folder: folder }) } else { Err(Fault::Changing) }
    }

    /// Fails if the file changed since it began to be read.
    pub fn confirm(self) -> Result<(String, Arc<Cuts>), Fault> {
        if stamp(&self.file)? == self.cuts.stamp { Ok((self.hash, self.cuts)) } else { Err(Fault::Changing) }
    }

    /// The names of the chunks, without repeating any.
    pub fn names(&self) -> Vec<Name> {
        let mut seen = HashSet::new();
        self.cuts.chunks.iter().map(|(name, _)| *name).filter(|n| seen.insert(*n)).collect()
    }

    /// Reads a chunk, if it's still what it was.
    fn read(&self, name: &Name, place: Place) -> Result<Vec<u8>, Fault> {
        read_named(&self.file, &self.cuts.cutter, name, place)
    }
}

fn read_some(file: &mut File, data: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match file.read(data) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            done => return done,
        }
    }
}

fn read_at(mut file: &File, place: Place) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; place.size];
    file.seek(SeekFrom::Start(place.at))?;
    file.read_exact(&mut data)?;
    Ok(data)
}

fn read_named(file: &File, cutter: &Cutter, name: &Name, place: Place) -> Result<Vec<u8>, Fault> {
    let data = read_at(file, place).map_err(|e| if e.kind() == ErrorKind::UnexpectedEof { Fault::Changing } else { e.into() })?;
    if cutter.name(&data) == *name { Ok(data) } else { Err(Fault::Changing) }
}

/// A local file whose chunks the server told: it doesn't have to be read before knowing
/// what to ask for, so it's read only once, while the new one is written.
pub struct Old {
    file: File,
    /// Its chunks in order, according to the server.
    expected: Vec<Name>,
    cutter: Cutter,
    /// `None` at the end of the file.
    cutting: Option<Cutting>,
    /// Chunks already cut that nobody took yet.
    ready: VecDeque<(Name, Vec<u8>)>,
    /// Where the ones that went by are.
    places: HashMap<Name, Place>,
    at: u64,
    count: usize,
    /// So far, it's what the server said.
    same: bool,
    stamp: Stamp,
    _folder: Arc<Folder>,
}

impl Old {
    pub fn open(folder: Arc<Folder>, path: &str, cutter: Cutter, expected: Vec<Name>) -> Result<Old, Fault> {
        let file = folder.root.open_file(path)?;
        let (stamp, cutting) = (stamp(&file)?, Some(Cutting::new(&cutter)));
        let (ready, places) = (VecDeque::new(), HashMap::new());
        Ok(Old { file, expected, cutter, cutting, ready, places, at: 0, count: 0, same: true, stamp, _folder: folder })
    }

    fn next(&mut self) -> Result<Option<(Name, Vec<u8>)>, Fault> {
        while self.ready.is_empty()
            && let Some(mut cutting) = self.cutting.take()
        {
            let mut data = vec![0; READ];
            let n = {
                self.file.seek(SeekFrom::Start(self.at + cutting.waiting() as u64))?; // `chunk` may have moved it
                read_some(&mut self.file, &mut data)?
            };
            let (cutter, ready) = (&self.cutter, &mut self.ready);
            let add = |chunk: &[u8]| {
                ready.push_back((cutter.name(chunk), chunk.to_vec()));
                Ok::<_, Fault>(())
            };
            if n == 0 {
                cutting.finish(add)?;
            } else {
                cutting.push(&data[..n], add)?;
                self.cutting = Some(cutting);
            }
        }
        let Some((name, data)) = self.ready.pop_front() else { return Ok(None) };
        self.places.entry(name).or_insert(Place { at: self.at, size: data.len() });
        self.at += data.len() as u64;
        self.same &= self.expected.get(self.count) == Some(&name);
        self.count += 1;
        Ok(Some((name, data)))
    }

    fn chunk(&mut self, name: &Name) -> Result<Vec<u8>, Fault> {
        if let Some(place) = self.places.get(name) {
            return read_named(&self.file, &self.cutter, name, *place);
        }
        while let Some((found, data)) = self.next()? {
            if found == *name {
                return Ok(data);
            }
        }
        Err(Fault::Changing)
    }

    /// What the file was like, if all of it is what the server has.
    fn finish(mut self) -> Result<Option<Proof>, Fault> {
        while self.same && self.next()?.is_some() {}
        Ok((self.same && self.count == self.expected.len()).then_some(Proof { stamp: self.stamp, on_server: true }))
    }
}

/// While the file has this stamp, its content is the one it's supposed to be.
#[derive(Clone, Copy, Debug)]
pub struct Proof {
    pub stamp: Stamp,
    /// The server showed that it still has that content.
    pub on_server: bool,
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
            let list: Vec<_> = self.cut.cuts.chunks.iter().map(|(name, _)| (*name, self.missing.contains(name))).collect();
            return Ok(Some(encode_list(&list).into()));
        }
        while let Some((name, place)) = self.cut.cuts.chunks.get(self.next) {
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
    pub old: Option<Source>,
    pub vault: Option<Arc<Vault>>,
}

pub enum Source {
    /// Its chunks are known from reading it. The hash is the one it was supposed to have.
    Read(Cut, String),
    Told(Old),
}

impl Source {
    fn names(&self) -> HashSet<Name> {
        match self {
            Source::Read(cut, _) => cut.cuts.chunks.iter().map(|(name, _)| *name).collect(),
            Source::Told(old) => old.expected.iter().copied().collect(),
        }
    }

    fn proof(self) -> Result<Option<Proof>, Fault> {
        match self {
            Source::Read(cut, hash) => Ok((cut.hash == hash).then_some(Proof { stamp: cut.cuts.stamp, on_server: false })),
            Source::Told(old) => old.finish(),
        }
    }
}

impl Recipe {
    /// The chunks that have to come from the server, in the order they are needed.
    pub fn missing(&self) -> Vec<Name> {
        let mut seen = self.old.as_ref().map(Source::names).unwrap_or_default();
        self.names.iter().copied().filter(|n| seen.insert(*n)).collect()
    }

    /// Hands over the content in order. `written` is what was already handed over, to
    /// take from there what is repeated. The chunks that are missing arrive through
    /// `queue`, which ends in `None`. Returns what is known about the local file.
    pub fn follow(
        mut self,
        written: &File,
        queue: mpsc::Receiver<Option<Bytes>>,
        mut each: impl FnMut(&[u8]) -> Result<(), Fault>,
    ) -> Result<Option<Proof>, Fault> {
        let have = self.old.as_ref().map(Source::names).unwrap_or_default();
        let places: HashMap<Name, Place> = match &self.old {
            Some(Source::Read(cut, _)) => cut.cuts.chunks.iter().copied().collect(),
            _ => HashMap::new(),
        };
        let (mut arrived, mut frames, mut at) = (HashMap::new(), Frames { queue, now: Bytes::new() }, 0);
        for name in &self.names {
            let data = if have.contains(name)
                && let Some(old) = &mut self.old
            {
                match old {
                    Source::Read(cut, _) => cut.read(name, *places.get(name).ok_or_else(damaged)?)?,
                    Source::Told(old) => old.chunk(name)?,
                }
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
        frames.end()?;
        self.old.map_or(Ok(None), Source::proof)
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
