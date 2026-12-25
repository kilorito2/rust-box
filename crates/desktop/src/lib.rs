//! Gathers what depends on the operating system: opening folders, dialogs, automatic
//! start, installation and the tray icon.

use std::path::Path;

/// Opens a folder or a web address with the appropriate program.
#[allow(unused_variables)]
pub fn open(target: &str) -> anyhow::Result<()> {
    todo!()
}

/// The free bytes on the disk of a folder.
#[allow(unused_variables)]
pub fn free_space(dir: &Path) -> anyhow::Result<u64> {
    todo!()
}
