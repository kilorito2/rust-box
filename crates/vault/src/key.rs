use std::fmt;
use std::str::FromStr;

use anyhow::{Context, bail};
use data_encoding::{BASE32_NOPAD, BASE64};
use sha2::{Digest, Sha256};

const PREFIX: &str = "RUSTKEY1";
const CHECK_SIZE: usize = 3;

/// How a key is saved as it is. The only protection is that nobody else can read the file.
const PLAIN: &str = "plain:";
/// How a key is saved when Windows encrypts it for this account on this computer.
const DPAPI: &str = "dpapi:";

/// The secret that opens a store or a vault. Without it, what is in there can't be
/// recovered.
#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; 32]);

/// The recovery key is incomplete or was copied wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("that recovery key isn't valid: copy all of it, exactly as it was shown")]
pub struct BadKey;

impl Key {
    pub fn random() -> Self {
        Self(rand::random())
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The key as people write it down, in groups of four.
    pub fn recovery_text(&self) -> String {
        let sum = Sha256::digest(self.0);
        let text = BASE32_NOPAD.encode(&[&self.0[..], &sum[..CHECK_SIZE]].concat());
        let groups: Vec<_> = text.as_bytes().chunks(4).map(String::from_utf8_lossy).collect();
        format!("{PREFIX}-{}", groups.join("-"))
    }

    /// The key as it's saved on this computer: where possible, only this account can read
    /// it back with [`Key::unprotect`].
    pub fn protect(&self) -> anyhow::Result<String> {
        #[cfg(windows)]
        let text = format!("{DPAPI}{}", BASE64.encode(&dpapi::protect(&self.0).context("protect the key with Windows")?));
        #[cfg(not(windows))]
        let text = format!("{PLAIN}{}", BASE64.encode(&self.0));
        if Key::unprotect(&text)? != *self {
            bail!("the key couldn't be protected"); // better to know now
        }
        Ok(text)
    }

    pub fn unprotect(text: &str) -> anyhow::Result<Key> {
        let raw = if let Some(data) = text.strip_prefix(PLAIN) {
            BASE64.decode(data.as_bytes())?
        } else if let Some(data) = text.strip_prefix(DPAPI) {
            unprotect(&BASE64.decode(data.as_bytes())?)?
        } else {
            bail!("that isn't a saved key");
        };
        Ok(Key(raw.try_into().ok().context("the key has the wrong size")?))
    }
}

/// The key stays out of the logs.
impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

/// Tolerates spaces, dashes and lowercase.
impl FromStr for Key {
    type Err = BadKey;

    fn from_str(s: &str) -> Result<Self, BadKey> {
        let s: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect::<String>().to_uppercase();
        let raw = BASE32_NOPAD.decode(s.strip_prefix(PREFIX).ok_or(BadKey)?.as_bytes()).map_err(|_| BadKey)?;
        let (key, check) = raw.split_at_checked(32).ok_or(BadKey)?;
        if Sha256::digest(key)[..CHECK_SIZE] != *check {
            return Err(BadKey);
        }
        Ok(Self(key.try_into().map_err(|_| BadKey)?))
    }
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
    fn recovery_text() {
        let key = Key::random();
        let text = key.recovery_text();
        for s in [text.clone(), text.to_lowercase(), text.replace('-', " "), format!(" {text}\n")] {
            assert_eq!(s.parse(), Ok(key.clone()), "{s:?}");
        }
        let last = if text.ends_with('A') { "B" } else { "A" };
        for s in ["", "RUSTKEY1", &text[1..], &text[..text.len() - 1], &format!("{}{last}", &text[..text.len() - 1]), &format!("{text}AAAA")] {
            assert_eq!(s.parse::<Key>(), Err(BadKey), "should have rejected {s:?}");
        }
        assert!(!format!("{key:?}").contains(&text[9..13]));
    }

    #[test]
    fn saved() {
        let key = Key::random();
        let text = key.protect().unwrap();
        assert_eq!(Key::unprotect(&text).unwrap(), key);
        assert_eq!(text.starts_with(DPAPI), cfg!(windows));
        assert!(!cfg!(windows) || !text.contains(&BASE64.encode(key.bytes())));
        for bad in ["", "plain:", "plain:AAAA", "dpapi:AAAA", &text[..text.len() / 2]] {
            assert!(Key::unprotect(bad).is_err(), "{bad:?}");
        }
    }
}
