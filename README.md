<div align="center">

<img src="docs/banner.svg" alt="Rust Box: one folder, identical on all your computers, without anyone's cloud" width="100%">

<br>

[![Release](https://img.shields.io/github/v/release/kilorito2/rust-box?include_prereleases&label=beta&color=f0803c&style=for-the-badge)](https://github.com/kilorito2/rust-box/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/kilorito2/rust-box/tests.yml?branch=main&label=tests&style=for-the-badge)](https://github.com/kilorito2/rust-box/actions/workflows/tests.yml)
![Windows 10 and 11](https://img.shields.io/badge/windows-10%20%7C%2011-3a78bd?style=for-the-badge)
[![Written in Rust](https://img.shields.io/badge/written%20in-rust-a883ab?style=for-the-badge)](#development)
[![MIT license](https://img.shields.io/badge/license-MIT-17408c?style=for-the-badge)](LICENSE)

<a href="https://github.com/kilorito2/rust-box/releases"><img src="docs/download.svg" alt="Download for Windows" width="270"></a>

[Install](#install) &nbsp;•&nbsp; [Where the files live](#where-the-files-live) &nbsp;•&nbsp; [Your own server](#on-a-server-you-dont-trust) &nbsp;•&nbsp; [Limits](#limits) &nbsp;•&nbsp; [Development](#development)

</div>

Save a file on one computer and it shows up on the others. No account, no subscription and no company in the middle: your devices talk to each other, always encrypted. It's a single program, with its own panel and installer.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/light.png">
  <img src="docs/dark.png" alt="The Rust Box panel: files, connected devices and the changes of the last 14 days">
</picture>

> [!NOTE]
> **It's in beta.** It was tested on virtual machines running Windows 11, but on few real networks so far. Start with a test folder.

## What it does

<table>
<tr><td nowrap><img src="docs/icons/fast.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Sends only what changed</b></td><td>Changing one byte of a 60 MB file moved 3.5 MB between two devices, up and down, instead of 120 MB.</td></tr>
<tr><td nowrap><img src="docs/icons/lock.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Encrypts end to end</b></td><td>On a rented server, contents, names and dates are stored without the server being able to read them.</td></tr>
<tr><td nowrap><img src="docs/icons/back.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Goes back in time</b></td><td>See the whole folder as it was on another day, and put it back that way on all your devices with one click. It can also be undone.</td></tr>
<tr><td nowrap><img src="docs/icons/stop.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Stops disasters</b></td><td>If a large part of your files is suddenly changed or deleted, by ransomware or by mistake, it asks you before touching the other devices.</td></tr>
<tr><td nowrap><img src="docs/icons/phone.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Works with your phone</b></td><td>An <a href="#the-android-app">Android app</a> with all your files, which also copies your photos to the computer by itself. On any other phone, scan a code and use the browser.</td></tr>
<tr><td nowrap><img src="docs/icons/folders.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Fits on small disks</b></td><td>Choose which folders each computer keeps. The others don't notice, and you can bring them back whenever you want.</td></tr>
<tr><td nowrap><img src="docs/icons/both.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Never picks a winner for you</b></td><td>If two people change the same file at once, both versions stay.</td></tr>
<tr><td nowrap><img src="docs/icons/trash.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Remembers</b></td><td>Deleted files and earlier versions can be restored from the panel.</td></tr>
<tr><td nowrap><img src="docs/icons/power.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Survives power cuts</b></td><td>A file is never left half written. It was tested with sudden kills in the middle of hundreds of random changes.</td></tr>
<tr><td nowrap><img src="docs/icons/small.svg" alt="" width="22" align="absmiddle">&nbsp; <b>Takes up little</b></td><td>One <code>.exe</code> of about 13 MB. The main copy is compressed and stores what repeats only once.</td></tr>
</table>

## Install

It needs Windows 10 or 11.

<img src="docs/install.png" alt="The setup window" width="400" align="right">

1. Download `RustBox.exe` from the [Releases](https://github.com/kilorito2/rust-box/releases) page, open it and choose **Install**. If your device has an ARM processor, get `RustBox-arm64.exe`.
2. If your browser or Windows warns you, see [About the warnings](#about-the-warnings).
3. The panel opens in your browser. Choose **On this device** on the computer that stays on the longest.
4. On that computer go to **Devices**, **Link another device**, and copy the code. If Windows asks about network access, choose *Allow*.
5. Install it on the other computer, choose **On another device I already have** and paste the code.

<br clear="right">

From then on, everything happens in the folder. The icon next to the clock tells you how it's going.

It installs without administrator rights; Windows may only ask for them to allow connections on the main computer. You can uninstall it from *Installed apps* in Windows; your files stay where they are.

To install it on several computers, `RustBox.exe -quiet` does it without asking anything, and `RustBox.exe -uninstall -quiet` removes it.

### About the warnings

The program isn't digitally signed yet, and a new unsigned program has no reputation. That's why:

- **Edge** may say the file isn't commonly downloaded. Open the three dots next to the download, choose *Keep*, then *Show more* and *Keep anyway*.
- **Windows** may show "Windows protected your PC". Choose *More info* and *Run anyway*.
- **An antivirus could flag it**, as happens with many new unsigned programs. On December 25, 2026, none of the 70 VirusTotal engines that checked a build of version 0.10.0 did.

Don't take our word for it. Compare the file's hash with `SHA256SUMS.txt` on the release page: `Get-FileHash RustBox.exe`. You can also [build it yourself](#development).

## Pick your look

Light, dark or glass, or let it follow Windows.

| Light | Dark | Glass |
|---|---|---|
| ![Light theme](docs/light.png) | ![Dark theme](docs/dark.png) | ![Glass theme](docs/glass.png) |

## What happens to your files

| If… | Rust Box… |
|---|---|
| two people change the same thing at once | keeps both versions. One is called `name (conflict <device> <date>).ext` |
| one deletes and another changes | keeps the change |
| another device changes a file | keeps the version this one had in `.rustbox/replaced`, up to 1 GB in total, apart from the earlier versions in the main copy |
| you delete something | moves it to the trash, and you can restore it from the panel. You can also go back to an earlier version |
| many files change or disappear at once | stops sending and asks you. You can bring them back, or say that it was you. If a few had already been sent, it shows how to undo those too |
| the main device is off | lets you keep working, and everything catches up when it comes back |
| the power goes out halfway through a copy | never leaves a file half written, and resumes when you turn the computer on |
| the whole folder disappears, like an external disk that was unplugged | stops and asks you. It doesn't take it as you having deleted everything |

Deleted files and earlier versions are kept forever, unless you choose a time limit in Settings.

## Go back in time

<img src="docs/back.png" alt="Going back: the chosen moment and what would change" width="100%">

In **Go back**, move the slider to any moment. The panel shows what would change: what comes back, what returns to an earlier version and what goes to the trash. If you accept, it happens on all your devices. It can also be done in a single folder, from **Files**. Nothing is removed from the history, so you can undo it.

It reaches as far as the time you chose to keep the earlier versions in Settings.

## Choose what each computer keeps

In **Settings**, **Choose folders**, uncheck the ones you don't need on that computer. First it sends whatever wasn't sent yet, and then it takes them out of its folder. They stay on your other devices, and in the main copy with their earlier versions.

It also helps on the computer that stores the main copy, where files otherwise take up space twice.

## The Android app

<img src="docs/app.png" alt="The Android app: the files, a folder shown as pictures and one of them" width="100%">

It needs Android 10 or later, with Android System WebView up to date, as it is on any phone with an app store. Download `RustBox.apk` from the [Releases](https://github.com/kilorito2/rust-box/releases) page and open it. Android will ask you to allow installing apps from your browser, because it doesn't come from a store. Then, on your computer, go to **Devices**, **Link another device**, and scan the code.

- **All your files, without filling the phone.** They come when you open them. What you mark to keep stays available without a connection, and is updated.
- **Your photos go to the computer by themselves**, if you turn it on: to `Phone photos`, by month, over Wi-Fi. Nothing is ever deleted from the phone.
- **It works with your other apps.** Share anything to Rust Box, or open and save its files from any app that lets you choose a file.
- You can also create folders, move, rename, search, delete, restore, and go back to an earlier version of a file.
- What you send without a connection waits, and goes on its own later.

It uses the same code as the program for Windows to connect and encrypt, and also works with [a server you don't trust](#on-a-server-you-dont-trust).

## Open files on any phone

<img src="docs/phone.png" alt="The code to scan and the steps to follow on the phone" width="100%">

On the computer that stores the main copy, go to **Files** or **Devices** and choose **Open on a phone** or **Receive from a phone**. Connect the phone to the same Wi-Fi and scan the code with its camera.

- The phone's browser will warn that it doesn't know the computer. It's expected: no company vouches for a computer at home. The connection is encrypted anyway.
- Each link reaches only what you chose and lasts 10 minutes, an hour or a day. You can stop it before that in **Devices**, and closing Rust Box ends them all.
- Whoever has the link can use it, so share it as you would share the files.

## Where the files live

Every device has the whole folder. One place also stores the **main copy**, with the earlier versions and the trash, and you choose where:

```mermaid
flowchart LR
    subgraph rented["On a rented server"]
        direction LR
        D["Home PC<br>has the key"] <--> S["Server<br>can't read anything"]
        E["Laptop<br>has the key"] <--> S
    end
    subgraph own["On one of your computers"]
        direction LR
        A["Home PC<br>+ main copy"] <--> B["Laptop"]
        A <--> C["Office PC"]
    end
```

| | One of your computers | A rented server |
|---|---|---|
| Who can read the main copy | that computer | only your devices |
| Has to be on to sync | that computer | the server |
| Best for | home or a small office | devices that are rarely on at the same time |
| How | choose **On this device** when installing | [follow these steps](#on-a-server-you-dont-trust) |

## The main copy and its recovery key

On your computer, the main copy is stored compressed and encrypted (AES-256-GCM). What repeats is stored once: changing a piece of a large file adds only that piece, not the whole file again. File names, sizes and dates aren't encrypted.

Windows protects the key, so only your account on that computer can open it. **If Windows is reinstalled or you move the main copy to another computer, you need the recovery key.** You'll find it in **Settings**: print it or keep it in a password manager. Without it, nobody can open the earlier versions or the trash. The files in your folders don't depend on it.

> [!IMPORTANT]
> **This is not a backup.** If the disk of the main device breaks, the others keep their files, but the trash and the earlier versions are lost.

## On a server you don't trust

If the main computer can't stay on, the files can live on a rented Linux server instead. There they are **encrypted end to end**: each device encrypts contents, names and dates before sending them, and the server never gets the key.

1. On the server, with port 47600 open, run this. Change `203.0.113.7` for its public address:
   ```sh
   ./rust-box-server-linux-amd64 -addr 0.0.0.0:47600 -public 203.0.113.7:47600 -data /srv/rustbox -codes 1
   ```
2. It shows a code. On your computer choose **On another device I already have** and paste it.
3. **Save the recovery key** that the panel offers you. If you lose all your devices, nobody can open the files without it: not even whoever has the server.
4. Add your other devices from **Devices**, **Link another device**. That code carries the key of your files, so send it through something private, not by email.

What it doesn't hide or prevent:

- The server sees how many files and folders there are and how they're nested, how large they are, when they change, and the names and addresses of your devices.
- A server that acts in bad faith can delete the files, stop handing them over or go back to an old copy. It can't read them, change them or pass one off as another without your devices noticing.
- If you unlink a device, it can't connect anymore, but it already had the key. If it was stolen, start over with a new data folder on the server.
- It keeps the files, but it isn't a backup either: what is deleted by mistake can be restored only while it's in the trash.

A data folder is encrypted end to end, or not, from the moment it's created. Those that already existed stay as they were, and `-plain` creates one that the server can read. When one of your own computers stores the main copy, it works as always: that computer can read it.

## Away from home

The simplest and safest way is a VPN such as [Tailscale](https://tailscale.com) or WireGuard on both devices: the link code already includes those addresses. The other way is to open the program's port (47600, unless it was taken) on your router and enter your public address in Settings before creating the code.

## Limits

- Only Windows has a program with a window. Linux has a command line server and client, and there is nothing for macOS yet.
- It doesn't update by itself. In **Settings**, **Look for a new version** finds it, checks it and installs it; you can also open the new `.exe`.
- The Android app shows files instead of keeping a copy of the whole folder, and it was tested on emulated phones with Android 10 and 15, not yet on real ones. There is no app for iPhone.
- When a large file changes, only the parts that changed are sent. Files up to 1 MB go whole, and so does what is sent to or from a device with a version before 0.11.
- A change is noticed by the file's size and date. If a program replaces a file with another of exactly the same size and date, it goes unnoticed.
- Links, permissions and temporary files (`*.tmp`, `*.part`, `~$*` and similar) aren't synced.
- What you put in a folder that a computer doesn't keep is sent, and stays there too.
- Every linked device sees every file: it's for one person or a family, not for giving out different permissions.
- The synced folder isn't encrypted, because your programs have to open it. If you worry about theft, turn on device encryption or BitLocker in Windows.
- The main device keeps your files twice: in the folder and in the main copy. The main copy is compressed and never repeats data, so documents take up much less there, but photos and videos don't shrink.
- The question before a disaster isn't an antivirus: something that damages files slowly goes through, and it can't protect the main copy if the infected computer is the one that stores it. Keep an antivirus and a backup.
- Phone links don't work with files that are encrypted end to end, and they were tested with a browser that imitates a phone, not with many real ones.
- Don't put the folder inside OneDrive, Dropbox or a similar program.

## If something isn't working

In **Settings**, **See the logs** has the details. The logs contain the names of your files: review them before sharing.

- **The other device doesn't connect:** both have to be on the same network, and the main one has to be on. If you chose "Cancel" when Windows asked about network access, the main device's panel tells you in **Devices**, and you can allow it right there.
- **The code doesn't work:** it expires in an hour and is good for one device. Create another one.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. It only talks to the devices you link. There are no accounts and no telemetry. It looks for a new version only when you press the button, and then it asks GitHub, which sees your address like any page you visit.

## Code signing policy

Releases are **not signed yet**. The plan is to apply for free code signing for open source projects from the [SignPath Foundation](https://signpath.org); this section will say so once the project has been accepted.

- Committers, reviewers and approvers: [kilorito2](https://github.com/kilorito2)
- Releases are built from this repository by GitHub Actions, and each one is reviewed by hand before it's published.
- Privacy policy: see [Privacy](#privacy).

## Development

It's written in Rust, with plain HTML, CSS and JavaScript for the panel. You need [Rust](https://rustup.rs) (stable, with the Visual Studio C++ build tools on Windows) and PowerShell 7.

| | |
|---|---|
| `./demo.ps1` | two simulated devices in `sandbox/demo`, with their panels at <http://127.0.0.1:8080> and `:8081` |
| `cargo test --workspace` | tests; they only write inside `sandbox`. With `RUSTBOX_TEST_SEALED=1`, those of syncing run with end-to-end encryption |
| `./scripts/e2e.ps1` | end to end with the real program |
| `cargo run -p rustbox-stress` | thousands of files, random changes and sudden kills (first run `cargo build --release -p rust-box`). With `-server`, against an encrypted server |
| `./scripts/build.ps1` | builds `dist/` for this system, as in a release |
| `./scripts/android.ps1` | builds `dist/RustBox.apk`. It needs the Android SDK with an NDK, and a JDK, but not Gradle |

To release, set the version in `Cargo.toml` and push a tag like `v0.14.0`: GitHub Actions tests, builds and leaves a draft with the text from `.github/NOTES.md`. `0.x` versions are marked as pre-releases. The Android app is included once the repository has its key, which `./scripts/android-key.ps1` creates and uploads as secrets. The workflow *Add the app* adds it to a release that came out without it.

<details>
<summary><b>How the code is organized</b></summary>

```
crates/rust-box    the program people use
crates/server-cli  server without a window     crates/client-cli  client without a window
crates/app         configuration, life cycle and panel (web/ is the interface)
crates/syncer      syncing one folder; decide.rs holds the rules
crates/host        complete server: identity, port and cleanup
crates/server      HTTP API      crates/meta  database      crates/storage  content
crates/flush       waiting for the disk once for many changes
crates/vault       keys, encryption and cutting into chunks
crates/link        encrypted connection and linking     crates/api  contract between both ends
crates/desktop     Windows: tray, installer and its window, dialogs     crates/logo  the logo
crates/update      looks for a newer version, only when asked
crates/phone       what the Android app uses of all this; the app itself is in android/
```

</details>

Without a window there are `rust-box-server` ([how to use it](#on-a-server-you-dont-trust)) and `rust-box-client`:

```sh
./rust-box-client-linux-amd64 -dir ~/RustBox -code RUST…    # the code, only the first time
./rust-box-client-linux-amd64 -dir ~/RustBox -key           # shows the recovery key of the files
./rust-box-client-linux-amd64 -dir ~/RustBox -invite        # shows a code for another device
```

With a code created by the server when there are already linked devices, `-recover` also asks for the recovery key.

The server encrypts its data folder with a key of its own, in `store.key`, which only its owner can read: it protects a copy of the data that doesn't include that file, not the whole disk. That key doesn't open files that are encrypted end to end. `-key` shows it and `-recover` uses it. On Linux, the client keeps the key of the files in `.rustbox/connection.json`, inside the synced folder, also only for its owner.

### Server API

It runs over TLS 1.3 and requires `Authorization: Bearer <device key>`, except for linking. Errors always have the form `{"error": {"code", "message"}}`. The contract is in `crates/api/src/lib.rs`, and the reasons behind each choice are in [DECISIONS.md](DECISIONS.md).

## License

[MIT](LICENSE). The third-party software it uses is listed in `LICENSES.txt`, next to each release.
