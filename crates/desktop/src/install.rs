use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, process, thread};

use anyhow::{Context, anyhow};
use windows::Win32::UI::Shell::{FOLDERID_Programs, FOLDERID_UserProgramFiles, KF_FLAG_DEFAULT, KF_FLAG_DONT_VERIFY, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
use windows::core::GUID;
use windows_registry::{CURRENT_USER, Key};

use crate::com::{take_path, write_shortcut};
use crate::os::{Startup, missing, plain};
use crate::{APP_NAME, DISPLAY_NAME};

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustBox";
const EXE_NAME: &str = "RustBox.exe";

/// Copies the program to the user's programs folder and registers it in Windows. It
/// doesn't need administrator rights.
pub struct Installer<'a> {
    /// `%LOCALAPPDATA%\Programs\RustBox`.
    pub dir: PathBuf,
    /// Start menu shortcut.
    pub shortcut: PathBuf,
    /// [`CURRENT_USER`], except in tests.
    pub root: &'a Key,
    /// Temporary folder, where the program ends up when it uninstalls itself.
    pub temp: PathBuf,
    pub version: String,
}

impl Installer<'static> {
    /// Uses the user's normal folders.
    pub fn new(version: &str) -> anyhow::Result<Self> {
        let programs = known_folder(&FOLDERID_UserProgramFiles, KF_FLAG_DONT_VERIFY)?;
        let menu = known_folder(&FOLDERID_Programs, KF_FLAG_DEFAULT)?;
        let shortcut = menu.join(format!("{DISPLAY_NAME}.lnk"));
        Ok(Installer { dir: programs.join(APP_NAME), shortcut, root: CURRENT_USER, temp: env::temp_dir(), version: version.into() })
    }
}

fn known_folder(id: &GUID, flags: KNOWN_FOLDER_FLAG) -> anyhow::Result<PathBuf> {
    // SAFETY: Windows hands over the text it returns.
    unsafe { Ok(take_path(SHGetKnownFolderPath(id, flags, None).map_err(plain)?)) }
}

