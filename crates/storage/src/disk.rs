use std::collections::HashMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, anyhow};
use data_encoding::HEXLOWER;
use fastcdc::v2020::{FastCDC, Normalization};
use rustbox_api::valid_sha256;
use sha2::{Digest, Sha256};

use crate::index::{Index, Part, Place};
use crate::key::{Cipher, Name};
use crate::{Error, Key, Result};

const TEMP_PREFIX: &str = "upload-";

/// Sizes of the chunks. Smaller ones save more when a file changes a little; larger ones
/// compress better and are fewer to keep track of. Changing them only means that what is
/// already stored isn't recognized as repeated.
const MIN_CHUNK: usize = 256 << 10;
const AVG_CHUNK: usize = 1 << 20;
const MAX_CHUNK: usize = 4 << 20;

/// A content-addressed store in a local folder. The key is the SHA-256 in hexadecimal, so
/// a content never changes or gets overwritten.
#[derive(Clone)]
pub struct Disk {
    store: Arc<Store>,
}

struct Store {
    dir: PathBuf,
    cipher: Cipher,
    index: Mutex<Index>,
}

impl Disk {
    /// Prepares the folder and discards uploads that were left half done.
    pub fn new(dir: &Path, key: &Key) -> Result<Disk> {
        create_dir(&dir.join("tmp"))?;
        let cipher = Cipher::new(key);
        let index = Index::open(&dir.join("index.db"), &cipher.check)?;
        let store = Store { dir: dir.to_owned(), cipher, index: Mutex::new(index) };
        for f in fs::read_dir(dir.join("tmp"))?.flatten() {
            let file = f.file_name();
            let Some(name) = file.to_str().and_then(|n| n.strip_prefix(TEMP_PREFIX)) else { continue };
            if store.index().has_pack(name)? {
                store.settle(name); // the power went out right after recording it
            } else {
                let _ = fs::remove_file(f.path()); // a stray temporary file is no reason not to start
            }
        }
        Ok(Disk { store: Arc::new(store) })
    }

    /// Starts receiving a content.
    pub fn upload(&self, sha: &str) -> Result<Upload> {
        check(sha)?;
        let pack = Pack::create(&self.store.dir)?;
        Ok(Upload {
            store: self.store.clone(),
            sha: sha.to_owned(),
            hash: Sha256::new(),
            size: 0,
            waiting: Vec::new(),
            pack,
            parts: Vec::new(),
            new: Vec::new(),
            seen: HashMap::new(),
        })
    }

    pub fn open(&self, sha: &str) -> Result<Content> {
        check(sha)?;
        for _ in 0..2 {
            let found = self.store.index().read(sha)?;
            if let Some((size, chunks)) = found {
                return Ok(Content { size, from: Source::Chunks(Chunks { store: self.store.clone(), chunks, next: 0, data: Vec::new(), at: 0 }) });
            }
            match File::open(self.store.whole(sha)) {
                Err(e) if e.kind() == ErrorKind::NotFound => {} // it may have just been converted
                r => {
                    let file = r?;
                    return Ok(Content { size: file.metadata()?.len(), from: Source::Whole(file) });
                }
            }
        }
        Err(Error::NotFound)
    }

    /// The size of a content, if it's stored.
    pub fn has(&self, sha: &str) -> Result<Option<u64>> {
        check(sha)?;
        if let Some(size) = self.store.index().size(sha)? {
            return Ok(Some(size));
        }
        match fs::metadata(self.store.whole(sha)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            r => Ok(Some(r?.len())),
        }
    }

    /// What all the contents take up on the disk, without what older versions stored and
    /// hasn't been converted yet.
    pub fn stored(&self) -> Result<u64> {
        self.store.index().stored()
    }

    /// Forgets a content; it doesn't fail if missing. Only the cleanup uses it, after
    /// confirming that no version needs it. The space is freed by [`Disk::tidy`].
    pub fn delete(&self, sha: &str) -> Result<()> {
        check(sha)?;
        self.store.index().delete(sha)?;
        match fs::remove_file(self.store.whole(sha)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            r => Ok(r?),
        }
    }

    /// Converts what older versions stored, and frees the space of the chunks nobody uses.
    /// Returns how much. Two at once would get in each other's way.
    pub fn tidy(&self) -> Result<u64> {
        self.convert()?;
        self.store.index().sweep()?;
        let wasteful = self.store.index().wasteful()?;
        let mut added = 0;
        for pack in wasteful {
            match self.repack(pack) {
                Ok(size) => added += size,
                Err(Error::NoSpace) => return Err(Error::NoSpace),
                Err(err) => tracing::warn!(%err, "couldn't compact a part of the store"),
            }
        }
        let mut freed = 0;
        let doomed = self.store.index().doomed()?;
        for (id, name, size) in doomed {
            match self.store.remove(&name) {
                Ok(()) => {
                    self.store.index().removed(id)?;
                    freed += size;
                }
                Err(err) => tracing::warn!(%err, "couldn't free a part of the store, will retry in the next cleanup"),
            }
        }
        Ok(freed.saturating_sub(added))
    }

