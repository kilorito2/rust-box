use anyhow::{Context, anyhow, ensure};
use aws_lc_rs::aead::{Aad, NONCE_LEN, Nonce};
use aws_lc_rs::hmac;
use data_encoding::{BASE32_NOPAD, BASE64URL_NOPAD, HEXLOWER};
use serde::{Deserialize, Serialize};

use crate::chunks::aes;
use crate::{Cipher, Derive, Key, Name, mac};

/// How much of a code is kept to hide a name. 128 bits leave no room for coincidences.
const TOKEN_SIZE: usize = 16;
/// Sealed descriptions are filled up to a multiple of this, so that their size says little
/// about the length of a name.
const PADDING: usize = 128;
/// The longest path a server accepts.
const MAX_PATH: usize = 4096;

/// What only the devices know about a version of a file. The server stores it without being
/// able to read or change it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    /// The version it was written for: otherwise the server could pass off an old one as new.
    #[serde(rename = "v")]
    pub version: i64,
    #[serde(rename = "p")]
    pub path: String,
    #[serde(rename = "d", default)]
    pub is_dir: bool,
    #[serde(rename = "x", default)]
    pub deleted: bool,
    /// SHA-256 of the content, in hexadecimal. Empty for folders.
    #[serde(rename = "h", default)]
    pub hash: String,
    #[serde(rename = "s", default)]
    pub size: i64,
    /// Unix milliseconds; 0 = unknown.
    #[serde(rename = "m", default)]
    pub mtime: i64,
}

/// End-to-end encryption: it turns what a device knows into what the server gets to see.
/// Everything comes from one key, which the server never has.
pub struct Vault {
    key: Key,
    chunks: Cipher,
    paths: hmac::Key,
    contents: hmac::Key,
    entries: hmac::Key,
}

impl Vault {
    pub fn new(key: Key) -> Self {
        let derive = Derive::new(&key, "rustbox vault 1");
        let (paths, contents, entries) = (derive.key("paths"), derive.key("contents"), derive.key("entries"));
        Self { chunks: Cipher::derive(&derive), paths, contents, entries, key }
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    /// Tells the server whether two devices have the same key, without giving it away.
    pub fn check(&self) -> String {
        HEXLOWER.encode(&self.chunks.check)
    }

    pub fn cutter(&self) -> &crate::Cutter {
        &self.chunks.cutter
    }

    /// The path as the server knows it: each name is replaced by a code that depends on it
    /// and on the folders above. Names that only differ in case get the same one, because
    /// they are the same file. `None` if it's too deep for the server.
    pub fn path(&self, path: &str) -> Option<String> {
        let mut out = String::new();
        let mut code = [0; TOKEN_SIZE];
        for name in rustbox_api::key(path).split('/') {
            let full = mac(&self.paths, &[&code[..], name.as_bytes()].concat());
            code.copy_from_slice(&full[..TOKEN_SIZE]);
            if !out.is_empty() {
                out.push('/');
            }
            out += &BASE32_NOPAD.encode(&code).to_lowercase();
        }
        (out.len() <= MAX_PATH).then_some(out)
    }

    /// What the server calls a content, given its SHA-256 in hexadecimal. The hash itself
    /// would let it recognize known files.
    pub fn content(&self, hash: &str) -> String {
        if hash.is_empty() { String::new() } else { HEXLOWER.encode(&mac(&self.contents, hash.as_bytes())) }
    }

    /// `at` is the path as the server knows it: sealed like this, it's useless elsewhere.
    pub fn seal(&self, at: &str, entry: &Sealed) -> anyhow::Result<String> {
        let mut data = serde_json::to_vec(entry)?;
        data.resize(data.len().next_multiple_of(PADDING), b' ');
        let nonce: [u8; NONCE_LEN] = rand::random();
        aes(&mac(&self.entries, at.as_bytes()))?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(context(at)), &mut data)
            .map_err(|_| anyhow!("couldn't encrypt a name"))?;
        Ok(BASE64URL_NOPAD.encode(&[&nonce[..], &data].concat()))
    }

