//! Works like Go's `os.Root`: everything is opened relative to the handle of the folder,
//! sharing it with everybody and refusing any link on the way.
//!
//! cap-std isn't used here because on Windows it works out the full path of each folder:
//! it fails in network folders, and while it works nobody can rename the subfolders.

use std::ffi::{OsStr, OsString};
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{self, ErrorKind};
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::time::SystemTime;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_INFORMATION_CLASS, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT, FILE_OPEN_REPARSE_POINT,
    FILE_RENAME_INFORMATION, FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS, FILE_SYNCHRONOUS_IO_NONALERT, FileLinkInformation,
    FileRenameInformation, FileRenameInformationEx, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED,
    HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError, STATUS_INVALID_PARAMETER, STATUS_REPARSE_POINT_ENCOUNTERED,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FULL_DIR_INFO, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileAttributeTagInfo, FileBasicInfo,
    FileDispositionInfo, FileDispositionInfoEx, FileFullDirectoryInfo, FileFullDirectoryRestartInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::{Entry, Kind, Meta, Stamp, unix_nanos};

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// Tags of links to another file or folder.
const NAME_SURROGATE: u32 = 0x2000_0000;
/// A regular file that the Windows Server deduplication service rewrote.
const TAG_DEDUP: u32 = 0x8000_0013;

pub struct Root {
    dir: File,
}

/// How to open something. `options` are those of `NtCreateFile`.
#[derive(Clone, Copy)]
struct How {
    access: u32,
    options: u32,
    create: bool,
    share: u32,
}

/// Whatever has that name, even a link.
const fn itself(access: u32) -> How {
    How { access, options: FILE_OPEN_REPARSE_POINT, create: false, share: SHARE_ALL }
}

const DIR: How = How { access: FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, options: FILE_DIRECTORY_FILE, create: false, share: SHARE_ALL };

const READ: How = How { access: FILE_GENERIC_READ, options: FILE_NON_DIRECTORY_FILE, create: false, share: SHARE_ALL };

