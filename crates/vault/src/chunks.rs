use anyhow::{Context, anyhow, ensure};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::hmac;
use fastcdc::v2020::{FastCDC, Normalization};

use crate::{Derive, Key, mac};

/// Sizes of the chunks. Smaller ones save more when a file changes a little; larger ones
/// compress better and are fewer to keep track of. Changing them only means that what is
/// already stored isn't recognized as repeated.
const MIN_CHUNK: usize = 256 << 10;
const AVG_CHUNK: usize = 1 << 20;
pub const MAX_CHUNK: usize = 4 << 20;

const COMPRESSION: i32 = 3;
const PLAIN: u8 = 0;
const ZSTD: u8 = 1;

/// Names a chunk without giving away what it holds: only the key can compute it.
pub type Name = [u8; 32];

/// Decides where contents are cut, and names the chunks. Both ends of a transfer have to
/// do it the same way to find out what the other one already has.
#[derive(Clone, Debug)]
pub struct Cutter {
    /// Makes where contents are cut depend on the key: otherwise the sizes of the chunks
    /// would be enough to recognize a known file.
    seed: u64,
    key: [u8; 32],
    names: hmac::Key,
}

impl Cutter {
    pub fn new(seed: u64, key: [u8; 32]) -> Self {
        Self { seed, key, names: hmac::Key::new(hmac::HMAC_SHA256, &key) }
    }

    fn derive(derive: &Derive) -> Self {
        let seed = derive.bytes("cuts");
        Self::new(u64::from_le_bytes(std::array::from_fn(|i| seed[i])), derive.bytes("names"))
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn key(&self) -> &[u8; 32] {
        &self.key
    }

    pub fn name(&self, data: &[u8]) -> Name {
        mac(&self.names, data)
    }
}

/// Cuts a content as it arrives.
pub struct Cutting {
    seed: u64,
    /// What hasn't been cut yet.
    waiting: Vec<u8>,
}

impl Cutting {
    pub fn new(cutter: &Cutter) -> Self {
        Self { seed: cutter.seed, waiting: Vec::new() }
    }

    /// How much hasn't been cut yet.
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// Takes in more data and hands over the chunks it completes.
    pub fn push<E>(&mut self, data: &[u8], each: impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
        self.waiting.extend_from_slice(data);
        if self.waiting.len() >= 2 * MAX_CHUNK { self.cut(MAX_CHUNK, each) } else { Ok(()) }
    }

    /// There is no more data: hands over the last chunks.
    pub fn finish<E>(mut self, each: impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
        self.cut(1, each)
    }

    /// Cuts while there are at least `enough` bytes: with fewer than the largest chunk,
    /// where to cut could depend on what hasn't arrived yet.
    fn cut<E>(&mut self, enough: usize, mut each: impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
        let data = std::mem::take(&mut self.waiting);
        let mut rest = &data[..];
        while rest.len() >= enough {
            let first = FastCDC::with_level_and_seed(rest, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK, Normalization::Level1, self.seed).next();
            let (chunk, after) = rest.split_at(first.map_or(rest.len(), |c| c.length));
            each(chunk)?;
            rest = after;
        }
        self.waiting.extend_from_slice(rest);
        Ok(())
    }
}

/// Seals and opens chunks.
pub struct Cipher {
    pub cutter: Cutter,
    seals: hmac::Key,
    /// Tells whether something belongs to this key, without giving it away.
    pub check: [u8; 32],
}

impl Cipher {
    /// What the server uses for what it keeps on its disk.
    pub fn store(key: &Key) -> Self {
        Self::derive(&Derive::new(key, "rustbox store 1"))
    }

    pub(crate) fn derive(derive: &Derive) -> Self {
        Self { cutter: Cutter::derive(derive), seals: derive.key("seals"), check: derive.bytes("check") }
    }

    pub fn name(&self, data: &[u8]) -> Name {
        self.cutter.name(data)
    }

    /// Compresses, if it helps, and encrypts. Each chunk has its own key, so a random
    /// nonce can't repeat in practice. It can't be a fixed one: another version of the
    /// compressor would produce different bytes for the same chunk.
    pub fn seal(&self, name: &Name, data: &[u8]) -> anyhow::Result<Vec<u8>> {
        let packed = zstd::bulk::compress(data, COMPRESSION).context("compress a chunk")?;
        if packed.len() < data.len() - data.len() / 50 { self.encrypt(name, ZSTD, &packed, data.len()) } else { self.seal_as_is(name, data) }
    }

    /// The same without compressing, for what is known not to get any smaller.
    pub fn seal_as_is(&self, name: &Name, data: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.encrypt(name, PLAIN, data, data.len())
    }

    fn encrypt(&self, name: &Name, kind: u8, body: &[u8], size: usize) -> anyhow::Result<Vec<u8>> {
        let nonce: [u8; NONCE_LEN] = rand::random();
        let key = aes(&mac(&self.seals, name))?;
        let mut sealed = Vec::with_capacity(1 + NONCE_LEN + body.len() + AES_256_GCM.tag_len());
        sealed.push(kind);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(body);
        let tag = key
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(context(kind, name, size)), &mut sealed[1 + NONCE_LEN..])
            .map_err(|_| anyhow!("couldn't encrypt a chunk"))?;
        sealed.extend_from_slice(tag.as_ref());
        Ok(sealed)
    }

