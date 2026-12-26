use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, anyhow};
use data_encoding::HEXLOWER;
use rustbox_api::valid_sha256;
use rustbox_flush::Wal;
use rustbox_vault::{Cipher, Cutter, Cutting, Name};
use sha2::{Digest, Sha256};

use crate::index::{Index, Part, Place};
use crate::shelf::Shelf;
use crate::{Error, Key, Result};

const TEMP_PREFIX: &str = "upload-";

/// How much is read at a time.
const PIECE: usize = 1 << 20;

/// New chunks that take up to this, all together, go to the shelf.
const SMALL: usize = 1 << 20;

/// Smaller packs than that, once there are this many, are put together during the cleanup.
/// Versions before the shelf left one for each content.
const MANY_SMALL: usize = 16;

/// How many chunks are read at once.
const AT_ONCE: usize = 4;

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
    /// What makes the changes to the index survive a power cut.
    log: Wal,
    shelf: Mutex<Option<Arc<Shelf>>>,
}

impl Disk {
    /// Prepares the folder and discards uploads that were left half done.
    pub fn new(dir: &Path, key: &Key) -> Result<Disk> {
        create_dir(&dir.join("tmp"))?;
        let cipher = Cipher::store(key);
        let path = dir.join("index.db");
        let index = Index::open(&path, &cipher.check)?;
        let store = Store { dir: dir.to_owned(), cipher, index: Mutex::new(index), log: Wal::new(&path), shelf: Mutex::new(None) };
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
        let cutting = Cutting::new(&self.store.cipher.cutter);
        Ok(Upload { sha: sha.to_owned(), hash: Sha256::new(), size: 0, cutting, parts: Vec::new(), intake: Intake::new(&self.store) })
    }

    /// The same when whoever sends it can't tell its hash beforehand: [`Upload::settle`]
    /// has to be called before finishing.
    pub fn upload_unknown(&self) -> Upload {
        let cutting = Cutting::new(&self.store.cipher.cutter);
        Upload { sha: String::new(), hash: Sha256::new(), size: 0, cutting, parts: Vec::new(), intake: Intake::new(&self.store) }
    }

    /// How contents are cut here, so that others can do it the same way.
    pub fn cutter(&self) -> &Cutter {
        &self.store.cipher.cutter
    }

