use std::backtrace::Backtrace;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};

use crate::lock;

const MAX_LOG: u64 = 5 << 20;

/// Inside the configuration folder.
pub const LOGS_DIR: &str = "logs";

/// Options for a file that only this person can read.
pub fn private() -> OpenOptions {
    #[allow(unused_mut)]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Creates a folder that only this person can read.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)
}

/// Writes the log to `home/logs` and splits it at 5 MB: it never takes more than two
/// files. Clones share it.
#[derive(Clone)]
pub struct LogFile(Arc<Mutex<Inner>>);

struct Inner {
    path: PathBuf,
    /// `None` if it couldn't be opened again: it's retried on the next write.
    file: Option<File>,
    size: u64,
}

impl LogFile {
    /// Opens this device's log. From then on, panics are also written to `crashes.log`:
    /// with no console they would be lost.
    pub fn open(home: &Path) -> io::Result<LogFile> {
        let dir = home.join(LOGS_DIR);
        private_dir(&dir)?;
        keep_crashes(dir.join("crashes.log"));
        let mut inner = Inner { path: dir.join("rust-box.log"), file: None, size: 0 };
        inner.open()?;
        Ok(LogFile(Arc::new(Mutex::new(inner))))
    }
}

impl Inner {
    fn open(&mut self) -> io::Result<&mut File> {
        let file = private().create(true).append(true).open(&self.path)?;
        self.size = file.metadata()?.len();
        Ok(self.file.insert(file))
    }

    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.size > MAX_LOG {
            self.file = None; // closed before renaming it
            let mut previous = self.path.clone().into_os_string();
            previous.push(".previous");
            let _ = fs::rename(&self.path, previous); // if it can't, it goes on in the same one
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => self.open()?,
        };
        let n = file.write(data)?;
        self.size += n as u64;
        Ok(n)
    }
}

impl Write for LogFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        lock(&self.0).write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(()) // nothing is kept in memory
    }
}

/// Where panics go; the last log opened wins.
static CRASHES: Mutex<Option<PathBuf>> = Mutex::new(None);

fn keep_crashes(file: PathBuf) {
    static HOOK: Once = Once::new();
    *lock(&CRASHES) = Some(file);
    HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            // Failing here changes nothing: a panic inside a panic would end the program.
            let _ = write_crash(info);
            previous(info);
        }));
    });
}

/// Goes straight to its own file, without the log: the panic may come from there.
fn write_crash(info: &PanicHookInfo) -> io::Result<()> {
    let path = lock(&CRASHES).clone().ok_or(io::ErrorKind::NotFound)?; // nothing panics while holding it
    let place = info.location().map(ToString::to_string).unwrap_or_default();
    let text = format!("{} panic at {place}: {}\n{}\n", time::OffsetDateTime::now_utc(), panic_text(info.payload()), Backtrace::force_capture());
    private().create(true).append(true).open(path)?.write_all(text.as_bytes())
}

/// The message of a panic.
pub fn panic_text(payload: &(dyn std::any::Any + Send)) -> &str {
    let text = payload.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("no message")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// There is a single `crashes.log` per process.
    static ALONE: Mutex<()> = Mutex::new(());

    #[test]
    fn splits_at_5_mb() {
        let _alone = lock(&ALONE);
        let dir = rustbox_testutil::dir();
        let mut log = LogFile::open(&dir).unwrap();
        let (now, previous) = (dir.join("logs/rust-box.log"), dir.join("logs/rust-box.log.previous"));
        log.write_all(b"first\n").unwrap();
        log.clone().write_all(b"second\n").unwrap();
        assert_eq!(fs::read_to_string(&now).unwrap(), "first\nsecond\n");
        drop(log);

        let mut log = LogFile::open(&dir).unwrap(); // goes on where it was
        for round in 0..3 {
            let long = "x".repeat(MAX_LOG as usize) + "last of this one\n";
            log.write_all(long.as_bytes()).unwrap(); // a message is never split between files
            log.write_all(format!("new {round}\n").as_bytes()).unwrap();
            assert!(fs::read_to_string(&previous).unwrap().ends_with("last of this one\n"));
            assert_eq!(fs::read_to_string(&now).unwrap(), format!("new {round}\n"));
        }
        assert_eq!(fs::read_dir(dir.join("logs")).unwrap().filter(|f| f.as_ref().unwrap().file_name() != "crashes.log").count(), 2);
    }

    #[test]
    fn keeps_crashes() {
        let _alone = lock(&ALONE);
        let dir = rustbox_testutil::dir();
        let _log = LogFile::open(&dir).unwrap();
        assert!(std::thread::spawn(|| panic!("test of {}", "crashes")).join().is_err());
        let text = fs::read_to_string(dir.join("logs/crashes.log")).unwrap();
        assert!(text.contains("test of crashes") && text.contains("log.rs:"), "{text}");
    }

    /// Two parts of the program may fail at the same time.
    #[test]
    fn keeps_simultaneous_crashes() {
        let _alone = lock(&ALONE);
        let dir = rustbox_testutil::dir();
        let _log = LogFile::open(&dir).unwrap();
        let start = std::sync::Barrier::new(16);
        let crash = &|i: usize| {
            start.wait();
            if i < 16 {
                panic!("crash number {i}.");
            }
        };
        std::thread::scope(|s| {
            let all: Vec<_> = (0..16).map(|i| s.spawn(move || crash(i))).collect();
            assert!(all.into_iter().all(|t| t.join().is_err()));
        });
        let text = fs::read_to_string(dir.join("logs/crashes.log")).unwrap();
        assert!((0..16).all(|i| text.contains(&format!("crash number {i}."))), "{text}");
    }
}
