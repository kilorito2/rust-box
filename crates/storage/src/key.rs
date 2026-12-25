use std::fmt;
use std::str::FromStr;

use anyhow::{Context, anyhow, ensure};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::hmac;
use data_encoding::BASE32_NOPAD;
use sha2::{Digest, Sha256};

const PREFIX: &str = "RUSTKEY1";
const CHECK_SIZE: usize = 3;
const COMPRESSION: i32 = 3;

const PLAIN: u8 = 0;
const ZSTD: u8 = 1;

/// Names a chunk without giving away what it holds: only the key can compute it.
pub(crate) type Name = [u8; 32];

/// The secret that opens a store. Without it, what is stored can't be recovered.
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

/// Seals and opens chunks. Each use of the key gets one derived from it.
pub(crate) struct Cipher {
    names: hmac::Key,
    seals: hmac::Key,
    /// Tells whether an index belongs to this key.
    pub check: Name,
    /// Makes where contents are cut depend on the key: otherwise the sizes of the chunks
    /// would be enough to recognize a known file.
    pub seed: u64,
}

impl Cipher {
    pub fn new(key: &Key) -> Self {
        let master = hmac::Key::new(hmac::HMAC_SHA256, &key.0);
        let derive = |label: &str| mac(&master, label.as_bytes());
        let seed = derive("rustbox store 1: cuts");
        Self {
            names: hmac::Key::new(hmac::HMAC_SHA256, &derive("rustbox store 1: names")),
            seals: hmac::Key::new(hmac::HMAC_SHA256, &derive("rustbox store 1: seals")),
            check: derive("rustbox store 1: check"),
            seed: u64::from_le_bytes(std::array::from_fn(|i| seed[i])),
        }
    }

    pub fn name(&self, data: &[u8]) -> Name {
        mac(&self.names, data)
    }

    /// Compresses, if it helps, and encrypts. Each chunk has its own key, so a random
    /// nonce can't repeat in practice. It can't be a fixed one: another version of the
    /// compressor would produce different bytes for the same chunk.
    pub fn seal(&self, name: &Name, data: &[u8]) -> anyhow::Result<Vec<u8>> {
        let packed = zstd::bulk::compress(data, COMPRESSION).context("compress a chunk")?;
        let (kind, body) = if packed.len() < data.len() - data.len() / 50 { (ZSTD, &packed[..]) } else { (PLAIN, data) };
        let nonce: [u8; NONCE_LEN] = rand::random();
        let mut sealed = body.to_vec();
        let key = self.chunk_key(name)?;
        key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(context(kind, name, data.len())), &mut sealed)
            .map_err(|_| anyhow!("couldn't encrypt a chunk"))?;
        Ok([&[kind][..], &nonce, &sealed].concat())
    }

    /// Fails if a single bit changed, or if it's another chunk.
    pub fn open(&self, name: &Name, sealed: &[u8], size: usize) -> anyhow::Result<Vec<u8>> {
        let damaged = || anyhow!("a stored chunk is damaged");
        let (&kind, rest) = sealed.split_first().ok_or_else(damaged)?;
        let (nonce, body) = rest.split_first_chunk::<NONCE_LEN>().ok_or_else(damaged)?;
        let mut body = body.to_vec();
        let key = self.chunk_key(name)?;
        let data = key.open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(context(kind, name, size)), &mut body).map_err(|_| damaged())?;
        let data = match kind {
            PLAIN => data.to_vec(),
            ZSTD => zstd::bulk::decompress(data, size).context("decompress a chunk")?,
            _ => return Err(damaged()),
        };
        ensure!(data.len() == size, "a stored chunk has the wrong size");
        Ok(data)
    }

    fn chunk_key(&self, name: &Name) -> anyhow::Result<LessSafeKey> {
        let key = UnboundKey::new(&AES_256_GCM, &mac(&self.seals, name)).map_err(|_| anyhow!("couldn't prepare a key"))?;
        Ok(LessSafeKey::new(key))
    }
}

fn mac(key: &hmac::Key, data: &[u8]) -> Name {
    let tag = hmac::sign(key, data);
    std::array::from_fn(|i| tag.as_ref()[i])
}

/// What is authenticated along with a chunk: how to read it, which one it is and its size.
fn context(kind: u8, name: &Name, size: usize) -> Vec<u8> {
    [&b"rustbox chunk 1"[..], &[kind], name, &(size as u64).to_le_bytes()].concat()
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
    fn seals() {
        let (ours, other) = (Cipher::new(&Key::random()), Cipher::new(&Key::random()));
        let noise: Vec<u8> = (0..5000).map(|_| rand::random()).collect();
        for data in [&b""[..], b"hello", &[7; 100_000], &noise] {
            let name = ours.name(data);
            let sealed = ours.seal(&name, data).unwrap();
            assert_eq!(ours.open(&name, &sealed, data.len()).unwrap(), data);
            assert_ne!(ours.seal(&name, data).unwrap(), sealed, "the nonce repeats");
            assert!(other.open(&name, &sealed, data.len()).is_err(), "another key opened it");
            assert!(ours.open(&ours.name(b"another"), &sealed, data.len()).is_err(), "it passed for another chunk");
            for i in [0, 1, sealed.len() / 2, sealed.len() - 1] {
                let mut bad = sealed.clone();
                bad[i] ^= 1;
                assert!(ours.open(&name, &bad, data.len()).is_err(), "byte {i} changed and nobody noticed");
            }
            assert!(ours.open(&name, &sealed[..sealed.len() - 1], data.len()).is_err());
            assert!(ours.open(&name, &sealed, data.len() + 1).is_err());
        }
        assert!(ours.seal(&ours.name(&[7; 100_000]), &[7; 100_000]).unwrap().len() < 1000, "it wasn't compressed");
        assert_ne!(ours.name(b"hello"), other.name(b"hello"));
        assert_ne!(ours.seed, other.seed);
    }
}