    /// Copies what is still used of a pack to a new one, as it is. Returns its size.
    fn repack(&self, old: i64) -> Result<u64> {
        let mut pack = Pack::create(&self.store.dir)?;
        let mut moved = Vec::new();
        let chunks = self.store.index().in_pack(old)?;
        for id in chunks {
            let place = self.store.index().place(id)?;
            let sealed = self.store.sealed(&place)?;
            let start = pack.add(&sealed)?;
            moved.push((id, Place { pack: pack.name.clone(), start, ..place }));
        }
        pack.sync()?;
        self.store.index().moved(old, &moved)?;
        let size = pack.size;
        self.store.keep(pack);
        Ok(size)
    }

    /// Older versions stored each content whole, in a file named after its hash.
    fn convert(&self) -> Result<()> {
        for dir in fs::read_dir(&self.store.dir)?.flatten() {
            if dir.file_name().len() != 2 {
                continue;
            }
            for f in fs::read_dir(dir.path())?.flatten() {
                let name = f.file_name();
                let Some(sha) = name.to_str().filter(|n| valid_sha256(n)) else { continue };
                match self.convert_one(sha, &f.path()) {
                    // Damaged, but it's the only one there is.
                    Err(Error::HashMismatch) => tracing::error!(sha256 = sha, "a stored content is damaged"),
                    done => done?,
                }
            }
            let _ = fs::remove_dir(dir.path()); // only if it's empty
        }
        Ok(())
    }

    fn convert_one(&self, sha: &str, path: &Path) -> Result<()> {
        let stored = self.store.index().size(sha)?;
        if stored.is_none() {
            let mut upload = self.upload(sha)?;
            let mut file = File::open(path)?;
            let mut data = vec![0; AVG_CHUNK];
            loop {
                let n = file.read(&mut data)?;
                if n == 0 {
                    break;
                }
                upload.write(&data[..n])?;
            }
            upload.finish()?;
        }
        Ok(fs::remove_file(path)?)
    }
}

fn check(sha: &str) -> Result<()> {
    if valid_sha256(sha) { Ok(()) } else { Err(anyhow!("invalid hash").into()) }
}

impl Store {
    /// A panic half way through a transaction undoes it, so the index is still good.
    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where older versions stored a content.
    fn whole(&self, sha: &str) -> PathBuf {
        self.dir.join(&sha[..2]).join(sha)
    }

    fn pack(&self, name: &str) -> PathBuf {
        self.dir.join("packs").join(name.get(..2).unwrap_or(name)).join(name)
    }

    /// Takes a recorded pack to its place. If it can't be done now, it's still found where
    /// it is, and the next start tries again.
    fn settle(&self, name: &str) {
        let (from, to) = (temp(&self.dir, name), self.pack(name));
        let mut done = to.parent().map_or(Ok(()), create_dir);
        // On Windows, antivirus software may hold on to a freshly written file.
        for _ in 0..10 {
            done = done.and_then(|()| fs::rename(&from, &to));
            if done.is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
            done = Ok(());
        }
        tracing::warn!(pack = name, "a part of the store stays in the temporary folder for now");
    }

    fn keep(&self, mut pack: Pack) {
        pack.file = None;
        self.settle(&pack.name);
        pack.name.clear(); // so that dropping it doesn't remove it
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        for path in [self.pack(name), temp(&self.dir, name)] {
            match fs::remove_file(path) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                r => r?,
            }
        }
        Ok(())
    }

    /// Reads a chunk as it is on the disk.
    fn sealed(&self, place: &Place) -> io::Result<Vec<u8>> {
        let mut file = match File::open(self.pack(&place.pack)) {
            Err(e) if e.kind() == ErrorKind::NotFound => File::open(temp(&self.dir, &place.pack))?,
            r => r?,
        };
        file.seek(SeekFrom::Start(place.start))?;
        let mut data = vec![0; place.stored];
        file.read_exact(&mut data)?;
        Ok(data)
    }

    fn chunk(&self, id: i64) -> anyhow::Result<Vec<u8>> {
        let mut result = Err(anyhow!("a stored chunk is missing"));
        for _ in 0..3 {
            let place = self.index().place(id)?;
            result = match self.sealed(&place) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue, // it may have just been moved
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => Err(anyhow!("a stored chunk is incomplete")),
                Err(e) => return Err(e).context("read a stored chunk"), // the disk may answer next time
                Ok(sealed) => self.cipher.open(&place.name, &sealed, place.size),
            };
            break;
        }
        if let Err(err) = &result {
            tracing::error!(%err, "the store is damaged; the content can be sent again");
            self.index().damaged(id)?;
        }
        result
    }
}

fn temp(dir: &Path, name: &str) -> PathBuf {
    dir.join("tmp").join(format!("{TEMP_PREFIX}{name}"))
}

/// Creates a folder that only its owner can read, and those that contain it.
fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// A new file of sealed chunks. Unless it's kept, dropping it removes it.
struct Pack {
    /// `None` once closed.
    file: Option<File>,
    path: PathBuf,
    name: String,
    size: u64,
}