    /// The positions of the chunks that aren't stored.
    pub fn missing(&self, names: &[Name]) -> Result<Vec<usize>> {
        let mut missing = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let holds = self.store.index().holds(name)?;
            if !holds {
                missing.push(i);
            }
        }
        Ok(missing)
    }

    /// Starts receiving a content that comes already cut: its chunks in order, and which of
    /// them are on their way. The rest have to be here already; otherwise it fails with
    /// [`Error::Missing`]. If they are `opaque`, whoever sends them encrypted them and only
    /// they can check them.
    pub fn assemble(&self, sha: &str, list: &[(Name, bool)], opaque: bool) -> Result<Assembly> {
        check(sha)?;
        let mut intake = Intake::new(&self.store);
        let mut coming = VecDeque::new();
        let mut expected = HashSet::new();
        for (name, comes) in list {
            if *comes && expected.insert(*name) {
                coming.push_back(*name);
            } else if !expected.contains(name) && intake.known(name)?.is_none() {
                return Err(Error::Missing);
            }
        }
        let order = list.iter().map(|(name, _)| *name).collect();
        Ok(Assembly { sha: sha.to_owned(), order, hashed: 0, hash: Sha256::new(), coming, opaque, intake })
    }

    /// Some chunks, each one with its size in front, to be read from beginning to end.
    pub fn chunks(&self, names: &[Name]) -> Result<Content> {
        let mut chunks = Chunks::new(&self.store, Vec::new());
        chunks.framed = true;
        for name in names {
            let found = self.store.index().reuse(name)?;
            chunks.chunks.push(found.ok_or(Error::Missing)?.0);
        }
        Ok(Content { size: 0, from: Source::Chunks(chunks) })
    }

    pub fn open(&self, sha: &str) -> Result<Content> {
        check(sha)?;
        for _ in 0..2 {
            let found = self.store.index().read(sha)?;
            if let Some((size, chunks)) = found {
                return Ok(Content { size, from: Source::Chunks(Chunks::new(&self.store, chunks)) });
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
        let stored = self.store.index().size(sha)?;
        if stored.is_some() {
            // Whoever asks is going to count on it, and it may have been recorded just now.
            self.store.log.wait(self.store.log.last())?;
            return Ok(stored);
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
        self.store.record(|index| index.delete(sha))?;
        match fs::remove_file(self.store.whole(sha)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            r => Ok(r?),
        }
    }

    /// Converts what older versions stored, and frees the space of the chunks nobody uses.
    /// Returns how much. Two at once would get in each other's way.
    pub fn tidy(&self) -> Result<u64> {
        self.convert()?;
        self.store.clear_shelf(); // so that it can be compacted like the rest
        // The files are removed below, so this has to be safe before.
        self.store.record(Index::sweep)?;
        let mut groups: Vec<Vec<i64>> = self.store.index().wasteful()?.into_iter().map(|pack| vec![pack]).collect();
        let small = self.store.index().small(SMALL as u64)?;
        if small.len() >= MANY_SMALL {
            groups.extend(small.chunks(MANY_SMALL).map(<[i64]>::to_vec));
        }
        let mut added = 0;
        for packs in groups {
            match self.repack(&packs) {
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

    /// Copies what is still used of some packs to a new one, as it is. Returns its size.
    fn repack(&self, old: &[i64]) -> Result<u64> {
        let mut pack = Pack::create(&self.store.dir)?;
        let mut moved = Vec::new();
        for old in old {
            let chunks = self.store.index().in_pack(*old)?;
            for id in chunks {
                let place = self.store.index().place(id)?;
                let sealed = self.store.sealed(&place)?;
                let start = pack.add(&sealed)?;
                moved.push((*old, id, Place { pack: pack.name.clone(), start, ..place }));
            }
        }
        pack.sync()?;
        self.store.record(|index| index.moved(&moved))?;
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
            let mut data = vec![0; PIECE];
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

    /// Changes the index, and returns once the change is safe on the disk.
    fn record<T>(&self, change: impl FnOnce(&mut Index) -> Result<T>) -> Result<T> {
        let (out, commit) = {
            let mut index = self.index();
            let out = change(&mut index)?;
            (out, self.log.wrote())
        };
        self.log.wait(commit)?;
        Ok(out)
    }

    /// Stores small chunks together with those of other contents. Returns the pack and
    /// where they start. The pack stays as long as what is returned does.
    fn shelve(self: &Arc<Self>, data: &[u8]) -> Result<(Held, u64)> {
        let held = self.shelf()?;
        match held.shelf().add(data) {
            Ok(start) => Ok((held, start)),
            Err(e) => {
                self.clear_shelf(); // the next one starts over
                Err(e.into())
            }
        }
    }

    fn shelf(self: &Arc<Self>) -> Result<Held> {
        let mut current = self.shelf.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(full) = current.take_if(|s| s.is_full()) {
            self.release(full);
        }
        let shelf = match &*current {
            Some(shelf) => shelf.clone(),
            None => {
                let name = new_name();
                let path = self.pack(&name);
                path.parent().map_or(Ok(()), create_dir)?;
                // It's on record before it exists: that way a cut never leaves a file that
                // nobody knows about.
                self.record(|index| index.start_shelf(&name))?;
                match Shelf::create(&path, name.clone()) {
                    Ok(shelf) => current.insert(Arc::new(shelf)).clone(),
                    Err(e) => {
                        self.index().end_shelf(&name);
                        return Err(e.into());
                    }
                }
            }
        };
        Ok(Held { store: self.clone(), shelf: Some(shelf) })
    }

    fn clear_shelf(&self) {
        let shelf = self.shelf.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(shelf) = shelf {
            self.release(shelf);
        }
    }

    /// Once nobody is adding to it, the cleanup can deal with it like any other pack.
    fn release(&self, shelf: Arc<Shelf>) {
        if let Some(shelf) = Arc::into_inner(shelf) {
            self.index().end_shelf(&shelf.name);
        }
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
            self.clear_shelf(); // if that's where it was, nothing else should go there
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

/// Somebody adding to the shelf.
struct Held {
    store: Arc<Store>,
    /// `None` only while it's dropped.
    shelf: Option<Arc<Shelf>>,
}

impl Held {
    fn shelf(&self) -> &Shelf {
        self.shelf.as_ref().expect("it's there until it's dropped")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(shelf) = self.shelf.take() {
            self.store.release(shelf);
        }
    }
}

fn new_name() -> String {
    format!("{:032x}", rand::random::<u128>())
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
        let name = new_name();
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

/// New chunks on their way to the store. Dropping it leaves no trace.
struct Intake {
    store: Arc<Store>,
    /// What was sealed so far, while it's little.
    small: Vec<u8>,
    /// The file it goes to once it isn't.
    pack: Option<Pack>,
    /// Without the name of the pack, which isn't known until the end.
    new: Vec<Place>,
    /// The chunks that can be counted on and their size. A content may repeat itself.
    seen: HashMap<Name, (Part, u64)>,
}

impl Intake {
    fn new(store: &Arc<Store>) -> Intake {
        Intake { store: store.clone(), small: Vec::new(), pack: None, new: Vec::new(), seen: HashMap::new() }
    }

    /// Finds a chunk among those stored and those that just arrived.
    fn known(&mut self, name: &Name) -> Result<Option<(Part, u64)>> {
        if let Some(found) = self.seen.get(name) {
            return Ok(Some(*found));
        }
        let stored = self.store.index().reuse(name)?.map(|(id, size)| (Part::Stored(id), size));
        if let Some(found) = stored {
            self.seen.insert(*name, found);
        }
        Ok(stored)
    }

    fn add(&mut self, name: Name, chunk: &[u8], opaque: bool) -> Result<Part> {
        if let Some((part, _)) = self.known(&name)? {
            return Ok(part);
        }
        let cipher = &self.store.cipher;
        let sealed = if opaque { cipher.seal_as_is(&name, chunk) } else { cipher.seal(&name, chunk) }?;
        let start = self.write(&sealed)?;
        let part = Part::New(self.new.len());
        self.seen.insert(name, (part, chunk.len() as u64));
        self.new.push(Place { name, pack: String::new(), start, stored: sealed.len(), size: chunk.len() });
        Ok(part)
    }

    /// Returns where it was written.
    fn write(&mut self, sealed: &[u8]) -> io::Result<u64> {
        if self.pack.is_none() && self.small.len() + sealed.len() <= SMALL {
            self.small.extend_from_slice(sealed);
            return Ok((self.small.len() - sealed.len()) as u64);
        }
        let pack = match &mut self.pack {
            Some(pack) => pack,
            none => {
                let pack = none.insert(Pack::create(&self.store.dir)?);
                pack.add(&std::mem::take(&mut self.small))?;
                pack
            }
        };
        pack.add(sealed)
    }

    /// Reads back something it just received or that was stored.
    fn read(&self, part: Part) -> Result<Vec<u8>> {
        match part {
            Part::Stored(id) => self.store.chunk(id).map_err(|err| {
                tracing::warn!(%err, "a stored chunk can't be read"); // it gets marked, so it can be sent again
                Error::Missing
            }),
            Part::New(i) => {
                let place = &self.new[i];
                let sealed = match &self.pack {
                    Some(pack) => self.store.sealed(&Place { pack: pack.name.clone(), ..place.clone() })?,
                    None => self.small[place.start as usize..][..place.stored].to_vec(),
                };
                Ok(self.store.cipher.open(&place.name, &sealed, place.size)?)
            }
        }
    }

    /// Records the new chunks and, if there is one, the content they are for. Returns once
    /// everything is safe on the disk.
    fn commit(mut self, content: Option<(&str, u64, &[Part])>) -> Result<()> {
        let mut new = std::mem::take(&mut self.new);
        let mut own = self.pack.take();
        let mut held = None;
        if let Some(pack) = &own {
            pack.sync()?;
            new.iter_mut().for_each(|place| place.pack.clone_from(&pack.name));
        } else if !new.is_empty() {
            let (shelf, start) = self.store.shelve(&self.small)?;
            for place in &mut new {
                place.pack.clone_from(&shelf.shelf().name);
                place.start += start;
            }
            held = Some(shelf);
        }
        let used = self.store.record(|index| index.commit(&new, content))?;
        drop(held);
        if let Some(pack) = own.take_if(|_| used) {
            self.store.keep(pack);
        }
        Ok(())
    }
}

impl Drop for Intake {
    fn drop(&mut self) {
        let mut index = self.store.index();
        for (part, _) in self.seen.values() {
            if let Part::Stored(id) = part {
                index.unpin(*id);
            }
        }
    }
}

/// A content being received whole. Dropping it leaves no trace.
pub struct Upload {
    sha: String,
    hash: Sha256,
    size: u64,
    cutting: Cutting,
    parts: Vec<Part>,
    intake: Intake,
}

impl Upload {
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        self.hash.update(data);
        self.size += data.len() as u64;
        let (parts, intake) = (&mut self.parts, &mut self.intake);
        self.cutting.push(data, |chunk| store(parts, intake, chunk))
    }

    /// Takes what arrived as the whole content, and returns its hash.
    pub fn settle(&mut self) -> String {
        self.sha = HEXLOWER.encode(&self.hash.clone().finalize());
        self.sha.clone()
    }

    /// Publishes the content, only if its hash is the declared one. Returns its size.
    pub fn finish(self) -> Result<u64> {
        let Upload { sha, hash, size, cutting, mut parts, mut intake } = self;
        if HEXLOWER.encode(&hash.finalize()) != sha {
            return Err(Error::HashMismatch);
        }
        cutting.finish(|chunk| store(&mut parts, &mut intake, chunk))?;
        intake.commit(Some((&sha, size, &parts)))?;
        Ok(size)
    }
}

fn store(parts: &mut Vec<Part>, intake: &mut Intake, chunk: &[u8]) -> Result<()> {
    let name = intake.store.cipher.name(chunk);
    parts.push(intake.add(name, chunk, false)?);
    Ok(())
}

/// A content being received in chunks, of which only those that weren't stored arrive.
/// Dropping it leaves no trace.
pub struct Assembly {
    sha: String,
    order: Vec<Name>,
    /// How many of them went through the hash already.
    hashed: usize,
    hash: Sha256,
    coming: VecDeque<Name>,
    opaque: bool,
    intake: Intake,
}

impl Assembly {
    /// How many chunks are still on their way.
    pub fn left(&self) -> usize {
        self.coming.len()
    }

    /// Takes in the next chunk of those on their way.
    pub fn add(&mut self, chunk: &[u8]) -> Result<()> {
        let name = self.coming.pop_front().ok_or(Error::HashMismatch)?;
        if !self.opaque && self.intake.store.cipher.name(chunk) != name {
            return Err(Error::HashMismatch);
        }
        self.intake.add(name, chunk, self.opaque)?;
        // A new content gets checked as it arrives. If it has something that was already
        // here, reading that back waits until the end: it may take a while, and whoever is
        // sending would believe that nobody is receiving.
        while !self.opaque && self.order.get(self.hashed) == Some(&name) {
            self.hash.update(chunk);
            self.hashed += 1;
        }
        Ok(())
    }

    /// Publishes the content, only if its hash is the declared one, unless it's opaque.
    /// Returns its size.
    pub fn finish(mut self) -> Result<u64> {
        let (mut parts, mut size) = (Vec::with_capacity(self.order.len()), 0);
        for name in &self.order {
            let (part, length) = self.intake.known(name)?.ok_or(Error::Missing)?;
            parts.push(part);
            size += length;
        }
        if !self.opaque {
            let mut whole = true;
            // Reading and decrypting take longer than hashing, and can be done several at once.
            for some in parts[self.hashed..].chunks(2 * AT_ONCE) {
                let intake = &self.intake;
                let read: Vec<_> = thread::scope(|s| {
                    let work: Vec<_> = some.iter().map(|part| s.spawn(|| intake.read(*part))).collect();
                    work.into_iter().map(|w| w.join().unwrap_or_else(|_| Err(anyhow!("reading a chunk failed").into()))).collect()
                });
                for chunk in read {
                    match chunk {
                        Ok(chunk) => self.hash.update(chunk),
                        // It goes on: that way, all the damage is found at once.
                        Err(Error::Missing) => whole = false,
                        Err(e) => return Err(e),
                    }
                }
            }
            if !whole {
                self.salvage()?;
                return Err(Error::Missing);
            }
            if HEXLOWER.encode(&self.hash.finalize()) != self.sha {
                return Err(Error::HashMismatch);
            }
        }
        self.intake.commit(Some((&self.sha, size, &parts)))?;
        Ok(size)
    }

    /// Keeps what did arrive, so that another attempt doesn't have to send it again. If
    /// there is none, the next cleanup removes it.
    pub fn salvage(self) -> Result<()> {
        if self.intake.new.is_empty() { Ok(()) } else { self.intake.commit(None) }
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
    /// They are pinned.
    chunks: Vec<i64>,
    next: usize,
    /// Those that follow, on their way from the disk.
    ahead: VecDeque<JoinHandle<anyhow::Result<Vec<u8>>>>,
    data: Vec<u8>,
    at: usize,
    /// Each chunk goes with its size in front.
    framed: bool,
}

impl Chunks {
    fn new(store: &Arc<Store>, chunks: Vec<i64>) -> Self {
        Self { store: store.clone(), chunks, next: 0, ahead: VecDeque::new(), data: Vec::new(), at: 0, framed: false }
    }

    /// The next chunk. In a long content, it also starts reading the ones after it.
    fn read(&mut self) -> Option<anyhow::Result<Vec<u8>>> {
        while self.chunks.len() > 2 && self.ahead.len() < AT_ONCE {
            let Some(&id) = self.chunks.get(self.next) else { break };
            let store = self.store.clone();
            let Ok(job) = thread::Builder::new().spawn(move || store.chunk(id)) else { break };
            self.ahead.push_back(job);
            self.next += 1;
        }
        if let Some(job) = self.ahead.pop_front() {
            return Some(job.join().unwrap_or_else(|_| Err(anyhow!("reading a chunk failed"))));
        }
        let id = *self.chunks.get(self.next)?;
        self.next += 1;
        Some(self.store.chunk(id))
    }
}

impl Content {
    /// The chunks of the content, in order. `None` if it isn't cut, because an older
    /// version stored it.
    pub fn names(&self) -> Result<Option<Vec<Name>>> {
        let Source::Chunks(chunks) = &self.from else { return Ok(None) };
        let index = chunks.store.index();
        Ok(Some(chunks.chunks.iter().map(|id| index.name(*id)).collect::<Result<_>>()?))
    }

    /// Turns it into `head` followed by its chunks, each one only once and with its size in
    /// front, or by nothing if `chunks` is false.
    pub fn framed(mut self, head: Vec<u8>, chunks: bool) -> Content {
        if let Source::Chunks(c) = &mut self.from {
            let (mut seen, mut index) = (HashSet::new(), c.store.index());
            c.chunks.retain(|id| {
                let keep = chunks && seen.insert(*id);
                if !keep {
                    index.unpin(*id);
                }
                keep
            });
            drop(index);
            (c.data, c.framed) = (head, true);
        }
        self
    }
}

impl Read for Content {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let chunks = match &mut self.from {
            Source::Whole(file) => return file.read(out),
            Source::Chunks(chunks) => chunks,
        };
        while chunks.at == chunks.data.len() {
            let Some(chunk) = chunks.read() else { return Ok(0) };
            let chunk = chunk.map_err(io::Error::other)?;
            chunks.data = if chunks.framed { [&(chunk.len() as u32).to_le_bytes()[..], &chunk].concat() } else { chunk };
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