impl Root {
    pub fn open(dir: &Path) -> io::Result<Root> {
        let dir = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir)?;
        if !dir.metadata()?.is_dir() {
            return Err(ErrorKind::NotADirectory.into());
        }
        Ok(Root { dir })
    }

    /// Opens a file for reading.
    pub fn open_file(&self, p: &str) -> io::Result<File> {
        self.at(p, READ)
    }

    /// Opens a file as long as nobody is writing to it, and keeps it that way until it's
    /// closed. It can still be moved or deleted.
    pub fn open_quiet(&self, p: &str) -> io::Result<File> {
        self.at(p, How { share: FILE_SHARE_READ | FILE_SHARE_DELETE, ..READ })
    }

    /// Creates a file that must not exist.
    pub fn create_new(&self, p: &str) -> io::Result<File> {
        self.at(
            p,
            How {
                access: FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                options: FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
                create: true,
                share: SHARE_ALL,
            },
        )
    }

    pub fn lstat(&self, p: impl AsRef<OsStr>) -> io::Result<Meta> {
        let file = self.at(p, itself(FILE_READ_ATTRIBUTES))?;
        let info = file.metadata()?;
        let tag = if info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 { 0 } else { reparse_tag(&file)? };
        Ok(Meta { kind: kind(info.file_attributes(), tag), size: info.len() as i64, mtime: unix_nanos(info.modified()?) })
    }

    /// Lists a folder; "." is the root.
    pub fn read_dir(&self, p: impl AsRef<OsStr>) -> io::Result<Vec<Entry>> {
        if p.as_ref() == "." { list(&self.dir) } else { list(&self.at(p, DIR)?) }
    }

    pub(super) fn check_dir(&self, p: &str) -> io::Result<()> {
        self.at(p, DIR).map(drop)
    }

    pub(super) fn mkdir(&self, p: &str, _private: bool) -> io::Result<()> {
        self.at(p, How { access: FILE_READ_ATTRIBUTES, options: FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT, create: true, share: SHARE_ALL }).map(drop)
    }

    /// Removes a file, a link or an empty folder, even if it's open or read-only.
    pub fn remove(&self, p: impl AsRef<OsStr>) -> io::Result<()> {
        let p = p.as_ref();
        let file = match self.at(p, itself(DELETE | FILE_READ_ATTRIBUTES)) {
            // Being allowed to delete inside the folder may be enough.
            Err(e) if is(&e, ERROR_ACCESS_DENIED) => self.at(p, itself(DELETE))?,
            opened => opened?,
        };
        let flags = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
        match set_info(&file, FileDispositionInfoEx, &FILE_DISPOSITION_INFO_EX { Flags: flags }) {
            // FAT, or an older Windows.
            Err(e) if [ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_INVALID_FUNCTION].iter().any(|&code| is(&e, code)) => self.remove_simply(p, &file),
            done => done,
        }
    }

    fn remove_simply(&self, p: &OsStr, file: &File) -> io::Result<()> {
        let info = file.metadata()?;
        if info.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 {
            let mut permissions = info.permissions();
            #[expect(clippy::permissions_set_readonly_false, reason = "on Windows it's just an attribute")]
            permissions.set_readonly(false);
            self.at(p, itself(FILE_WRITE_ATTRIBUTES | FILE_READ_ATTRIBUTES))?.set_permissions(permissions)?;
        }
        set_info(file, FileDispositionInfo, &FILE_DISPOSITION_INFO { DeleteFile: true })
    }

    /// Removes a path and everything inside, without following links.
    pub fn remove_all(&self, p: impl AsRef<OsStr>) -> io::Result<()> {
        let p = p.as_ref();
        let failed = match self.remove(p) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => e,
            Ok(()) => return Ok(()),
        };
        if self.lstat(p)?.kind != Kind::Dir {
            return Err(failed);
        }
        for entry in self.read_dir(p)? {
            let mut inside = p.to_owned();
            inside.push("/");
            inside.push(entry.name);
            self.remove_all(inside)?;
        }
        self.remove(p)
    }

    /// Renames, replacing the destination if it's a file; it works while other programs
    /// have them open, as long as they share them.
    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let file = self.at(from, itself(DELETE | SYNCHRONIZE))?;
        if self.lstat(to).is_ok_and(|m| m.kind == Kind::Dir) && !self.same(from, to)? {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let (parent, name) = self.parent(to)?;
        let flags = FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS;
        self.set_name(&file, FileRenameInformationEx, flags, parent.as_ref(), name).or_else(|_| {
            // Not every disk knows those semantics, FAT for example.
            self.set_name(&file, FileRenameInformation, FILE_RENAME_REPLACE_IF_EXISTS, parent.as_ref(), name)
        })
    }

    /// Gives a file a second name. It fails if that name exists.
    pub fn link(&self, from: &str, to: &str) -> io::Result<()> {
        let file = self.at(from, itself(FILE_WRITE_ATTRIBUTES | SYNCHRONIZE))?;
        let (parent, name) = self.parent(to)?;
        self.set_name(&file, FileLinkInformation, 0, parent.as_ref(), name)
    }

    pub fn set_mtime(&self, p: &str, t: SystemTime) -> io::Result<()> {
        self.at(p, itself(FILE_WRITE_ATTRIBUTES))?.set_times(FileTimes::new().set_accessed(t).set_modified(t))
    }

    /// Tells whether two paths are the same file or folder.
    pub fn same(&self, a: &str, b: &str) -> io::Result<bool> {
        Ok(identity(&self.at(a, itself(FILE_READ_ATTRIBUTES))?)? == identity(&self.at(b, itself(FILE_READ_ATTRIBUTES))?)?)
    }

    /// Opens the folder that contains `p` (`None` = the root). The names of renames are
    /// relative to it, because in a longer path the system would follow links.
    fn parent<'a>(&self, p: &'a str) -> io::Result<(Option<File>, &'a str)> {
        match p.rsplit_once('/') {
            Some((parent, name)) => Ok((Some(self.at(parent, DIR)?), name)),
            None => Ok((None, p)),
        }
    }

    fn at(&self, p: impl AsRef<OsStr>, how: How) -> io::Result<File> {
        let name = native(p.as_ref())?;
        match open(&self.dir, &name, how, OBJ_DONT_REPARSE) {
            Err(STATUS_INVALID_PARAMETER) => self.at_old(&name, how),
            opened => opened.map_err(error),
        }
    }

    /// For versions of Windows that don't know how to refuse links: it goes folder by
    /// folder and looks at each one once it's open.
    fn at_old(&self, name: &[u16], how: How) -> io::Result<File> {
        let mut parts = name.split(|&c| c == u16::from(b'\\')).peekable();
        let mut dir: Option<File> = None;
        while let Some(part) = parts.next() {
            let last = parts.peek().is_none();
            let step = if last { how } else { DIR };
            let refuse = step.options & FILE_OPEN_REPARSE_POINT == 0;
            let file = open(dir.as_ref().unwrap_or(&self.dir), part, How { options: step.options | FILE_OPEN_REPARSE_POINT, ..step }, 0).map_err(error)?;
            if refuse && file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(error(STATUS_REPARSE_POINT_ENCOUNTERED));
            }
            if last {
                return Ok(file);
            }
            dir = Some(file);
        }
        Err(ErrorKind::InvalidInput.into())
    }

    fn set_name(&self, file: &File, class: FILE_INFORMATION_CLASS, flags: u32, parent: Option<&File>, name: &str) -> io::Result<()> {
        let name = native(name.as_ref())?;
        let bytes = name.len() * size_of::<u16>();
        let size = (offset_of!(FILE_RENAME_INFORMATION, FileName) + bytes).max(size_of::<FILE_RENAME_INFORMATION>());
        let mut buf = vec![0u64; size.div_ceil(size_of::<u64>())];
        let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>(); // the one for links has the same shape
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: `buf` is aligned and large enough for the structure followed by the name.
        let result = unsafe {
            (*info).Anonymous.Flags = flags;
            (*info).RootDirectory = parent.unwrap_or(&self.dir).as_raw_handle();
            (*info).FileNameLength = bytes as u32;
            (&raw mut (*info).FileName).cast::<u16>().copy_from_nonoverlapping(name.as_ptr(), name.len());
            NtSetInformationFile(file.as_raw_handle(), &mut status, info.cast(), size as u32, class)
        };
        if result < 0 { Err(error(result)) } else { Ok(()) }
    }
}

