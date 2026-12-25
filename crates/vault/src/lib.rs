//! Keys, and what is done with them: cutting contents into chunks, encrypting those, and
//! hiding from the server the names of the files. The store of the server and the devices
//! share it.

mod chunks;
mod entries;
mod key;

pub use chunks::{Cipher, Cutter, Cutting, MAX_CHUNK, Name};
pub use entries::{Sealed, Vault};
pub use key::{BadKey, Key};

use aws_lc_rs::hmac;

fn mac(key: &hmac::Key, data: &[u8]) -> [u8; 32] {
    let tag = hmac::sign(key, data);
    std::array::from_fn(|i| tag.as_ref()[i])
}

/// Each use of a key gets one derived from it.
struct Derive<'a> {
    master: hmac::Key,
    /// Tells apart what is derived for each purpose.
    purpose: &'a str,
}

impl<'a> Derive<'a> {
    fn new(key: &Key, purpose: &'a str) -> Self {
        Self { master: hmac::Key::new(hmac::HMAC_SHA256, key.bytes()), purpose }
    }

    fn bytes(&self, label: &str) -> [u8; 32] {
        mac(&self.master, format!("{}: {label}", self.purpose).as_bytes())
    }

    fn key(&self, label: &str) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.bytes(label))
    }
}
