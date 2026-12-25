//! On top of cap-std: every operation starts at the folder's descriptor.

use std::ffi::OsStr;
use std::fs::{File, FileTimes};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::SystemTime;

use cap_std::ambient_authority;
use cap_std::fs::{Dir, DirBuilder, DirBuilderExt, FileType, MetadataExt, OpenOptions, OpenOptionsExt};

use super::{Entry, Kind, Meta, Stamp, unix_nanos};

pub struct Root {
    dir: Dir,
}

impl Root {
    pub fn open(dir: &Path) -> io::Result<Root> {
        Ok(Root { dir: Dir::open_ambient_dir(dir, ambient_authority())? })
    }

    /// Opens a file for reading.
    pub fn open_file(&self, p: &str) -> io::Result<File> {
        self.dir.open(p).map(cap_std::fs::File::into_std)
    }

    /// Opens a file as long as nobody is writing to it, where that can be known.
    pub fn open_quiet(&self, p: &str) -> io::Result<File> {
        self.open_file(p)
    }

    /// Creates a file that must not exist.
    pub fn create_new(&self, p: &str) -> io::Result<File> {
        self.dir.open_with(p, OpenOptions::new().write(true).create_new(true).mode(0o644)).map(cap_std::fs::File::into_std)
    }

    pub fn lstat(&self, p: impl AsRef<OsStr>) -> io::Result<Meta> {
        let info = self.dir.symlink_metadata(p.as_ref())?;
        Ok(Meta { kind: kind(info.file_type()), size: info.len() as i64, mtime: unix_nanos(info.modified()?.into_std()) })
    }

    /// Lists a folder; "." is the root.
    pub fn read_dir(&self, p: impl AsRef<OsStr>) -> io::Result<Vec<Entry>> {
        let entry = |e: io::Result<cap_std::fs::DirEntry>| {
            e.and_then(|e| Ok(Entry { name: e.file_name(), kind: kind(e.file_type()?), system_link: false, seen: None }))
        };
        self.dir.read_dir(p.as_ref())?.map(entry).collect()
    }

    pub(super) fn check_dir(&self, p: &str) -> io::Result<()> {
        if self.dir.metadata(p)?.is_dir() { Ok(()) } else { Err(ErrorKind::NotADirectory.into()) }
    }

    pub(super) fn mkdir(&self, p: &str, private: bool) -> io::Result<()> {
        self.dir.create_dir_with(p, DirBuilder::new().mode(if private { 0o700 } else { 0o755 }))
    }

    /// Removes a file, a link or an empty folder.
    pub fn remove(&self, p: impl AsRef<OsStr>) -> io::Result<()> {
        let p = p.as_ref();
        let Err(file) = self.dir.remove_file(p) else { return Ok(()) };
        self.dir.remove_dir(p).map_err(|dir| if dir.kind() == ErrorKind::NotADirectory { file } else { dir })
    }

    /// Removes a path and everything inside, without following links.
    pub fn remove_all(&self, p: impl AsRef<OsStr>) -> io::Result<()> {
        let p = p.as_ref();
        let result = match self.dir.symlink_metadata(p) {
            Ok(m) if m.is_dir() => self.dir.remove_dir_all(p),
            Ok(_) => self.dir.remove_file(p),
            Err(e) => Err(e),
        };
        result.or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) })
    }

    /// Renames, replacing the destination if it's a file.
    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        // The system would replace an empty folder.
        if self.lstat(to).is_ok_and(|m| m.kind == Kind::Dir) && !self.same(from, to)? {
            return Err(ErrorKind::AlreadyExists.into());
        }
        self.dir.rename(from, &self.dir, to)
    }

    /// Gives a file a second name. It fails if that name exists.
    pub fn link(&self, from: &str, to: &str) -> io::Result<()> {
        self.dir.hard_link(from, &self.dir, to)
    }

    pub fn set_mtime(&self, p: &str, t: SystemTime) -> io::Result<()> {
        self.open_file(p)?.set_times(FileTimes::new().set_accessed(t).set_modified(t))
    }

    /// Tells whether two paths are the same file or folder.
    pub fn same(&self, a: &str, b: &str) -> io::Result<bool> {
        let (a, b) = (self.dir.symlink_metadata(a)?, self.dir.symlink_metadata(b)?);
        Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
    }
}

pub fn stamp(file: &File) -> io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let info = file.metadata()?;
    let changed = i128::from(info.ctime()) * 1_000_000_000 + i128::from(info.ctime_nsec());
    Ok(Stamp { size: info.len() as i64, mtime: unix_nanos(info.modified()?), changed })
}

fn kind(t: FileType) -> Kind {
    match (t.is_file(), t.is_dir()) {
        (true, _) => Kind::File,
        (_, true) => Kind::Dir,
        _ => Kind::Other,
    }
}