impl Installer<'_> {
    /// The path of the installed program.
    pub fn exe(&self) -> PathBuf {
        self.dir.join(EXE_NAME)
    }

    /// The automatic start of the installed program.
    pub fn startup(&self) -> Startup<'_> {
        Startup { root: self.root, exe: self.exe() }
    }

    /// Tells whether a program is installed and whether it's identical to `exe`.
    pub fn compare(&self, exe: &Path) -> anyhow::Result<(bool, bool)> {
        match fs::metadata(self.exe()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((false, false)),
            _ => Ok((true, same_content(&self.exe(), exe)?)),
        }
    }

    /// Installs `exe`, or updates the one there is. The installed program has to be
    /// closed. `autostart` only counts the first time: when updating, it respects what
    /// the person chose. `progress` hears how much was copied, from 0 to 1.
    pub fn install(&self, exe: &Path, autostart: bool, progress: &dyn Fn(f64)) -> anyhow::Result<()> {
        let (installed, _) = self.compare(exe)?;
        fs::create_dir_all(&self.dir).with_context(|| format!("create {}", self.dir.display()))?;
        self.remove_leftovers();
        self.replace(exe, progress).context("copy the program")?;
        write_shortcut(&self.shortcut, &self.exe(), "Your files, the same on all your devices")?;
        if !installed && autostart {
            self.startup().set(true).context("turn on the automatic start")?;
        }
        self.register()
    }

    /// Swaps the executable without ever leaving one half written.
    fn replace(&self, exe: &Path, progress: &dyn Fn(f64)) -> anyhow::Result<()> {
        let next = self.dir.join(format!("{EXE_NAME}.new"));
        let done = copy(exe, &next, progress).and_then(|()| {
            // The previous program may take a moment to release its file.
            let mut tries = 0;
            while let Err(e) = fs::rename(&next, self.exe()) {
                if tries == 50 {
                    return Err(e).with_context(|| format!("replace {}", self.exe().display()));
                }
                tries += 1;
                thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        });
        if done.is_err() {
            let _ = fs::remove_file(&next);
        }
        done
    }

    /// Adds the program to "Installed apps".
    fn register(&self) -> anyhow::Result<()> {
        let (exe, dir) = (self.exe(), self.dir.display().to_string());
        let size = fs::metadata(&exe).map_or(0, |m| (m.len() / 1024) as u32);
        let write = || {
            let key = self.root.create(UNINSTALL_KEY)?;
            key.set_string("DisplayName", DISPLAY_NAME)?;
            key.set_string("DisplayVersion", &self.version)?;
            key.set_string("Publisher", DISPLAY_NAME)?;
            key.set_string("DisplayIcon", exe.display().to_string())?;
            key.set_string("InstallLocation", dir)?;
            key.set_string("UninstallString", format!("\"{}\" -uninstall", exe.display()))?;
            key.set_string("QuietUninstallString", format!("\"{}\" -uninstall -quiet", exe.display()))?;
            key.set_u32("EstimatedSize", size)?;
            key.set_u32("NoModify", 1)?;
            key.set_u32("NoRepair", 1)
        };
        write().map_err(plain).context("add it to the installed apps")
    }

    /// Removes the program. It doesn't touch the synced files or the configuration. If
    /// the installed program itself (`current`) runs it, its file moves to the temporary
    /// folder.
    pub fn uninstall(&self, current: &Path) -> anyhow::Result<()> {
        // It goes on after each failure, to leave as little as possible.
        let mut failed = Vec::new();
        failed.extend(self.startup().set(false).err());
        failed.extend(self.root.remove_tree(UNINSTALL_KEY).err().filter(|e| !missing(e)).map(plain));
        failed.extend(remove(&self.shortcut).err());
        let exe = self.exe();
        if same_path(current, &exe) {
            // An executable can't be deleted while it runs, but it can be moved: the folder
            // goes away right now, and reinstalling immediately is safe. No other process is
            // left behind deleting it later, because that is what viruses do.
            self.remove_leftovers();
            // The temporary folder may be on another disk.
            let moved = fs::rename(&exe, self.leftover(&process::id().to_string())).or_else(|_| fs::rename(&exe, self.old()));
            failed.extend(moved.err().map(|e| anyhow::Error::new(e).context(format!("move {}", exe.display()))));
        } else {
            failed.extend(remove(&exe).err());
        }
        let _ = fs::remove_dir(&self.dir); // only if it ended up empty
        if failed.is_empty() { Ok(()) } else { Err(anyhow!(failed.iter().map(|e| format!("{e:#}")).collect::<Vec<_>>().join("\n"))) }
    }

    fn leftover(&self, id: &str) -> PathBuf {
        self.temp.join(format!("{APP_NAME}-uninstalled-{id}.exe"))
    }

    fn old(&self) -> PathBuf {
        self.dir.join(format!("{EXE_NAME}.old"))
    }

    fn leftovers(&self) -> Vec<PathBuf> {
        let ours = |name: &str| name.starts_with(&format!("{APP_NAME}-uninstalled-")) && name.ends_with(".exe");
        fs::read_dir(&self.temp).into_iter().flatten().flatten().filter(|e| e.file_name().to_str().is_some_and(ours)).map(|e| e.path()).collect()
    }

    /// Deletes what earlier uninstalls left behind. Anything still in use waits for the
    /// next time.
    fn remove_leftovers(&self) {
        for file in self.leftovers().into_iter().chain([self.old()]) {
            let _ = fs::remove_file(file);
        }
    }
}

/// Tells whether two paths are the same file, as Windows sees them.
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Deletes a file that may be gone already.
fn remove(file: &Path) -> anyhow::Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).with_context(|| format!("delete {}", file.display())),
        _ => Ok(()),
    }
}

fn open(file: &Path) -> anyhow::Result<File> {
    File::open(file).with_context(|| format!("open {}", file.display()))
}

