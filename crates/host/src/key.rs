use std::path::Path;
use std::{fs, io};

use anyhow::Context;
use rustbox_storage::Key;

use crate::identity::save;

const FILE: &str = "store.key";

/// The store can't be opened with what there is on this computer: for example, because
/// Windows was reinstalled or the folder comes from another computer.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("the stored history is encrypted and this computer can't open it: its recovery key is needed")]
pub struct NeedsRecovery;

/// Reads the key of the store, or creates it the first time. With something stored
/// already, a new key would be useless.
pub(crate) fn load(dir: &Path) -> anyhow::Result<Key> {
    match fs::read_to_string(dir.join(FILE)) {
        Ok(text) => {
            Ok(Key::unprotect(text.trim()).inspect_err(|err| tracing::error!(%err, "couldn't read the key of the store")).map_err(|_| NeedsRecovery)?)
        }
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
    save(&dir.join(FILE), key.protect()?.as_bytes()).context("save the key of the store")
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
