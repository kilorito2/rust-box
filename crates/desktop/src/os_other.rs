use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

/// Opens a folder or a web address with the appropriate program.
pub fn open(target: &str) -> anyhow::Result<()> {
    let mut child = Command::new("xdg-open").arg(target).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    thread::spawn(move || child.wait()); // otherwise a zombie process stays behind
    Ok(())
}

/// The free bytes on the disk of a folder.
pub fn free_space(dir: &Path) -> anyhow::Result<u64> {
    Ok(fs4::available_space(dir)?)
}
