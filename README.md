# Rust Box

One folder, identical on all your computers, without your files going through anyone's cloud. One of your devices stores the main copy; the others connect to it.

![The Rust Box panel in the dark theme](docs/dark.png)

| Light | Glass |
|---|---|
| ![Light theme](docs/light.png) | ![Glass theme](docs/glass.png) |

**It's in beta.** It was tested on virtual machines running Windows 11, but on few real networks so far. Start with a test folder.

## Install

It needs Windows 10 or 11.

1. Download `RustBox.exe` from the [Releases](https://github.com/kilorito2/rust-box/releases) page, open it and choose **Install**. If your device has an ARM processor, get `RustBox-arm64.exe`.
2. If your browser or Windows warns you, see [About the warnings](#about-the-warnings).
3. The panel opens in your browser. Choose **On this device** on the computer that stays on the longest.
4. On that computer go to **Devices**, **Link another device**, and copy the code. If Windows asks about network access, choose *Allow*.
5. Install it on the other computer, choose **On another device I already have** and paste the code.

![The setup window](docs/install.png)

From then on, everything happens in the folder: what you save on one device shows up on the others. The icon next to the clock tells you how it's going.

It installs without administrator rights; Windows may only ask for them to allow connections on the main computer. You can uninstall it from *Installed apps* in Windows; your files stay where they are.

### About the warnings

The program isn't digitally signed yet, and a new unsigned program has no reputation. That's why:

- **Edge** may say the file isn't commonly downloaded. Open the three dots next to the download, choose *Keep*, then *Show more* and *Keep anyway*.
- **Windows** may show "Windows protected your PC". Choose *More info* and *Run anyway*.
- **An antivirus could flag it**, as happens with many new unsigned programs. On December 25, 2026, none of the 61 VirusTotal engines that finished checking a build of version 0.9.0 did, Microsoft's among them; another 8 didn't answer in time.

Don't take our word for it. Compare the file's hash with `SHA256SUMS.txt` on the release page: `Get-FileHash RustBox.exe`. You can also [build it yourself](#development).

## What happens to your files

- **Two people change the same thing at once:** both versions stay. One is called `name (conflict <device> <date>).ext`.
- **One deletes and another changes:** the change stays.
- **Deleting:** it goes to the trash, and you can restore it from the panel. You can also go back to an earlier version.
- **The main device is off:** you keep working and everything catches up when it comes back.
- **The power goes out halfway through a copy:** a file is never left half written; it resumes when you turn the computer on.
- **The whole folder disappears** (an external disk that was unplugged, for example): it stops and asks you. It doesn't take it as you having deleted everything.

Deleted files and earlier versions are kept forever, unless you choose a time limit in Settings. That's also where you change the appearance: automatic, light, dark or glass.

## The main copy and its recovery key

The main copy, with the earlier versions and the trash, is stored compressed and encrypted (AES-256-GCM). What repeats is stored once: changing a piece of a large file adds only that piece, not the whole file again. File names, sizes and dates aren't encrypted.

Windows protects the key, so only your account on that computer can open it. **If Windows is reinstalled or you move the main copy to another computer, you need the recovery key.** You'll find it in **Settings**: print it or keep it in a password manager. Without it, nobody can open the earlier versions or the trash. The files in your folders don't depend on it.

**This is not a backup.** If the disk of the main device breaks, the others keep their files, but the trash and the earlier versions are lost.

## Away from home

The simplest and safest way is a VPN such as [Tailscale](https://tailscale.com) or WireGuard on both devices: the link code already includes those addresses. The other way is to open the program's port (47600, unless it was taken) on your router and enter your public address in Settings before creating the code.

## Limits

- Only Windows has a program with a window. Linux has a command line server and client, and there is nothing for macOS yet.
- It doesn't update itself: to update, open the new `.exe`.
- A changed file is copied again in full.
- A change is noticed by the file's size and date. If a program replaces a file with another of exactly the same size and date, it goes unnoticed.
- Links, permissions and temporary files (`*.tmp`, `*.part`, `~$*` and similar) aren't synced.
- Every linked device sees every file: it's for one person or a family, not for giving out different permissions.
- The synced folder isn't encrypted, because your programs have to open it. If you worry about theft, turn on device encryption or BitLocker in Windows.
- The main device keeps your files twice: in the folder and in the main copy. The main copy is compressed and never repeats data, so documents take up much less there, but photos and videos don't shrink.
- Don't put the folder inside OneDrive, Dropbox or a similar program.

## If something isn't working

In **Settings**, **See the logs** has the details. The logs contain the names of your files: review them before sharing.

- **The other device doesn't connect:** both have to be on the same network, and the main one has to be on. If you chose "Cancel" when Windows asked about network access, the main device's panel tells you in **Devices**, and you can allow it right there.
- **The code doesn't work:** it expires in an hour and is good for one device. Create another one.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. It only talks to the devices you link. There are no accounts, no telemetry and no update checks.

## Code signing policy

Releases are **not signed yet**. The plan is to apply for free code signing for open source projects from the [SignPath Foundation](https://signpath.org); this section will say so once the project has been accepted.

- Committers, reviewers and approvers: [kilorito2](https://github.com/kilorito2)
- Releases are built from this repository by GitHub Actions, and each one is reviewed by hand before it's published.
- Privacy policy: see [Privacy](#privacy).

---

## Development

It's written in Rust, with plain HTML, CSS and JavaScript for the panel. You need [Rust](https://rustup.rs) (stable, with the Visual Studio C++ build tools on Windows) and PowerShell 7.

| | |
|---|---|
| `./demo.ps1` | two simulated devices in `sandbox/demo`, with their panels at <http://127.0.0.1:8080> and `:8081` |
| `cargo test --workspace` | tests; they only write inside `sandbox` |
| `./scripts/e2e.ps1` | end to end with the real program |
| `cargo run -p rustbox-stress` | thousands of files, random changes and sudden kills (first run `cargo build --release -p rust-box`) |
| `./scripts/build.ps1` | builds `dist/` for this system, as in a release |

To release, set the version in `Cargo.toml` and push a tag like `v0.10.0`: GitHub Actions tests, builds and leaves a draft with the text from `.github/NOTES.md`. `0.x` versions are marked as pre-releases.

```
crates/rust-box    the program people use
crates/server-cli  server without a window     crates/client-cli  client without a window
crates/app         configuration, life cycle and panel (web/ is the interface)
crates/syncer      syncing one folder; decide.rs holds the rules
crates/host        complete server: identity, port and cleanup
crates/server      HTTP API      crates/meta  database      crates/storage  content
crates/link        encrypted connection and linking     crates/api  contract between both ends
crates/desktop     Windows: tray, installer and its window, dialogs     crates/logo  the logo
```

Without a window, for example on a Linux server:

```sh
./rust-box-server-linux-amd64 -addr 0.0.0.0:47600 -data /srv/rustbox -codes 1   # shows a code
./rust-box-client-linux-amd64 -dir ~/RustBox -code RUST1…                        # the code, only the first time
```

On Linux the key of the main copy is in `store.key`, next to the data, and only its owner can read it: it protects a copy of the data that doesn't include that file, not the whole disk. `-key` shows the recovery key and `-recover` uses it.

### Server API

It runs over TLS 1.3 and requires `Authorization: Bearer <device key>`, except for linking. Errors always have the form `{"error": {"code", "message"}}`. The contract is in `crates/api/src/lib.rs`, and the reasons behind each choice are in [DECISIONS.md](DECISIONS.md).

## License

[MIT](LICENSE). The third-party software it uses is listed in `LICENSES.txt`, next to each release.
