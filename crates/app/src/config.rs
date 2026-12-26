use std::path::{Component, Path, PathBuf};
use std::{env, fs, io};

use anyhow::{Context, anyhow, bail};
use rustbox_link::Paired;
use rustbox_vault::Key;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::log::private;

/// What this device does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Not set up yet.
    #[default]
    #[serde(rename = "")]
    Unset,
    /// Stores everyone's files and also syncs.
    Host,
    /// Syncs with another device.
    Member,
}

/// What is kept between runs. It is read through [`decode`], which lowercases the names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub role: Role,
    /// Synced folder.
    pub dir: String,
    /// The folder has never been opened yet.
    pub fresh: bool,
    pub paused: bool,
    /// How long deletions and versions are kept; 0 = forever.
    #[serde(rename(serialize = "keepDays", deserialize = "keepdays"))]
    pub keep_days: i64,
    /// Sends anything without asking, even if it deletes or changes a large part.
    #[serde(rename(serialize = "neverHold", deserialize = "neverhold"), skip_serializing_if = "is_default")]
    pub never_hold: bool,
    /// Folders that aren't kept on this device.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skip: Vec<String>,
    pub link: Paired,
    /// The key of the files, if they are encrypted end to end, as [`Key::protect`] leaves it.
    #[serde(rename(serialize = "vaultKey", deserialize = "vaultkey"), skip_serializing_if = "String::is_empty")]
    pub vault_key: String,

    // Only when it stores the files.
    #[serde(rename(serialize = "dataDir", deserialize = "datadir"), skip_serializing_if = "String::is_empty")]
    pub data_dir: String,
    #[serde(skip_serializing_if = "is_default")]
    pub port: u16,
    /// Accepts other devices.
    #[serde(skip_serializing_if = "is_default")]
    pub lan: bool,
    /// The person said they wrote down the recovery key.
    #[serde(rename(serialize = "keySaved", deserialize = "keysaved"), skip_serializing_if = "is_default")]
    pub key_saved: bool,
    /// Extra address for the codes.
    #[serde(rename(serialize = "publicHost", deserialize = "publichost"), skip_serializing_if = "String::is_empty")]
    pub public_host: String,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl Config {
    pub fn load(file: &Path) -> anyhow::Result<Config> {
        let data = match fs::read(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
            data => data.with_context(|| format!("couldn't read {}", file.display()))?,
        };
        serde_json::from_slice(&data).and_then(decode).map_err(|e| anyhow!("the configuration {} is damaged: {e}", file.display()))
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        write_file(file, &serde_json::to_vec_pretty(self)?)
    }

    /// The key of the files, if they are encrypted end to end. It fails if this account can
    /// no longer read it.
    pub fn vault(&self) -> anyhow::Result<Option<Key>> {
        if self.vault_key.is_empty() { Ok(None) } else { Key::unprotect(&self.vault_key).map(Some) }
    }

    /// The days as the server and the client want them: anything below 1 is forever.
    pub fn days(&self) -> u32 {
        u32::try_from(self.keep_days.max(0)).unwrap_or(u32::MAX)
    }
}

/// Reads an object the way Go does: names in any case, and `null` is the same as nothing.
pub fn decode<T: DeserializeOwned>(value: Value) -> serde_json::Result<T> {
    fn tidy(value: Value) -> Value {
        match value {
            Value::Object(fields) => {
                fields.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.to_lowercase(), tidy(v))).collect::<serde_json::Map<_, _>>().into()
            }
            other => other,
        }
    }
    match value {
        Value::Null => serde_json::from_value(Value::Object(Default::default())),
        Value::Object(_) => serde_json::from_value(tidy(value)),
        _ => Err(serde_json::Error::custom("an object was expected")),
    }
}

/// Replaces the file in one go: a power cut doesn't leave it half written.
pub fn write_file(file: &Path, data: &[u8]) -> io::Result<()> {
    let mut temp = file.as_os_str().to_owned();
    temp.push(".tmp");
    let mut f = private().create(true).truncate(true).write(true).open(&temp)?;
    io::Write::write_all(&mut f, data)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&temp, file)
}

