//! Walks the folder.

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use rustbox_api::{META_DIR, key, validate_path};

use crate::root::{Kind, Root};

/// A file or folder seen on the disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub path: String,
    pub is_dir: bool,
    pub size: i64,
    /// Unix nanoseconds.
    pub mtime: i64,
}

impl Found {
    /// Tells whether the file was modified moments ago and may still be being written. A
    /// time in the future doesn't count, or it would never sync.
    pub fn settling(&self, now: i64, quiet: Duration) -> bool {
        let age = i128::from(now) - i128::from(self.mtime);
        age >= 0 && age < quiet.as_nanos() as i128
    }
}

/// Something that isn't synced. Without a reason there's no need to report it.
#[derive(Debug)]
pub struct Obstacle {
    pub path: String,
    pub reason: String,
}

/// The result of walking the folder, by key. `blocked` gathers what exists but couldn't
/// be read or can't be synced: it doesn't count as deleted.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub files: HashMap<String, Found>,
    pub blocked: HashMap<String, Obstacle>,
}

impl Snapshot {
    /// Tells whether the path, or a folder that contains it, is blocked.
    pub fn is_blocked(&self, key: &str) -> bool {
        !self.blocked.is_empty() && std::iter::successors(Some(key), |k| k.rsplit_once('/').map(|(dir, _)| dir)).any(|k| self.blocked.contains_key(k))
    }
}

/// Discards temporary files from editors, Office and browsers.
pub fn ignored(p: &str) -> bool {
    p.to_lowercase().split('/').any(|seg| {
        matches!(seg, "thumbs.db" | "desktop.ini" | ".ds_store")
            || seg.starts_with("~$")
            || seg.starts_with(".~")
            || seg.ends_with('~')
            || matches!(seg.rsplit_once('.'), Some((_, "tmp" | "temp" | "part" | "partial" | "crdownload" | "download" | "swp" | "swx")))
    })
}

/// Walks the folder without following links. `known` tells whether a file, by its key, had
/// that size and time the last time: then what the folder says about it is enough, and it
/// doesn't have to be opened, which takes a lot longer.
pub fn scan(root: &Root, known: &dyn Fn(&str, (i64, i64)) -> bool) -> io::Result<Snapshot> {
    let mut out = Snapshot::default();
    walk(root, ".", known, &mut out)?; // without access to the root nothing can be concluded
    Ok(out)
}

/// Doesn't trust what the folder says about its files.
#[cfg(test)]
pub fn thorough(_: &str, _: (i64, i64)) -> bool {
    false
}

