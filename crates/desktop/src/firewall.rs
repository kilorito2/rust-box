//! If the person chooses "Cancel" when Windows asks about the network, a rule that
//! blocks the program is left behind and Windows never asks again. This detects and
//! fixes that.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, bail, ensure};
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::NetworkManagement::WindowsFirewall::{INetFwPolicy2, NET_FW_PROFILE_TYPE2, NetFwPolicy2};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::HSTRING;
use windows_registry::LOCAL_MACHINE;

use crate::DISPLAY_NAME;
use crate::com::{FrontWindow, with_com};
use crate::os::{execute, plain};

const RULES: &str = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";

/// The parameter the program uses to call itself, now with administrator rights, to
/// change the rules.
pub const ALLOW_FLAG: &str = "allow-network";

const PROFILES: [(&str, i32); 3] = [("Domain", 1), ("Private", 2), ("Public", 4)];

/// Tells whether Windows Firewall is blocking connections that reach `exe` over the
/// networks in use.
pub fn firewall_blocks(exe: &Path) -> anyhow::Result<bool> {
    let active = guarded_profiles()?;
    if active == 0 {
        return Ok(false);
    }
    let key = LOCAL_MACHINE.open(RULES).map_err(plain)?;
    let blocks = key.values().map_err(plain)?.any(|(_, rule)| String::try_from(rule).is_ok_and(|rule| rule_blocks(&rule, exe, active)));
    Ok(blocks)
}

/// Interprets a rule: "v2.33|Action=Block|Active=TRUE|Dir=In|…".
fn rule_blocks(rule: &str, exe: &Path, active: i32) -> bool {
    let (mut matches, mut profiles, mut app) = (0, 0, "");
    for (name, value) in rule.split('|').filter_map(|part| part.split_once('=')) {
        match (name, value) {
            ("Action", "Block") | ("Active", "TRUE") | ("Dir", "In") => matches += 1,
            ("Protocol", "6") => {} // TCP
            ("Action" | "Active" | "Dir" | "Protocol", _) => return false,
            ("Profile", _) => profiles |= PROFILES.iter().find(|p| p.0 == value).map_or(0, |p| p.1),
            ("App", _) => app = value,
            _ => {}
        }
    }
    matches == 3 && (profiles == 0 || profiles & active != 0) && expand(app).to_lowercase() == exe.to_string_lossy().to_lowercase()
}

/// Replaces variables such as `%SystemRoot%`.
fn expand(text: &str) -> String {
    let source = HSTRING::from(text);
    let mut full = vec![0; 1024];
    loop {
        // SAFETY: Windows writes at most the length of `full`.
        let n = unsafe { ExpandEnvironmentStringsW(&source, Some(&mut full)) } as usize;
        match n {
            0 => return text.to_owned(),
            n if n <= full.len() => return String::from_utf16_lossy(&full[..n - 1]), // it counts the final zero
            n => full.resize(n, 0),
        }
    }
}

/// The network types in use that have the firewall on.
fn guarded_profiles() -> anyhow::Result<i32> {
    // SAFETY: COM is initialized on this thread.
    let read = || unsafe {
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let (current, mut active) = (policy.CurrentProfileTypes()?, 0);
        for (_, bit) in PROFILES {
            if current & bit != 0 && policy.get_FirewallEnabled(NET_FW_PROFILE_TYPE2(bit))?.as_bool() {
                active |= bit;
            }
        }
        Ok(active)
    };
    with_com(|| read().map_err(plain))
}

/// Opens `exe` as administrator so it can allow its connections. Windows shows its own
/// permission prompt.
pub fn ask_firewall(exe: &Path) -> anyhow::Result<()> {
    let owner = FrontWindow::new().map_err(plain)?;
    match execute(Some(owner.handle()), "runas", exe, &format!("-{ALLOW_FLAG}"), SW_HIDE) {
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {
            bail!("administrator permission wasn't given: Windows is still blocking the connections")
        }
        r => r.map_err(plain),
    }
}

/// Replaces `exe`'s inbound rules with one that allows it, the same as choosing "Allow"
/// when Windows asks. It needs to be administrator.
pub fn allow_firewall(exe: &Path) -> anyhow::Result<()> {
    let netsh = system_folder()?.join("netsh.exe");
    let run = |args: &[&str]| -> anyhow::Result<()> {
        let status = Command::new(&netsh)
            .args(["advfirewall", "firewall"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .status()?;
        ensure!(status.success(), "{status}");
        Ok(())
    };
    let program = format!("program={}", exe.display());
    let _ = run(&["delete", "rule", "name=all", "dir=in", &program]); // fails if there were none
    let name = format!("name={DISPLAY_NAME}");
    run(&["add", "rule", &name, "dir=in", "action=allow", &program, "enable=yes", "profile=private,public"]).context("change Windows Firewall")
}

fn system_folder() -> anyhow::Result<PathBuf> {
    let mut path = [0; 260];
    // SAFETY: Windows writes at most the length of `path`.
    let n = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
    match path.get(..n) {
        Some(p) if n > 0 => Ok(String::from_utf16_lossy(p).into()),
        _ => bail!("Windows doesn't say where its folder is"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_rules_block() {
        const EXE: &str = r"C:\Users\Ana\AppData\Local\Programs\RustBox\RustBox.exe";
        const APP: &str = r"|App=C:\users\ana\appdata\local\programs\rustbox\rustbox.exe|Name=rustbox.exe|";
        for (rule, app, want) in [
            ("v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Public", APP, true),
            ("v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private|Profile=Public", APP, true),
            ("v2.33|Action=Block|Active=TRUE|Dir=In", APP, true),
            ("v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|Profile=Public", APP, false),
            ("v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private", APP, false),
            ("v2.33|Action=Block|Active=FALSE|Dir=In|Protocol=6|Profile=Public", APP, false),
            ("v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol=6|Profile=Public", APP, false),
            ("v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=6|Profile=Public", APP, false),
            (r"v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Public|App=C:\other.exe|", "", false),
            ("v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Public|Name=no program|", "", false),
            ("", "", false),
        ] {
            assert_eq!(rule_blocks(&format!("{rule}{app}"), Path::new(EXE), 4), want, "{rule}{app}");
        }
    }

    #[test]
    fn variables_in_a_rule() {
        let exe = system_folder().unwrap().join("svchost.exe");
        assert!(rule_blocks(r"v2.33|Action=Block|Active=TRUE|Dir=In|App=%SystemRoot%\system32\svchost.exe|", &exe, 4));
        assert_eq!(expand(&"x".repeat(5000)).len(), 5000);
    }

    #[test]
    fn a_program_without_rules_is_not_blocked() {
        assert!(!firewall_blocks(Path::new(r"C:\missing\none.exe")).unwrap());
    }
}