/// Converts a path to the way the system writes it, only if it can't leave the folder.
fn native(p: &OsStr) -> io::Result<Vec<u16>> {
    let wide: Vec<u16> = p.encode_wide().map(|c| if c == u16::from(b'/') { u16::from(b'\\') } else { c }).collect();
    let dots = |part: &[u16]| part.len() <= 2 && part.iter().all(|&c| c == u16::from(b'.'));
    if wide.split(|&c| c == u16::from(b'\\')).any(dots) || wide.iter().any(|&c| c == 0 || c == u16::from(b':')) || wide.len() > 32_000 {
        return Err(io::Error::from_raw_os_error(ERROR_INVALID_NAME as i32));
    }
    Ok(wide)
}

fn open(dir: &File, name: &[u16], how: How, attributes: u32) -> Result<File, NTSTATUS> {
    let bytes = size_of_val(name) as u16; // `native` limits it
    let name = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: name.as_ptr().cast_mut() };
    let object = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | attributes,
        ..Default::default()
    };
    let mut handle: HANDLE = std::ptr::null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer refers to a local that outlives the call, and the handle is
    // new and has no other owner.
    unsafe {
        let result = NtCreateFile(
            &mut handle,
            how.access | SYNCHRONIZE,
            &object,
            &mut status,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            how.share,
            if how.create { FILE_CREATE } else { FILE_OPEN },
            how.options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT,
            std::ptr::null(),
            0,
        );
        if result < 0 { Err(result) } else { Ok(File::from_raw_handle(handle)) }
    }
}

fn error(status: NTSTATUS) -> io::Error {
    if status == STATUS_REPARSE_POINT_ENCOUNTERED {
        return io::Error::other("there is a link on the way");
    }
    // SAFETY: it only looks the number up in a table.
    io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)
}

fn is(e: &io::Error, code: u32) -> bool {
    e.raw_os_error() == Some(code as i32)
}

fn set_info<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS, info: &T) -> io::Result<()> {
    // SAFETY: `info` is the structure of that class and its size is the real one.
    let ok = unsafe { SetFileInformationByHandle(file.as_raw_handle(), class, (&raw const *info).cast(), size_of::<T>() as u32) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn reparse_tag(file: &File) -> io::Result<u32> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `info` is the structure of that class and its size is the real one.
    let ok = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), FileAttributeTagInfo, (&raw mut info).cast(), size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32)
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(info.ReparseTag) }
}

pub fn stamp(file: &File) -> io::Result<Stamp> {
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: `info` is the structure of that class and its size is the real one.
    let ok = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo, (&raw mut info).cast(), size_of::<FILE_BASIC_INFO>() as u32) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Stamp { size: file.metadata()?.len() as i64, mtime: info.LastWriteTime, changed: info.ChangeTime.into() })
}

/// From the time Windows uses: tenths of a microsecond since 1601.
fn from_windows(t: i64) -> i64 {
    t.saturating_sub(116_444_736_000_000_000).saturating_mul(100)
}