impl Pack {
    fn create(dir: &Path) -> io::Result<Pack> {
        let name = format!("{:032x}", rand::random::<u128>());
        let path = temp(dir, &name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        Ok(Pack { file: Some(options.open(&path)?), path, name, size: 0 })
    }

    /// Returns where it was written.
    fn add(&mut self, sealed: &[u8]) -> io::Result<u64> {
        let start = self.size;
        self.file.as_mut().ok_or(ErrorKind::BrokenPipe)?.write_all(sealed)?;
        self.size += sealed.len() as u64;
        Ok(start)
    }

    /// Makes sure that it survives a power cut.
    fn sync(&self) -> io::Result<()> {
        if let Some(file) = &self.file {
            file.sync_all()?;
        }
        #[cfg(unix)]
        if let Some(dir) = self.path.parent() {
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    }
}

impl Drop for Pack {
    fn drop(&mut self) {
        self.file = None; // closed before removing it
        if !self.name.is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// A content being received. Dropping it leaves no trace.
pub struct Upload {
    store: Arc<Store>,
    sha: String,
    hash: Sha256,
    size: u64,
    /// What hasn't been cut into chunks yet.
    waiting: Vec<u8>,
    pack: Pack,
    parts: Vec<Part>,
    new: Vec<Place>,
    /// Where in `new` each chunk is, because a content may repeat itself.
    seen: HashMap<Name, usize>,
}

impl Upload {
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        self.hash.update(data);
        self.size += data.len() as u64;
        self.waiting.extend_from_slice(data);
        if self.waiting.len() >= 2 * MAX_CHUNK {
            self.cut(MAX_CHUNK)?;
        }
        Ok(())
    }

    /// Stores chunks while there are at least `enough` bytes: with fewer than the largest
    /// chunk, where to cut could depend on what hasn't arrived yet.
    fn cut(&mut self, enough: usize) -> Result<()> {
        let data = std::mem::take(&mut self.waiting);
        let mut rest = &data[..];
        while rest.len() >= enough.max(1) {
            let seed = self.store.cipher.seed;
            let first = FastCDC::with_level_and_seed(rest, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK, Normalization::Level1, seed).next();
            let (chunk, after) = rest.split_at(first.map_or(rest.len(), |c| c.length));
            self.add(chunk)?;
            rest = after;
        }
        self.waiting.extend_from_slice(rest);
        Ok(())
    }

    fn add(&mut self, chunk: &[u8]) -> Result<()> {
        let name = self.store.cipher.name(chunk);
        if let Some(i) = self.seen.get(&name) {
            self.parts.push(Part::New(*i));
            return Ok(());
        }
        let stored = self.store.index().reuse(&name)?;
        if let Some(id) = stored {
            self.parts.push(Part::Stored(id));
            return Ok(());
        }
        let sealed = self.store.cipher.seal(&name, chunk)?;
        let start = self.pack.add(&sealed)?;
        self.seen.insert(name, self.new.len());
        self.parts.push(Part::New(self.new.len()));
        self.new.push(Place { name, pack: self.pack.name.clone(), start, stored: sealed.len(), size: chunk.len() });
        Ok(())
    }

    /// Publishes the content, only if its hash is the declared one. Returns its size.
    pub fn finish(mut self) -> Result<u64> {
        if HEXLOWER.encode(&self.hash.finalize_reset()) != self.sha {
            return Err(Error::HashMismatch);
        }
        self.cut(1)?;
        if !self.new.is_empty() {
            self.pack.sync()?;
        }
        let used = self.store.index().commit(&self.sha, self.size, &self.parts, &self.new)?;
        if used {
            let empty = Pack { file: None, path: PathBuf::new(), name: String::new(), size: 0 };
            let pack = std::mem::replace(&mut self.pack, empty);
            self.store.keep(pack);
        }
        Ok(self.size)
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        let mut index = self.store.index();
        for part in &self.parts {
            if let Part::Stored(id) = part {
                index.unpin(*id);
            }
        }
    }
}

/// A stored content, to be read from beginning to end. The cleanup respects it even if
/// it's deleted in the meantime.
pub struct Content {
    pub size: u64,
    from: Source,
}

enum Source {
    Whole(File),
    Chunks(Chunks),
}

struct Chunks {
    store: Arc<Store>,
    chunks: Vec<i64>,
    next: usize,
    data: Vec<u8>,
    at: usize,
}

impl Read for Content {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let chunks = match &mut self.from {
            Source::Whole(file) => return file.read(out),
            Source::Chunks(chunks) => chunks,
        };
        while chunks.at == chunks.data.len() {
            let Some(id) = chunks.chunks.get(chunks.next) else { return Ok(0) };
            chunks.data = chunks.store.chunk(*id).map_err(io::Error::other)?;
            chunks.next += 1;
            chunks.at = 0;
        }
        let n = out.len().min(chunks.data.len() - chunks.at);
        out[..n].copy_from_slice(&chunks.data[chunks.at..chunks.at + n]);
        chunks.at += n;
        Ok(n)
    }
}

impl Drop for Chunks {
    fn drop(&mut self) {
        let mut index = self.store.index();
        for id in &self.chunks {
            index.unpin(*id);
        }
    }
}

#[cfg(test)]
mod tests;
