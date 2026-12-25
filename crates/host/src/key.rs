use std::path::Path;
use std::{fs, io};

use anyhow::{Context, bail};
use data_encoding::BASE64;
use rustbox_storage::Key;

use crate::identity::save;

const FILE: &str = "store.key";
/// The key as it is. The only protection is that nobody else can read the file.
const PLAIN: &str = "plain:";
/// The key encrypted by Windows for this account on this computer.
const DPAPI: &str = "dpapi:";

/// The store can't be opened with what there is on this computer: for example, because
/// Windows was reinstalled or the folder comes from another computer.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("the stored history is encrypted and this computer can't open it: its recovery key is needed")]
pub struct NeedsRecovery;

/// Reads the key of the store, or creates it the first time. With something stored
/// already, a new key would be useless.
pub(crate) fn load(dir: &Path) -> anyhow::Result<Key> {
    match fs::read_to_string(dir.join(FILE)) {
        Ok(text) => Ok(decode(text.trim()).inspect_err(|err| tracing::error!(%err, "couldn't read the key of the store")).map_err(|_| NeedsRecovery)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !dir.join("blobs").join("index.db").exists() => {
            let key = Key::random();
            store(dir, &key)?;
            Ok(key)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(NeedsRecovery.into()),
        Err(e) => Err(e).context("read the key of the store"),
    }
}

pub(crate) fn store(dir: &Path, key: &Key) -> anyhow::Result<()> {
    let text = encode(key)?;
    if decode(&text)? != *key {
        bail!("the key of the store couldn't be protected"); // better to know now
    }
    save(&dir.join(FILE), text.as_bytes()).context("save the key of the store")
}

fn encode(key: &Key) -> anyhow::Result<String> {
    #[cfg(windows)]
    return Ok(format!("{DPAPI}{}", BASE64.encode(&dpapi::protect(key.bytes()).context("protect the key with Windows")?)));
    #[cfg(not(windows))]
    Ok(format!("{PLAIN}{}", BASE64.encode(key.bytes())))
}

fn decode(text: &str) -> anyhow::Result<Key> {
    let raw = if let Some(data) = text.strip_prefix(PLAIN) {
        BASE64.decode(data.as_bytes())?
    } else if let Some(data) = text.strip_prefix(DPAPI) {
        unprotect(&BASE64.decode(data.as_bytes())?)?
    } else {
        bail!("the file isn't a key");
    };
    Ok(Key::from_bytes(raw.try_into().ok().context("the key has the wrong size")?))
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    Ok(dpapi::unprotect(data)?)
}

#[cfg(not(windows))]
fn unprotect(_: &[u8]) -> anyhow::Result<Vec<u8>> {
    bail!("only the Windows account that protected the key can read it")
}

#[cfg(windows)]
mod dpapi {
    use std::io;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};

    pub fn protect(data: &[u8]) -> io::Result<Vec<u8>> {
        // SAFETY: both blobs outlive the call, and the rest of the pointers may be null.
        run(data, |input, output| unsafe { CryptProtectData(input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, output) })
    }

    pub fn unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
        // SAFETY: as above.
        run(data, |input, output| unsafe { CryptUnprotectData(input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, output) })
    }

    fn run(data: &[u8], call: impl FnOnce(&CRYPT_INTEGER_BLOB, &mut CRYPT_INTEGER_BLOB) -> i32) -> io::Result<Vec<u8>> {
        let size = u32::try_from(data.len()).map_err(io::Error::other)?;
        let input = CRYPT_INTEGER_BLOB { cbData: size, pbData: data.as_ptr().cast_mut() }; // it's only read
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        if call(&input, &mut output) == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success Windows leaves there that many bytes, which are ours to free.
        unsafe {
            let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Ok(result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_created_once_and_never_replaced() {
        let dir = rustbox_testutil::dir();
        let key = load(&dir).unwrap();
        assert_eq!(load(&dir).unwrap(), key);
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert_eq!(text.starts_with(DPAPI), cfg!(windows));
        assert!(!cfg!(windows) || !text.contains(&BASE64.encode(key.bytes())));

        for bad in ["", "plain:", "plain:AAAA", "dpapi:AAAA", &text[..text.len() / 2]] {
            fs::write(dir.join(FILE), bad).unwrap();
            assert!(load(&dir).unwrap_err().is::<NeedsRecovery>(), "{bad:?}");
            assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), bad);
        }

        fs::remove_file(dir.join(FILE)).unwrap();
        fs::create_dir_all(dir.join("blobs")).unwrap();
        fs::write(dir.join("blobs").join("index.db"), "").unwrap();
        assert!(load(&dir).unwrap_err().is::<NeedsRecovery>());
        store(&dir, &key).unwrap();
        assert_eq!(load(&dir).unwrap(), key);
    }
}