fn variable(name: &str) -> Option<PathBuf> {
    env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn user_home() -> Option<PathBuf> {
    variable(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

/// Where the configuration is stored.
pub fn default_home() -> anyhow::Result<PathBuf> {
    let base = if cfg!(windows) {
        variable("LocalAppData").context("%LocalAppData% is not defined")? // the data belongs to this device
    } else if cfg!(target_os = "macos") {
        user_home().context("$HOME is not defined")?.join("Library/Application Support")
    } else if let Some(dir) = variable("XDG_CONFIG_HOME") {
        if !dir.is_absolute() {
            bail!("path in $XDG_CONFIG_HOME is relative");
        }
        dir
    } else {
        user_home().context("neither $XDG_CONFIG_HOME nor $HOME are defined")?.join(".config")
    };
    Ok(base.join("RustBox"))
}

/// Suggests a name for this device.
pub fn device_name() -> String {
    name_from(&gethostname::gethostname().to_string_lossy())
}

fn name_from(host: &str) -> String {
    let mut name = String::new();
    for c in host.chars() {
        if c.is_alphanumeric() || matches!(c, '_' | '-') {
            name.push(c);
        } else if !name.ends_with('\0') {
            name.push('\0'); // a run of anything else becomes a single dash
        }
    }
    let name: String = name.replace('\0', "-").trim_matches(['-', '_']).chars().take(40).collect();
    let name = name.trim_end_matches('-');
    if rustbox_api::valid_client_name(name) { name.to_owned() } else { "My device".to_owned() }
}

/// The folder the wizard proposes.
pub fn suggest_dir() -> String {
    user_home().map(|home| home.join("Rust Box").to_string_lossy().into_owned()).unwrap_or_default()
}

/// Validates a folder chosen by the person and returns it cleaned. `avoid` lists folders
/// that can't contain it or be inside it. It blocks.
pub fn check_folder(dir: &str, avoid: &[&Path]) -> anyhow::Result<PathBuf> {
    let dir = Path::new(dir.trim().trim_matches('"'));
    if !dir.is_absolute() {
        bail!(r"type the full path of the folder, for example C:\Users\anna\Rust Box");
    }
    let dir = clean(dir);
    let shown = dir.display();
    if dir.parent().is_none() {
        bail!("choose a folder, not a whole disk");
    }
    let system = ["SystemRoot", "ProgramFiles", "LOCALAPPDATA", "APPDATA"].into_iter().filter_map(variable);
    if user_home().into_iter().chain(system).any(|sys| inside(&sys, &dir)) {
        bail!("{shown} holds files from the system or from other programs: choose or create a smaller folder");
    }
    if variable("SystemRoot").is_some_and(|windows| inside(&dir, &windows)) {
        bail!("{shown} is a Windows folder: choose another one");
    }
    for other in avoid.iter().filter(|a| !a.as_os_str().is_empty()) {
        if inside(other, &dir) || inside(&dir, other) {
            bail!("{shown} can't be inside {}, or the other way around", other.display());
        }
    }
    if fs::metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        bail!("{shown} is a file, not a folder");
    }
    Ok(dir)
}

/// Resolves "." and ".." by looking only at the text, not at the disk.
pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop(); // above the root there is only the root
            }
            part => out.push(part),
        }
    }
    out
}

/// Tells whether `path` is `dir` or is within it.
fn inside(path: &Path, dir: &Path) -> bool {
    fold(path).starts_with(fold(dir))
}

