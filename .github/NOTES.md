**Beta version.** It was tested on virtual machines running Windows 11, including power and network cuts, but not yet in many homes or with many different routers. Start with a test folder, and don't use it as the only copy of anything important.

Rust Box keeps one folder identical on all your computers, without going through anyone's cloud. One of your devices stores the main copy and the others connect to it, always encrypted.

### How to install it

1. Download **RustBox.exe** (or **RustBox-arm64.exe** if your device has an ARM processor) and open it. It needs Windows 10 or 11.
2. The program isn't digitally signed yet, so your browser and Windows may warn you, and some antivirus engines may flag it. The [README](https://github.com/kilorito2/rust-box#install) explains what each warning means and how to check that the file is the original.
3. On the computer that stays on the longest, choose **On this device**. On the others, choose **On another device I already have**, with the code the first one gives you.

The `linux` files run without a window, for example on a server.

### If something goes wrong

Tell us in the **Issues** tab: what you did, what the screen said and which version of Windows you use. In **Settings**, **See the logs** has more detail, but review them before sharing, because they include the names of your files.