/// Volume and number of the file.
fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `info` is valid for writing.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow)) }
}

fn kind(attributes: u32, tag: u32) -> Kind {
    let special = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    if special && tag & NAME_SURROGATE != 0 {
        Kind::Other
    } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        Kind::Dir
    } else if special && tag != TAG_DEDUP {
        Kind::Other
    } else {
        Kind::File
    }
}

fn list(dir: &File) -> io::Result<Vec<Entry>> {
    const SIZE: usize = 64 << 10;
    let mut buf = vec![0u64; SIZE / size_of::<u64>()];
    let mut out = Vec::new();
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        // SAFETY: the buffer is aligned and its size is the real one.
        if unsafe { GetFileInformationByHandleEx(dir.as_raw_handle(), class, buf.as_mut_ptr().cast(), SIZE as u32) } == 0 {
            let e = io::Error::last_os_error();
            // Some systems answer "not found" in an empty disk.
            let empty = class == FileFullDirectoryRestartInfo && is(&e, ERROR_FILE_NOT_FOUND);
            return if empty || is(&e, ERROR_NO_MORE_FILES) { Ok(out) } else { Err(e) };
        }
        class = FileFullDirectoryInfo;
        // SAFETY: any bytes are valid, and they are the ones of `buf`.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), SIZE) };
        parse(bytes, &mut out);
    }
}

/// Reads a chain of `FILE_FULL_DIR_INFO`.
fn parse(mut bytes: &[u8], out: &mut Vec<Entry>) {
    let number = |bytes: &[u8], at: usize| bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    let long = |bytes: &[u8], at: usize| bytes.get(at..at + 8).and_then(|b| b.try_into().ok()).map(i64::from_le_bytes);
    loop {
        let Some(attributes) = number(bytes, offset_of!(FILE_FULL_DIR_INFO, FileAttributes)) else { return };
        let Some(tag) = number(bytes, offset_of!(FILE_FULL_DIR_INFO, EaSize)) else { return }; // that's what it holds in links
        let Some(length) = number(bytes, offset_of!(FILE_FULL_DIR_INFO, FileNameLength)) else { return };
        let start = offset_of!(FILE_FULL_DIR_INFO, FileName);
        let Some(name) = bytes.get(start..start + length as usize) else { return };
        let name = OsString::from_wide(&name.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>());
        if name != "." && name != ".." {
            const HIDDEN_SYSTEM: u32 = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
            let kind = kind(attributes, tag);
            let seen = long(bytes, offset_of!(FILE_FULL_DIR_INFO, EndOfFile)).zip(long(bytes, offset_of!(FILE_FULL_DIR_INFO, LastWriteTime)));
            out.push(Entry {
                name,
                kind,
                system_link: kind == Kind::Other && attributes & HIDDEN_SYSTEM == HIDDEN_SYSTEM,
                seen: seen.filter(|_| kind == Kind::File && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0).map(|(size, t)| (size, from_windows(t))),
            });
        }
        let next = number(bytes, 0).unwrap_or(0) as usize;
        match bytes.get(next..) {
            Some(rest) if next > 0 => bytes = rest,
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::root::tests::link_dir;

    /// What Windows versions without `OBJ_DONT_REPARSE` do.
    #[test]
    fn folder_by_folder() {
        let (dir, outside) = (rustbox_testutil::dir(), rustbox_testutil::dir());
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/c.txt"), "x").unwrap();
        std::fs::write(outside.join("secret.txt"), "x").unwrap();
        link_dir(&outside, &dir.join("a").join("link"));
        let root = Root::open(&dir).unwrap();
        let old = |p: &str, how| root.at_old(&native(p.as_ref()).unwrap(), how);
        let read = READ;
        assert_eq!(old("a/b/c.txt", read).unwrap().metadata().unwrap().len(), 1);
        old("a/b", DIR).unwrap();
        old("a/link", itself(FILE_READ_ATTRIBUTES)).unwrap();
        for (p, how) in [("a/link", DIR), ("a/link/secret.txt", read), ("a/link/secret.txt", itself(FILE_READ_ATTRIBUTES))] {
            assert!(old(p, how).is_err(), "{p} went through a link");
        }
        assert_eq!(old("a/x/c.txt", read).unwrap_err().kind(), ErrorKind::NotFound);
        // This version does know, so the other tests go the short way.
        assert!(open(&root.dir, &native("a/b/c.txt".as_ref()).unwrap(), read, OBJ_DONT_REPARSE).is_ok());
    }
}
