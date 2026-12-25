//! Creates test folders inside the project's `sandbox`, so tests never write outside
//! the repository.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::{fs, ops, process, thread};

/// A new folder inside `sandbox/tests` that is deleted when it's dropped. Declare it
/// before whatever uses it, so that is dropped first.
pub struct TestDir(PathBuf);

/// Creates a test folder.
pub fn dir() -> TestDir {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("the repository").join("sandbox").join("tests");
    let dir = base.join(format!("t-{}-{}", process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&dir); // left by an earlier process that was killed
    fs::create_dir_all(&dir).expect("create the test folder");
    TestDir(dir)
}

impl ops::Deref for TestDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let mut last = None;
        for _ in 0..40 {
            // antivirus software may hold on to files for a moment
            match fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(e) => last = Some(e),
            }
            thread::sleep(Duration::from_millis(50));
        }
        if !thread::panicking() {
            panic!("couldn't clean up {}: {}", self.0.display(), last.expect("an error"));
        }
    }
}
