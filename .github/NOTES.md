**Beta version.** It was tested on virtual machines running Windows 11, including power and network cuts, but not yet in many homes or with many different routers. Start with a test folder, and don't use it as the only copy of anything important.

Rust Box keeps one folder identical on all your computers, without going through anyone's cloud. One of your devices stores the main copy and the others connect to it, always encrypted.

### How to install it

1. Download **RustBox.exe** (or **RustBox-arm64.exe** if your device has an ARM processor) and open it. It needs Windows 10 or 11.
2. The program isn't digitally signed yet, so your browser and Windows may warn you, and an antivirus could flag it. The [README](https://github.com/kilorito2/rust-box#install) explains what each warning means and how to check that the file is the original.
3. On the computer that stays on the longest, choose **On this device**. On the others, choose **On another device I already have**, with the code the first one gives you.

The `linux` files run without a window, for example on a server.

### New in this version

- **Go back in time.** Choose a moment and see what was different in the whole folder, or in one inside it. One click puts it back that way on all your devices, and it can be undone.
- **It stops disasters.** If a large part of your files is suddenly changed or deleted on a device, by ransomware or by mistake, nothing is sent until you answer. It isn't an antivirus: keep one.
- **An app for Android** (**RustBox.apk**). All your files, without filling the phone. It can copy your photos to the computer by itself, and works with the share menu and with other apps. It's new, and so far it was tested on emulated phones only: tell us how it goes on yours.
- **Choose which folders each computer keeps**, for small disks or for what you don't need there.
- **Update from the panel.** **Look for a new version**, in **Settings**, downloads it, checks it and installs it. It only looks when you ask.
- **Any phone, by scanning a code.** Download files or send photos to your computer over your Wi-Fi, without installing anything. The phone's browser will warn that it doesn't know your computer; the panel explains it. It isn't available when the files are on an encrypted server.
- **Copying many small files is several times faster**, and the first ones start to be sent within seconds instead of after reading the whole folder.
- **Changes show up sooner in folders with many files**, and the program uses less of the processor while nothing happens.
- **Changing large files no longer fills the disk.** Each device used to put every replaced version in its own trash; now it keeps up to 1 GB of them. The earlier versions in the main copy, and what you delete, are kept as always.

It works together with devices that have an earlier version. To go back in time, the device that stores the files needs this one. This time, to update, open the new `.exe`.

### Save the recovery key

The earlier versions and the trash are stored compressed and encrypted on the main device. If you ever reinstall Windows or move them to another computer, you'll need the recovery key: the panel shows it in **Settings**. If the files are on a server, the key you need is that of your devices, in the same place. The files in your synced folder aren't encrypted; for that, turn on device encryption in Windows.

### If something goes wrong

Tell us in the **Issues** tab: what you did, what the screen said and which version of Windows you use. In **Settings**, **See the logs** has more detail, but review them before sharing, because they include the names of your files.
