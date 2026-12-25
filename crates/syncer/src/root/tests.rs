use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use super::*;

fn names(root: &Root, p: &str) -> Vec<String> {
    let mut names: Vec<_> = root.read_dir(p).unwrap().into_iter().map(|e| e.name.into_string().unwrap()).collect();
    names.sort();
    names
}

/// Creates a link to a folder without needing administrator rights.
pub fn link_dir(target: &Path, link: &Path) {
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap().status.success());
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn basics() {
    let dir = rustbox_testutil::dir();
    let root = Root::open(&dir).unwrap();
    root.mkdir_all("a/ñ/c", false).unwrap();
    root.mkdir_all("a/ñ/c", false).unwrap();
    root.create_new("a/ñ/x.txt").unwrap().write_all(b"hello").unwrap();
    assert_eq!(root.create_new("a/ñ/x.txt").unwrap_err().kind(), ErrorKind::AlreadyExists);
    let mut text = String::new();
    root.open_file("a/ñ/x.txt").unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "hello");
    assert_eq!(names(&root, "a/ñ"), ["c", "x.txt"]);
    assert_eq!(names(&root, "."), ["a"]);
    let meta = root.lstat("a/ñ/x.txt").unwrap();
    assert_eq!((meta.kind, meta.size), (Kind::File, 5));
    assert_eq!(root.lstat("a").unwrap().kind, Kind::Dir);

    let when = from_unix_millis(1_246_616_430_123).unwrap();
    root.set_mtime("a/ñ/x.txt", when).unwrap();
    assert_eq!(root.lstat("a/ñ/x.txt").unwrap().mtime, 1_246_616_430_123_000_000);
    assert_eq!(fs::metadata(dir.join("a/ñ/x.txt")).unwrap().modified().unwrap(), when);

    root.link("a/ñ/x.txt", "a/y.txt").unwrap();
    assert_eq!(root.link("a/ñ/x.txt", "a/y.txt").unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert!(root.same("a/ñ/x.txt", "a/y.txt").unwrap() && !root.same("a/ñ", "a/y.txt").unwrap());
    root.rename("a/y.txt", "z.txt").unwrap();
    root.create_new("other.txt").unwrap();
    root.rename("z.txt", "other.txt").unwrap(); // replaces it
    assert_eq!(names(&root, "."), ["a", "other.txt"]);

    // A folder is never replaced, not even an empty one.
    root.mkdir_all("empty", false).unwrap();
    assert_eq!(root.rename("a", "empty").unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert_eq!(root.rename("other.txt", "empty").unwrap_err().kind(), ErrorKind::AlreadyExists);

    assert!(root.remove("a").is_err(), "it isn't empty");
    root.remove("empty").unwrap();
    assert_eq!(root.remove("empty").unwrap_err().kind(), ErrorKind::NotFound);
    root.remove_all("a").unwrap();
    root.remove_all("a").unwrap();
    assert_eq!(names(&root, "."), ["other.txt"]);
    assert!(root.lstat("other.txt/x").is_err());
    assert!(root.mkdir_all("other.txt/x", false).is_err());
}

#[test]
fn never_leaves_the_folder() {
    let (dir, outside) = (rustbox_testutil::dir(), rustbox_testutil::dir());
    fs::write(outside.join("secret.txt"), "s").unwrap();
    fs::write(dir.join("mine.txt"), "m").unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    link_dir(&outside, &dir.join("link"));
    let root = Root::open(&dir).unwrap();
    assert_eq!(root.lstat("link").unwrap().kind, Kind::Other);
    for p in ["link/secret.txt", "../x", "sub/../../x", "/x", "", ".."] {
        assert!(root.open_file(p).is_err(), "opened {p:?}");
        assert!(root.create_new(p).is_err(), "created {p:?}");
        assert!(root.mkdir_all(&format!("{p}/new"), false).is_err() || p.is_empty(), "created a folder in {p:?}");
        assert!(root.rename("mine.txt", p).is_err(), "renamed to {p:?}");
        assert!(root.link("mine.txt", p).is_err(), "linked to {p:?}");
        assert!(root.remove(p).is_err(), "removed {p:?}");
    }
    for p in ["link/new.txt", "link/a/b"] {
        assert!(root.create_new(p).is_err() && root.mkdir_all(p, false).is_err());
        assert!(root.rename("mine.txt", p).is_err() && root.link("mine.txt", p).is_err());
    }
    assert!(root.read_dir("link").is_err());
    root.remove_all("link").unwrap(); // the link, not what's there
    assert!(fs::symlink_metadata(dir.join("link")).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"s");
}

#[test]
fn renaming_only_the_case() {
    let dir = rustbox_testutil::dir();
    let root = Root::open(&dir).unwrap();
    root.mkdir_all("Photos", false).unwrap();
    root.create_new("Photos/a.jpg").unwrap();
    root.rename("Photos/a.jpg", "Photos/A.jpg").unwrap();
    root.rename("Photos", "PHOTOS").unwrap();
    assert_eq!(names(&root, "."), ["PHOTOS"]);
    assert_eq!(names(&root, "PHOTOS"), ["A.jpg"]);
}

#[test]
fn long_paths() {
    let dir = rustbox_testutil::dir();
    let root = Root::open(&dir).unwrap();
    let deep = vec!["ñ".repeat(100); 6].join("/");
    root.mkdir_all(&deep, false).unwrap();
    let file = format!("{deep}/x.txt");
    root.create_new(&file).unwrap().write_all(b"1").unwrap();
    root.rename(&file, &format!("{deep}/y.txt")).unwrap();
    assert_eq!(names(&root, &deep), ["y.txt"]);
    root.remove_all("ñ".repeat(100)).unwrap();
    assert!(names(&root, ".").is_empty());
}

#[test]
fn many_entries() {
    let dir = rustbox_testutil::dir();
    let root = Root::open(&dir).unwrap();
    for i in 0..1500 {
        fs::write(dir.join(format!("{i:04} {}", "x".repeat(60))), "").unwrap(); // more than fit in one buffer
    }
    let names = names(&root, ".");
    assert_eq!(names.len(), 1500);
    assert!(names.iter().enumerate().all(|(i, n)| n.starts_with(&format!("{i:04} "))));
}

#[test]
fn times() {
    assert_eq!(unix_nanos(from_unix_millis(-1500).unwrap()), -1_500_000_000);
    assert_eq!(unix_nanos(from_unix_millis(1500).unwrap()), 1_500_000_000);
    let _ = from_unix_millis(i64::MAX); // it must not panic
}

/// Other programs can go on using what this one opens, and the other way around.
#[cfg(windows)]
#[test]
fn bothers_nobody() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = rustbox_testutil::dir();
    let root = Root::open(&dir).unwrap();
    fs::create_dir_all(dir.join("d/e")).unwrap();
    fs::write(dir.join("d/a.txt"), "1").unwrap();
    fs::write(dir.join("d/b.txt"), "2").unwrap();

    // This program reads: another one renames, replaces and deletes.
    let reading = root.open_file("d/a.txt").unwrap();
    fs::rename(dir.join("d/a.txt"), dir.join("d/a2.txt")).unwrap();
    fs::write(dir.join("d/a2.txt"), "3").unwrap();
    fs::remove_file(dir.join("d/a2.txt")).unwrap();
    drop(reading);

    // Another one reads, sharing: this one renames over it and deletes.
    let all = 7;
    let reader = fs::OpenOptions::new().read(true).share_mode(all).open(dir.join("d/b.txt")).unwrap();
    root.rename("d/b.txt", "d/c.txt").unwrap();
    root.create_new("d/new.txt").unwrap();
    root.rename("d/new.txt", "d/c.txt").unwrap();
    root.remove("d/c.txt").unwrap();
    assert_eq!(names(&root, "d"), ["e"]);
    drop(reader);

    // Without sharing it's an error that can be told apart.
    fs::write(dir.join("x.txt"), "1").unwrap();
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(dir.join("x.txt")).unwrap();
    for e in [root.open_file("x.txt").unwrap_err(), root.rename("x.txt", "y.txt").unwrap_err()] {
        assert!(crate::os::in_use(&e), "{e}");
    }
    assert_eq!(root.lstat("x.txt").unwrap().size, 1);
    drop(lock);

    // Read-only files can be moved, dated and deleted.
    let mut permissions = fs::metadata(dir.join("x.txt")).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(dir.join("x.txt"), permissions).unwrap();
    root.rename("x.txt", "d/ro.txt").unwrap();
    root.set_mtime("d/ro.txt", from_unix_millis(1000).unwrap()).unwrap();
    root.remove("d/ro.txt").unwrap();
    assert_eq!(names(&root, "d"), ["e"]);
}