    /// Fails if a single bit changed, or if it's another chunk.
    pub fn open(&self, name: &Name, sealed: &[u8], size: usize) -> anyhow::Result<Vec<u8>> {
        let damaged = || anyhow!("a stored chunk is damaged");
        let (&kind, rest) = sealed.split_first().ok_or_else(damaged)?;
        let (nonce, body) = rest.split_first_chunk::<NONCE_LEN>().ok_or_else(damaged)?;
        let mut body = body.to_vec();
        let key = aes(&mac(&self.seals, name))?;
        let data = key.open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(context(kind, name, size)), &mut body).map_err(|_| damaged())?;
        let length = data.len();
        let data = match kind {
            PLAIN => {
                body.truncate(length);
                body
            }
            ZSTD => zstd::bulk::decompress(data, size).context("decompress a chunk")?,
            _ => return Err(damaged()),
        };
        ensure!(data.len() == size, "a stored chunk has the wrong size");
        Ok(data)
    }
}

pub(crate) fn aes(key: &[u8; 32]) -> anyhow::Result<LessSafeKey> {
    Ok(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| anyhow!("couldn't prepare a key"))?))
}

/// What is authenticated along with a chunk: how to read it, which one it is and its size.
fn context(kind: u8, name: &Name, size: usize) -> Vec<u8> {
    [&b"rustbox chunk 1"[..], &[kind], name, &(size as u64).to_le_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    #[test]
    fn seals() {
        let (ours, other) = (Cipher::store(&Key::random()), Cipher::store(&Key::random()));
        let noise: Vec<u8> = (0..5000).map(|_| rand::random()).collect();
        for data in [&b""[..], b"hello", &[7; 100_000], &noise] {
            let name = ours.name(data);
            let sealed = ours.seal(&name, data).unwrap();
            assert_eq!(ours.open(&name, &sealed, data.len()).unwrap(), data);
            assert_eq!(ours.open(&name, &ours.seal_as_is(&name, data).unwrap(), data.len()).unwrap(), data);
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
        assert_ne!(ours.cutter.seed, other.cutter.seed);
    }

    /// Sealed by version 0.10.0 with the key 000102…: what is stored has to stay readable.
    #[test]
    fn opens_what_is_already_stored() {
        let cipher = Cipher::store(&Key::from_bytes(std::array::from_fn(|i| i as u8)));
        let hex = |s: &str| data_encoding::HEXLOWER.decode(s.as_bytes()).unwrap();
        assert_eq!(cipher.check[..], hex("137951e983e9d00ca2932ea32e8c72f0ce51c898e88031a4ed2fe9951e5ecf8c"));
        assert_eq!(cipher.name(b"hello")[..], hex("4bde9c76013605f65bf3065dcb74ff527ad66c3f0ff3805e3295a90a2b71f246"));
        assert_eq!(cipher.cutter.seed, 8_464_768_736_306_692_457);
        let plain = hex("00b046d8a0c896751ba712ac80665e0359616f9d4a23d4f4d5f09564c7f9a5ddc0b4");
        assert_eq!(cipher.open(&cipher.name(b"hello"), &plain, 5).unwrap(), b"hello");
        let packed = hex("01ff9c537fe7a0ee5c629fe771db5fbdc0efd789e4664c8671e0e30e9aad77f4535760cd01a112a5ec0842aae96346f2");
        assert_eq!(cipher.open(&cipher.name(&[7; 1000]), &packed, 1000).unwrap(), [7; 1000]);
    }

    /// Whatever the size of the pieces it arrives in, it's cut at the same places, and an
    /// insertion only changes the chunks around it.
    #[test]
    fn cuts() {
        let cutter = Cipher::store(&Key::from_bytes([3; 32])).cutter;
        let names = |data: &[u8], piece: usize| {
            let (mut cutting, mut names, mut whole) = (Cutting::new(&cutter), Vec::new(), Vec::new());
            let mut add = |c: &[u8]| {
                assert!(!c.is_empty() && c.len() <= MAX_CHUNK);
                names.push(cutter.name(c));
                whole.extend_from_slice(c);
                Ok::<_, Infallible>(())
            };
            for p in data.chunks(piece) {
                cutting.push(p, &mut add).unwrap();
            }
            cutting.finish(&mut add).unwrap();
            assert!(whole == data, "something is missing");
            names
        };
        let mut x = 1u32;
        let mut data: Vec<u8> = (0..20 << 20)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        let before = names(&data, 64 << 10);
        assert_eq!(names(&data, 5_000_001), before);
        assert!((5..80).contains(&before.len()), "{}", before.len());
        data.insert(10 << 20, 0);
        let after = names(&data, 1 << 20);
        assert!(after.iter().filter(|n| !before.contains(n)).count() <= 2);
        assert!(names(b"", 1).is_empty());
        assert_eq!(names(b"x", 1), [cutter.name(b"x")]);
    }
}