/// On Windows, upper and lower case are the same folder.
fn fold(path: &Path) -> PathBuf {
    let path = clean(path);
    if cfg!(windows) { rustbox_api::key(&path.to_string_lossy()).into() } else { path }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders() {
        let home = user_home().unwrap();
        let ok = home.join("Test cloud");
        assert_eq!(check_folder(&format!("\"{}\" ", ok.display()), &[]).unwrap(), ok);
        let disk: PathBuf = home.components().take(if cfg!(windows) { 2 } else { 1 }).collect();
        for bad in [Path::new(""), Path::new("Cloud"), &home, home.parent().unwrap(), &disk] {
            assert!(check_folder(&bad.to_string_lossy(), &[]).is_err(), "accepted {bad:?}");
        }
        assert!(check_folder(&ok.join("data").to_string_lossy(), &[&ok]).is_err(), "accepted the data folder inside the synced one");
    }

    #[test]
    fn folder_details() {
        let home = user_home().unwrap();
        let ok = home.join("Test cloud");
        let fails = |dir: PathBuf, avoid: &[&Path]| check_folder(&dir.to_string_lossy(), avoid).unwrap_err().to_string();
        assert_eq!(check_folder(&home.join("x/./y/../../Test cloud/").to_string_lossy(), &[]).unwrap(), ok);
        assert!(fails(ok.join(".."), &[]).contains("smaller folder"), "a \"..\" hid the person's folder");
        assert!(fails(ok.clone(), &[&ok.join("data")]).contains("the other way around"));
        assert!(check_folder(&home.join("Test cloud 2").to_string_lossy(), &[&ok]).is_ok(), "a similar name isn't inside");
        assert!(check_folder(&ok.to_string_lossy(), &[Path::new("")]).is_ok(), "nothing to avoid");
        let dir = rustbox_testutil::dir();
        fs::write(dir.join("file"), "x").unwrap();
        assert!(fails(dir.join("file"), &[]).contains("is a file"));
        if cfg!(windows) {
            assert!(fails(PathBuf::from(ok.to_string_lossy().to_uppercase()), &[&ok]).contains("the other way around"));
            assert!(fails(variable("SystemRoot").unwrap().join("Temp"), &[]).contains("Windows folder"));
            for relative in [r"C:x", r"\x"] {
                assert!(fails(relative.into(), &[]).contains("full path"), "{relative}");
            }
            for whole in [r"C:\", r"C:\x\..", r"C:\..\..", r"\\server\share"] {
                assert!(fails(whole.into(), &[]).contains("whole disk"), "{whole}");
            }
        }
    }

    #[test]
    fn go_files_open() {
        let dir = rustbox_testutil::dir();
        let file = dir.join("config.json");
        let load = |text: &str| {
            fs::write(&file, text).unwrap();
            Config::load(&file)
        };
        // As Go leaves it after disconnecting.
        let empty = r#"{"role":"","dir":"","fresh":false,"paused":false,"keepDays":0,"link":{"name":"","token":"","hosts":null,"fingerprint":""}}"#;
        assert_eq!(load(empty).unwrap(), Config::default());
        let host = load(
            r#"{"role":"host","dir":"C:\\a \u0026 b","fresh":true,"paused":true,"keepDays":30,"later":{"x":null},"skip":["Photos/2019"],
            "link":{"name":"Home PC","token":"t","hosts":null,"fingerprint":"ff"},"dataDir":"D:\\data","port":47600,"lan":true,"publicHost":"a:1"}"#,
        );
        let link = Paired { name: "Home PC".into(), token: "t".into(), hosts: vec![], fingerprint: "ff".into(), vault: None };
        let want = Config {
            role: Role::Host,
            dir: r"C:\a & b".into(),
            fresh: true,
            paused: true,
            keep_days: 30,
            never_hold: false,
            skip: vec!["Photos/2019".into()],
            link,
            vault_key: String::new(),
            data_dir: r"D:\data".into(),
            port: 47600,
            lan: true,
            key_saved: false,
            public_host: "a:1".into(),
        };
        assert_eq!(host.unwrap(), want);
        assert_eq!(load("{}").unwrap(), Config::default());
        assert_eq!(load(r#"{"Role":"member","KEEPDAYS":7}"#).unwrap(), Config { role: Role::Member, keep_days: 7, ..Default::default() });
        for bad in ["", "{broken", "[]", "{} x", r#"{"port":"x"}"#, r#"{"role":"other"}"#] {
            assert!(load(bad).unwrap_err().to_string().contains("is damaged"), "{bad:?}");
        }

        want.save(&file).unwrap();
        assert_eq!(Config::load(&file).unwrap(), want);
        assert!(!dir.join("config.json.tmp").exists());
        fs::remove_file(&file).unwrap();
        assert_eq!(Config::load(&file).unwrap(), Config::default());
    }

    /// The exact names Go looks for, and the fields it leaves out.
    #[test]
    fn written_names() {
        let names = |c: &Config| serde_json::to_value(c).unwrap().as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(" ");
        assert_eq!(names(&Config::default()), "dir fresh keepDays link paused role");
        let full = Config { data_dir: "d".into(), port: 1, lan: true, public_host: "a:1".into(), ..Default::default() };
        assert_eq!(names(&full), "dataDir dir fresh keepDays lan link paused port publicHost role");
    }

    #[test]
    fn the_key_of_the_files() {
        let dir = rustbox_testutil::dir();
        let file = dir.join("config.json");
        let key = Key::random();
        assert_eq!(Config::default().vault().unwrap(), None);
        let config = Config { role: Role::Member, vault_key: key.protect().unwrap(), ..Default::default() };
        config.save(&file).unwrap();
        let read = Config::load(&file).unwrap();
        assert_eq!((&read, read.vault().unwrap()), (&config, Some(key)));
        assert!(Config { vault_key: "dpapi:AAAA".into(), ..Default::default() }.vault().is_err());
    }

    #[test]
    fn days() {
        for (kept, days) in [(-5, 0), (0, 0), (30, 30), (i64::MAX, u32::MAX)] {
            assert_eq!(Config { keep_days: kept, ..Default::default() }.days(), days);
        }
    }

    #[test]
    fn names() {
        let long = format!("{}-x", "a".repeat(39));
        for (host, want) in
            [("Home-PC_2", "Home-PC_2"), ("josé's  laptop.local", "josé-s-laptop-local"), ("-_x_-", "x"), ("", "My device"), ("...", "My device")]
        {
            assert_eq!(name_from(host), want);
        }
        assert_eq!(name_from(&long), "a".repeat(39));
        assert!(rustbox_api::valid_client_name(&device_name()));
    }
}