/// In a network folder Windows gives other kinds of paths. The share is this computer's
/// own, and only administrators have it.
#[cfg(windows)]
#[test]
fn network_folder() {
    let dir = rustbox_testutil::dir();
    let path = dir.canonicalize().unwrap().to_string_lossy().replace(r"\\?\", "").replacen(":", "$", 1);
    let share = std::path::PathBuf::from(format!(r"\\localhost\{path}"));
    if fs::metadata(&share).is_err() {
        eprintln!("skipped: this user can't open {}", share.display());
        return;
    }
    let root = Root::open(&share).unwrap();
    root.mkdir_all("a/b", false).unwrap();
    root.create_new("a/x.txt").unwrap().write_all(b"1").unwrap();
    root.set_mtime("a/x.txt", from_unix_millis(1_246_616_430_123).unwrap()).unwrap();
    root.link("a/x.txt", "a/b/y.txt").unwrap();
    root.remove("a/x.txt").unwrap();
    root.rename("a/b/y.txt", "a/z.txt").unwrap();
    assert_eq!(names(&root, "a"), ["b", "z.txt"]);
    assert_eq!(root.lstat("a/z.txt").unwrap().mtime, 1_246_616_430_123_000_000);
    root.remove_all("a").unwrap();
    assert!(names(&root, ".").is_empty());
}