fn same_content(a: &Path, b: &Path) -> anyhow::Result<bool> {
    let (mut a, mut b) = (open(a)?, open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        match b.read_exact(&mut y[..n]) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            r => r?,
        }
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// Copies a file and makes sure it's on the disk.
fn copy(from: &Path, to: &Path, progress: &dyn Fn(f64)) -> anyhow::Result<()> {
    let mut src = open(from)?;
    let total = src.metadata()?.len();
    let mut dst = File::create(to).with_context(|| format!("create {}", to.display()))?;
    let (mut piece, mut done) = (vec![0; 1 << 16], 0);
    loop {
        let n = src.read(&mut piece).with_context(|| format!("read {}", from.display()))?;
        if n == 0 {
            break;
        }
        dst.write_all(&piece[..n]).with_context(|| format!("write {}", to.display()))?;
        done += n as u64;
        progress(done as f64 / total.max(done) as f64);
    }
    dst.sync_all().with_context(|| format!("write {}", to.display()))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use rustbox_testutil::TestDir;
    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::System::Registry::{HKEY, KEY_ALL_ACCESS, RegLoadAppKeyW};
    use windows::core::HSTRING;

    use super::*;

    /// Opens a test registry stored in a file: tests don't touch the user's.
    fn private_registry(dir: &Path) -> Key {
        let mut key = HKEY::default();
        // SAFETY: `key` outlives the call, and the handle it receives is ours.
        unsafe {
            let r = RegLoadAppKeyW(&HSTRING::from(dir.join("registry.dat").as_path()), &mut key, KEY_ALL_ACCESS.0, 0, None);
            assert_eq!(r, WIN32_ERROR(0), "test registry");
            Key::from_raw(key.0)
        }
    }

    fn installer<'a>(dir: &TestDir, programs: &str, root: &'a Key) -> Installer<'a> {
        Installer { dir: dir.join(programs).join("RustBox"), shortcut: dir.join("Rust Box.lnk"), root, temp: dir.to_path_buf(), version: "1.0".into() }
    }

    #[test]
    fn install_update_uninstall() {
        let dir = rustbox_testutil::dir();
        let root = private_registry(&dir);
        let app = installer(&dir, "Programs", &root);
        let exe = dir.join("download.exe");
        let quiet = |_| {};

        fs::write(&exe, "one").unwrap();
        assert_eq!(app.compare(&exe).unwrap(), (false, false));
        assert!(!app.startup().enabled().unwrap());
        let copied = std::cell::Cell::new(0.0);
        app.install(&exe, true, &|p| copied.set(p)).unwrap();
        assert_eq!(copied.get(), 1.0);
        assert_eq!(app.compare(&exe).unwrap(), (true, true));
        assert!(app.startup().enabled().unwrap());
        assert!(fs::metadata(&app.shortcut).unwrap().len() > 0, "shortcut");
        let command = root.open(UNINSTALL_KEY).unwrap().get_string("UninstallString").unwrap();
        assert_eq!(command, format!("\"{}\" -uninstall", app.exe().display()));

        // Updating respects that the automatic start was turned off.
        app.startup().set(false).unwrap();
        app.startup().set(false).unwrap(); // twice is fine
        fs::write(&exe, "two").unwrap();
        assert_eq!(app.compare(&exe).unwrap(), (true, false));
        app.install(&exe, true, &quiet).unwrap();
        assert_eq!(app.compare(&exe).unwrap(), (true, true));
        assert!(!app.startup().enabled().unwrap());

        let mine = app.dir.join("something of theirs.txt");
        fs::write(&mine, "").unwrap();
        app.uninstall(&exe).unwrap();
        assert_eq!(app.compare(&exe).unwrap(), (false, false));
        assert!(!app.shortcut.exists(), "the shortcut was left behind");
        assert!(root.open(UNINSTALL_KEY).is_err(), "it's still among the installed apps");
        assert!(mine.exists(), "deleted a file that wasn't its own");
        app.uninstall(&exe).expect("uninstall twice");
    }

    #[test]
    fn a_failed_copy_leaves_nothing_behind() {
        let dir = rustbox_testutil::dir();
        let root = private_registry(&dir);
        let app = installer(&dir, "Programs", &root);
        let e = app.install(&dir.join("missing.exe"), true, &|_| {}).unwrap_err();
        assert!(format!("{e:#}").starts_with("copy the program: open "), "{e:#}");
        assert_eq!(fs::read_dir(&app.dir).unwrap().count(), 0);
        assert!(!app.startup().enabled().unwrap());
    }

    /// Tests nothing: it's the open program used by the next test.
    #[test]
    fn hold() {
        if env::var_os("RUSTBOX_OPEN").is_some() {
            thread::sleep(Duration::from_secs(6));
        }
    }

    /// The final message keeps the program open for as long as the person takes to close
    /// it: the folder has to go away anyway, and what was left in the temporary one is
    /// deleted by the next installation.
    #[test]
    fn uninstall_while_open() {
        let dir = rustbox_testutil::dir();
        let root = private_registry(&dir);
        let mut app = installer(&dir, "With spaces and ñ", &root);
        let exe = dir.join("download.exe");
        let install = |app: &Installer| app.install(&exe, true, &|_| {}).unwrap();
        fs::write(&exe, "x").unwrap();
        install(&app);
        fs::copy(env::current_exe().unwrap(), app.exe()).unwrap();
        let mut open = Command::new(app.exe()).args(["--exact", "install::tests::hold"]).env("RUSTBOX_OPEN", "1").spawn().unwrap();
        thread::sleep(Duration::from_millis(500));
        app.uninstall(&app.exe()).unwrap();
        assert!(!app.dir.exists(), "the program folder wasn't deleted");
        assert_eq!(app.leftovers().len(), 1);
        install(&app); // with the previous one still open
        assert_eq!(app.leftovers().len(), 1);
        assert!(open.try_wait().unwrap().is_none(), "the helper closed too soon");
        open.wait().unwrap();
        install(&app);
        assert_eq!(app.leftovers().len(), 0);

        // With the temporary folder on another disk it can't be moved there.
        app.temp = dir.join("does not exist");
        app.uninstall(&app.exe()).unwrap();
        assert!(!app.compare(&exe).unwrap().0, "still installed");
        install(&app);
        assert!(!app.old().exists());
    }
}