    /// Fails if it wasn't sealed with this key for that path and version.
    pub fn open(&self, at: &str, version: i64, sealed: &str) -> anyhow::Result<Sealed> {
        let data = BASE64URL_NOPAD.decode(sealed.as_bytes()).context("read a sealed name")?;
        let (nonce, body) = data.split_first_chunk::<NONCE_LEN>().context("a sealed name is incomplete")?;
        let mut body = body.to_vec();
        let data = aes(&mac(&self.entries, at.as_bytes()))?
            .open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(context(at)), &mut body)
            .map_err(|_| anyhow!("a sealed name doesn't belong to this key"))?;
        let entry: Sealed = serde_json::from_slice(data).context("read a sealed name")?;
        ensure!(entry.version == version && self.path(&entry.path).as_deref() == Some(at), "a sealed name was moved from its place");
        Ok(entry)
    }

    /// Seals a chunk to be sent, with its size in front.
    pub fn seal_chunk(&self, name: &Name, data: &[u8]) -> anyhow::Result<Vec<u8>> {
        let size = u32::try_from(data.len()).context("size of a chunk")?;
        Ok([&size.to_le_bytes()[..], &self.chunks.seal(name, data)?].concat())
    }

    pub fn open_chunk(&self, name: &Name, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
        let (size, sealed) = sealed.split_first_chunk().context("a chunk is incomplete")?;
        let size = u32::from_le_bytes(*size) as usize;
        // Checked before setting memory aside for it.
        ensure!(size <= crate::MAX_CHUNK, "a chunk is too large");
        self.chunks.open(name, sealed, size)
    }
}

fn context(at: &str) -> Vec<u8> {
    [&b"rustbox entry 1"[..], at.as_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(n: u8) -> Vault {
        Vault::new(Key::from_bytes([n; 32]))
    }

    #[test]
    fn paths() {
        let v = vault(1);
        let deep = v.path("Año/Docs/a.txt").unwrap();
        assert_eq!(deep.len(), 26 * 3 + 2);
        assert!(rustbox_api::validate_path(&deep).is_ok() && rustbox_api::key(&deep) == deep);
        assert_eq!(v.path("año/DOCS/A.TXT").unwrap(), deep, "names are case-insensitive");
        assert!(deep.starts_with(&format!("{}/", v.path("año/docs").unwrap())), "the server has to know what is inside what");
        let name = |p: &str| p.rsplit('/').next().unwrap().to_owned();
        assert_ne!(name(&v.path("x/a.txt").unwrap()), name(&v.path("y/a.txt").unwrap()), "equal names in different folders can be told");
        assert_ne!(vault(2).path("a").unwrap(), v.path("a").unwrap());
        assert!(v.path(&["a"; 151].join("/")).is_some() && v.path(&["a"; 152].join("/")).is_none());
    }

    #[test]
    fn entries() {
        let (v, at) = (vault(1), vault(1).path("Docs/Plan.txt").unwrap());
        let entry = Sealed { version: 3, path: "Docs/Plan.txt".into(), hash: "ab".into(), size: 7, mtime: -5, ..Sealed::default() };
        let sealed = v.seal(&at, &entry).unwrap();
        assert_eq!(v.open(&at, 3, &sealed).unwrap(), entry);
        assert_ne!(v.seal(&at, &entry).unwrap(), sealed);
        let longer = Sealed { path: "docs/PLAN.txt".into(), size: 1000, ..entry.clone() };
        assert_eq!(v.seal(&at, &longer).unwrap().len(), sealed.len(), "the length gives the name away");

        assert!(v.open(&at, 2, &sealed).is_err(), "it passed for another version");
        assert!(v.open(&v.path("Docs/Other.txt").unwrap(), 3, &sealed).is_err(), "it passed for another file");
        assert!(vault(2).open(&at, 3, &sealed).is_err(), "another key opened it");
        let elsewhere = v.seal(&at, &Sealed { path: "other".into(), ..entry }).unwrap();
        assert!(v.open(&at, 3, &elsewhere).is_err(), "the path inside isn't the one outside");
        for bad in ["", "AAAA", "!", &sealed[1..], &sealed[..sealed.len() - 4]] {
            assert!(v.open(&at, 3, bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn chunks_and_contents() {
        let v = vault(1);
        let name = v.cutter().name(b"hello");
        let sealed = v.seal_chunk(&name, b"hello").unwrap();
        assert_eq!(v.open_chunk(&name, &sealed).unwrap(), b"hello");
        assert!(vault(2).open_chunk(&name, &sealed).is_err() && v.open_chunk(&name, &sealed[..3]).is_err());
        assert!(v.open_chunk(&name, &[&u32::MAX.to_le_bytes()[..], &sealed[4..]].concat()).is_err());
        assert!(rustbox_api::valid_sha256(&v.content("ab")) && v.content("").is_empty());
        assert_ne!(v.content("ab"), vault(2).content("ab"));
        assert_ne!(v.check(), vault(2).check());
        // The same key used as a store's says something else.
        assert_ne!(Cipher::store(v.key()).check, v.chunks.check);
    }
}