fn walk(root: &Root, dir: &str, known: &dyn Fn(&str, (i64, i64)) -> bool, out: &mut Snapshot) -> io::Result<()> {
    let mut entries = root.read_dir(dir)?;
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for entry in entries {
        // Only names that aren't valid Unicode change here, and those are blocked.
        let name = entry.name.to_string_lossy();
        let path = if dir == "." { name.into_owned() } else { format!("{dir}/{name}") };
        let key = key(&path);
        if key == META_DIR || ignored(&path) {
            continue;
        }
        let found = if entry.name.to_str().is_none() {
            Err(format!("invalid path {path:?}: not UTF-8"))
        } else if let Err(e) = validate_path(&path) {
            Err(e.to_string())
        } else if let Some(other) = out.files.get(&key) {
            Err(format!("differs only in case from {}", other.path))
        } else {
            match entry.kind {
                Kind::Dir => Ok(Found { path: path.clone(), is_dir: true, ..Found::default() }),
                // "My Pictures" and company, inside Documents: Windows puts them there.
                Kind::Other if entry.system_link => Err(String::new()),
                Kind::Other => Err("it's a link or a special file, and those aren't synced".into()),
                // What the folder says about a file may be out of date. If it was just
                // deleted, the next walk confirms it.
                Kind::File => match entry.seen.filter(|seen| known(&key, *seen)) {
                    Some((size, mtime)) => Ok(Found { path: path.clone(), is_dir: false, size, mtime }),
                    None => match root.lstat(&path) {
                        Ok(m) => Ok(Found { path: path.clone(), is_dir: false, size: m.size, mtime: m.mtime }),
                        Err(e) => Err(e.to_string()),
                    },
                },
            }
        };
        match found {
            Ok(f) => {
                let is_dir = f.is_dir;
                out.files.insert(key.clone(), f);
                if is_dir && let Err(e) = walk(root, &path, known, out) {
                    out.blocked.insert(key, Obstacle { path, reason: e.to_string() });
                }
            }
            Err(reason) => {
                out.blocked.insert(key, Obstacle { path, reason });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporaries() {
        for p in ["~$report.docx", "a/~$x", "a.tmp", "b.CRDOWNLOAD", "Thumbs.db", ".~lock.x#", "folder.tmp/x.txt", "c.txt~", ".tmp", "a/.DS_Store", "x.swp"] {
            assert!(ignored(p), "{p}");
        }
        for p in ["a.txt", "tmp", "a.tmp.txt", "~x", "thumbs.db2", "part"] {
            assert!(!ignored(p), "{p}");
        }
    }

    #[test]
    fn settling() {
        let f = Found { mtime: 1_000, ..Found::default() };
        let quiet = Duration::from_nanos(100);
        assert!(f.settling(1_000, quiet) && f.settling(1_099, quiet));
        assert!(!f.settling(1_100, quiet) && !f.settling(999, quiet) && !f.settling(1_000, Duration::ZERO));
        assert!(!Found { mtime: i64::MIN, ..Found::default() }.settling(i64::MAX, quiet));
    }

    #[test]
    fn snapshot() {
        let dir = rustbox_testutil::dir();
        std::fs::create_dir_all(dir.join(".rustbox/tmp")).unwrap();
        std::fs::create_dir_all(dir.join("Docs/Año")).unwrap();
        std::fs::write(dir.join("Docs/Año/Ñ.txt"), "123").unwrap();
        std::fs::write(dir.join("Docs/x.tmp"), "").unwrap();
        let mut s = scan(&Root::open(&dir).unwrap(), &thorough).unwrap();
        let mut keys: Vec<_> = s.files.keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["docs", "docs/año", "docs/año/ñ.txt"]);
        let f = &s.files["docs/año/ñ.txt"];
        assert_eq!((f.path.as_str(), f.size, f.is_dir), ("Docs/Año/Ñ.txt", 3, false));
        assert!(!s.is_blocked("docs/año"));
        s.blocked.insert("docs".into(), Obstacle { path: "Docs".into(), reason: String::new() });
        assert!(s.is_blocked("docs/año/ñ.txt") && s.is_blocked("docs") && !s.is_blocked("docs2"));
    }

    /// The two ways of finding out about a file agree, to the last digit.
    #[test]
    fn what_the_folder_says() {
        let dir = rustbox_testutil::dir();
        for i in 0..50 {
            std::fs::write(dir.join(format!("{i}.txt")), "x".repeat(i)).unwrap();
        }
        let root = Root::open(&dir).unwrap();
        let slow = scan(&root, &thorough).unwrap().files;
        let asked = std::cell::Cell::new(0);
        let known = |key: &str, seen| {
            asked.set(asked.get() + 1);
            assert_eq!(seen, (slow[key].size, slow[key].mtime), "{key}");
            true
        };
        assert_eq!(scan(&root, &known).unwrap().files, slow);
        assert_eq!(asked.get(), if cfg!(windows) { 50 } else { 0 });
    }

    /// Names that other programs can create and Windows itself doesn't handle well.
    #[cfg(windows)]
    #[test]
    fn odd_names() {
        use std::os::windows::ffi::OsStringExt;
        let dir = rustbox_testutil::dir();
        let verbatim = dir.canonicalize().unwrap(); // starts with \\?\, which allows them
        std::fs::create_dir(verbatim.join("dot.")).unwrap();
        std::fs::write(verbatim.join("dot.").join("x.txt"), "1").unwrap();
        std::fs::write(verbatim.join("nul"), "1").unwrap();
        let broken = std::ffi::OsString::from_wide(&[0xD800, u16::from(b'x')]);
        std::fs::write(verbatim.join(&broken), "1").unwrap();
        let root = Root::open(&dir).unwrap();
        let s = scan(&root, &thorough).unwrap();
        assert!(s.files.is_empty(), "{:?}", s.files);
        assert_eq!(s.blocked.len(), 3);
        assert!(s.blocked.values().all(|o| o.reason.starts_with("invalid path")), "{:?}", s.blocked);
        root.remove_all("dot.").unwrap();
        root.remove("nul").unwrap();
        root.remove(&broken).unwrap();
    }
}
