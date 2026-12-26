# Decisions

All dated 2026-12-24 or 2026-12-25. Status: accepted, except those marked *superseded*. From 19 on, they date from when it went from a prototype to a program for people.

## Syncing

**1. Three views of each file.** The client compares what is on disk, what the server reports and the *base* (the last thing both ends agreed on). Without the base, "I deleted it here" can't be told apart from "they created it there". The rules are a pure function, `Decide`, with a table of tests.

**2. The server rejects writes based on old versions.** Every upload or deletion says which version it was made on, and that is compared inside the transaction. Device clocks are never used to decide who wins.

**3. Only a tombstone deletes.** A local file is deleted only if the server reports an explicit deletion. If the server doesn't know the path (a new or restored database), the client uploads the file again.

**4. On a conflict, the local copy is renamed.** The first version that reached the server keeps the name. Between deleting and changing, changing wins.

**5. Polling every 2 seconds.** WebSocket and long polling were ruled out as more complex. It's easy to change later.

*(Superseded by 22.)* **6. fsnotify watches the root and the first level on Windows.** Watching a subfolder was found to prevent renaming the one that contains it ("Access denied"). Deeper changes are found by rescanning, within about 2 seconds.

**7. Upper and lower case are the same path**, as on Windows. It keeps two files from overwriting each other when downloaded. On Linux, where `a.txt` and `A.txt` can coexist, both are held back with a warning until one is renamed.

**8. If size and time haven't changed, the hash isn't recomputed.** Before replacing or deleting a file it is checked; if the content wasn't the expected one, it stays as a conflict copy.

## Storage

*(Superseded in part by 46.)* **9. Content stored by hash.** An object is never overwritten, and duplicates take up space only once. The `Blobs` interface is small so it can move to S3. `Delete` was added with 23 and is used in a single place.

**10. The server's trash is the history.** Deleting adds a version marked as deleted. Purging is optional (23).

**11. The client's state lives in `.rustbox`, inside the synced folder.** Renames stay on the same disk and, if the folder disappears, so does the state: it isn't mistaken for a mass deletion. SQLite locks it so two clients can't use it at once.

## Security

*(Superseded by 20.)* **12. A random token in a file**, created on the first run. It isn't accepted as a parameter because it would be visible in the process list. On Windows, the file is protected by the folder's permissions.

*(Superseded by 24.)* **13. The page is public but carries no data.** It requests the data with the token, which stays in the tab's `sessionStorage`. `demo.ps1` passes it in the `#token=` fragment, which never travels to the server and is removed from the address bar. It may be visible in the browser's command line while opening; that is accepted only for the demo.

**14. Paths validated on both ends, and `os.Root` on the client.** Even if the server were malicious, or there were a link inside the folder, nothing is written outside.

*(Superseded by 19.)* **15. No HTTPS at this stage.** That's why it listens on `127.0.0.1` and warns if that is changed.

## Process

**16. Checks.** Syncing tests written before the code, `cargo clippy` with warnings as errors, and `cargo audit`.

*(Superseded by 42.)* **17. The race detector runs on GitHub Actions.** It was a tool of the Go version; in Rust the compiler rejects data races.

**18. Tests inside `sandbox`.** The usual temporary folder is avoided because it is outside the project.

## A program for people

**19. TLS with its own certificate, recognized by its fingerprint.** A normal certificate requires a domain, and a home doesn't have one. The link code carries the fingerprint of the server's key, and the device only talks to whoever holds it: nobody on the network can impersonate it. Asking people to accept a certificate by hand was ruled out.

**20. One key per device.** The link code carries a secret that works once and expires in an hour; it is traded for that device's own key. The server stores only its hash. Unlinking a device doesn't affect the others.

**21. A single program.** The same `.exe` stores the files or connects to another one. The main device also syncs through the API, like any other: that way there is only one path to test.

**22. On Windows, a single recursive watch on the root** (`ReadDirectoryChangesW`) instead of fsnotify. It doesn't prevent renaming folders and sees changes at any depth. Everything is still checked every 30 seconds: notifications only bring the work forward. Other systems still use fsnotify.

**23. Keeping deleted files forever is the default.** Anyone who wants the space chooses a time limit, in plain sight in the wizard. When purging, the content is put on a list and removed only after checking that no version uses it and nobody is uploading it.

**24. The panel lives in the browser, only on this device.** No Electron and no window of its own. It listens on `127.0.0.1`, requires a key in a header (another website can't send it) and rejects names that aren't local. The program opens the panel with a code that works once, so the key never appears in an address.

**25. Folders are entries just like files**, so empty ones can be synced. A folder is only deleted if it's empty.

**26. Moving doesn't transfer again.** The server recognizes the content by its hash, and the receiving device takes it back from its trash.

**27. Its own installer.** The `.exe` copies itself to the user's programs folder and registers itself so it can be uninstalled. It avoids an external tool and doesn't ask for administrator rights. Tests use a separate Windows registry stored in a file.

**28. If the synced folder isn't there, it stops and asks.** Creating it empty would look like everything had been deleted.

**29. Serious failures are kept in `crashes.log`.** A program without a console would lose them. That's how a stress test found an unexpected exit when changing settings during startup.

**30. No automatic updates.** Downloading and running code by itself is only reasonable with a digital signature. It waits until there is a certificate.

*(Superseded by 43.)* **31. Few dependencies.** The Go version had SQLite, a folder watcher and the tray icon.

**32. The firewall is fixed from the panel.** If someone chooses "Cancel" when Windows asks about the network, a blocking rule is left behind and Windows never asks again. The program detects it by reading the rules and offers a button, which opens the program itself as administrator only to change its own rule. Nothing is touched without that click.

**33. Three themes with the same HTML.** Light, dark and glass only change CSS variables. The choice is made in the sidebar or in Settings, is stored in the browser and is applied before drawing so nothing flashes. The fonts are the ones Windows already has: nothing is downloaded from the internet. Glass turns opaque if transparency is turned off in Windows.

**34. The chart shows changes per day and device.** The server counts them in `/api/v1/history`, over the last 200,000 changes at most. Deletions go down, on the same scale. With a main device on an older version, the panel works the same but without the chart.

**35. A beta first, 0.9.0.** It still has to be seen on real networks, and a 1.0 would promise more than what was tested. MIT license.

**36. The program is called Rust Box.** It was renamed everywhere, including folders, codes and headers, because nobody was using it yet. The logo is an open box with a cloud inside; next to the clock, the color of the cloud tells how things are going, and on an error the whole box turns red so it doesn't depend on a single detail.

**37. Everything in English**, from the interface to the names on disk, because it's published for anyone. It was done before the first release, so there is nothing to migrate.

**38. No self-signed certificate.** Windows treats it the same as no signature at all, and it would suggest a guarantee that isn't there. The release workflow is ready for SignPath, which signs open source projects for free, and does nothing until the account exists.

**39. Uninstalling moves the running program to the temporary folder.** Windows can't delete a program while it runs. It used to leave a hidden command waiting to delete it, which is exactly what malware does and what antivirus engines look for. What's left behind is deleted by the next installation.

*(Superseded by 42.)* **40. Windows builds keep their debug symbols.** That was for the Go version. In Rust the symbols go in a separate file, which isn't published, and the program takes half the space.

**41. The setup window is drawn by the program.** It uses Windows' own controls underneath, so the keyboard and screen readers work, and only paints them. The alternatives were an installer tool, which is one more dependency, or opening the installer in the browser, which looks odd before anything is installed. With high contrast turned on it falls back to Windows' message boxes.

**42. Rewritten in Rust.** The first version was in Go and worked, but a program called Rust Box written in Go surprised everybody. The rewrite keeps the protocol, the files on disk and the behavior, so both versions work with each other and one can take over the other's folder. It had to pass the same tests before replacing it.

**43. One crate per part, tokio only for the network.** Files and SQLite block, so they run on separate threads. No web framework: there are a dozen routes on each side, and `hyper` with a `match` covers them. TLS comes from `rustls`, with no system libraries.

**44. The C runtime goes inside the `.exe`.** Without that, a fresh Windows could ask for a Visual C++ package. The Linux programs use musl for the same reason.

**45. The other computer has 25 seconds to give signs of life.** If it loses power in the middle of a transfer, nobody says the connection is over. The system itself answers the check, so a busy or slow computer isn't cut off.

**46. The main copy is cut into encrypted chunks.** It replaces one plain file per content (9). Each content is cut where its own data says (FastCDC, 1 MB on average), so a change in the middle only alters the chunks it touches. Each chunk is compressed if that helps, encrypted with AES-256-GCM and stored once, and those of one upload go together in a single file, to flush the disk only once. In a test, three one-byte changes to a 150 MB file went from taking up 450 MB to 4 MB. The names of the chunks come from the key, so they don't reveal which known files are there. What older versions stored is converted during the cleanup.

**47. The key belongs to Windows, and there is a recovery key.** Windows encrypts it for the account (DPAPI), so nobody has to type a password when the computer turns on. The other side is that reinstalling Windows loses it: that's why the panel insists on saving the recovery key, and asks for it if the store can't be opened. The program never creates a new key over an existing store. On Linux the key is in a file only its owner can read.

**48. What is encrypted and what isn't.** The main copy is; the synced folder and the file names in the database aren't. The folder has to be readable by any program, and encrypting the whole disk is Windows's job. Saying that it's all encrypted would be a lie.

**49. The current version is also kept in the main copy.** Leaving it only in the folder would save its space, but by the time a change is noticed the previous version is already gone from the folder, and with it the promise that anything can be restored.

*(Superseded by 52.)* **50. A rented server that can't read anything is left for later.** It needs keys that only the devices have, encrypted names and another way of linking. Doing it halfway would be worse than not offering it.

**51. Only the chunks that the other end lacks travel.** Both ends cut a content in the same places, so naming the chunks is enough to know which ones are missing. To send, the device asks for the list of those the server doesn't have; to receive, it takes the ones it already has from its own file. The whole content is still checked against its SHA-256 before it's accepted, so a mistake in this can cost a transfer, not a file. Files up to 1 MB go whole, because asking takes longer than sending them, and so does everything between the program and its own server, on the same computer. A device or a server from before still gets whole files.

**52. Where the server is nobody's computer, files are encrypted end to end.** Everything comes from one 256-bit key that is created on the first device. Contents are encrypted by chunks, and names, dates and hashes together, tied to their path and version, so that the server can't swap them. The server knows each path by a code (HMAC), folder by folder: it needs to know what is inside what to do its work, and that is what it learns. The rules for conflicts, the trash and the versions are the same ones.

**53. It's chosen when the data folder is created, and can't be changed.** `rust-box-server` creates it encrypted, and `-plain` asks for the opposite. A main copy on one's own computer isn't: that computer has the same files in its folder, so it would only add another key to lose. Mixing both in one store would make it impossible to say clearly what is protected.

**54. The key travels in the link code.** That's what makes linking a device as easy as before. The codes of a linked device start with `RUST2` and carry it; those of the server start with `RUST1` and can't, so they also need the recovery key. The other side is that such a code has to be sent privately, and the panel says so. The server only keeps a check derived from the key, which tells it whether a device has the right one.

**55. On an encrypted server, every device can link, unlink and empty the trash.** On one's own computer, only that computer does it. Here there is no such computer, and asking people to open a console on the server would push them to leave it for later.

**56. What a malicious server can still do is said out loud.** It can lose the files, hide the latest changes or see sizes, amounts and times. Detecting an old copy that is served as new would take the devices talking to each other, without the server. The README says it, instead of promising more than there is.

**57. Small files share a file in the main copy.** Creating a file and waiting for the disk takes longer than writing a few kilobytes, and with thousands of small files that was nearly all the time. Contents of up to 1 MB are added one after another to a shared file of up to 16 MB. The other side is that emptying the trash doesn't always free the space right away: it happens during the cleanup, once enough of a shared file is unused. Version 0.11 can read all this.

**58. Those who wait for the disk at the same time wait together.** Nothing is confirmed before it's really on the disk, as always, but one flush is enough for everything that was written before it began. SQLite can't do that by itself, so the program flushes its log.

**59. Most walks trust what each folder says about its files.** Asking every file its size and date took almost all the time with 100,000 of them. Windows may be late to update that list while a program keeps a file open, so every five minutes, or less often if it takes long, each file is asked. A change to a file that stays open can take that long to be noticed; when it's closed, it's noticed at once.

**60. New files are read several at a time, and sending starts within seconds.** Before, a folder with many files was read entirely before the first one was sent. Large files are still read one at a time, so the disk doesn't jump between them.

**61. An old file is read once while the new one is written.** The server says which chunks the previous version had, so it's known what to ask for without reading the file first. That same reading proves that the file was what the server says, and it isn't read again to find out whether somebody edited it at the last moment: it's enough that its dates didn't change and that nobody has it open for writing. If anything doesn't match, everything is read again, as before.

**62. Replaced versions aren't kept without a limit.** They went to the same local trash as deleted files, and changing a 10 GB file ten times left 100 GB there. Now they have a folder of their own, where the oldest go once they add up to 1 GB, and one larger than 128 MB isn't kept if the server has just shown that it still has it. What is deleted keeps going to the trash, whatever its size.

**63. Going back in time adds versions, it doesn't remove any.** The whole folder, or a part of it, returns to how it was at a moment by writing the old contents as new versions and moving what is newer to the trash. That way it can be undone by going to the moment before, and every device gets it as any other change. The person sees first what would change, and only up to there is touched: what others do in the meantime stays. If a version was already removed for its age, that file is left as it is and counted, because not knowing what there was isn't the same as knowing that there was nothing. On an encrypted server the device does it file by file, so there it isn't all at once.

**64. A disaster stops before it reaches the other devices.** If a device is about to delete or overwrite a third of its files, and at least 40, or 2,000 in any case, counting the last ten minutes, it sends nothing and asks. Moving files doesn't count, because nothing is lost. It's done on the device where the change happens, where somebody can be asked and where the files haven't left yet. It looks at how many, not at what is inside: recognizing encrypted contents gives false alarms with photos and compressed files. It isn't an antivirus. It doesn't protect the main copy on a computer that is itself infected, and something that works slowly enough goes through; for that there are the earlier versions. The programs without a window don't ask, because nobody would answer.

**65. Phones open a link, without installing anything.** The page is served by the same server and port, so there is nothing else to open in the firewall. A link carries 160 random bits, reaches one file or folder, lasts a day at most, and only lives in memory: closing the program ends them all. Those that receive files never replace one or show what is there. What is downloaded is always saved, never opened as a page, so a file can't act on behalf of the server. It doesn't work with files that are encrypted end to end, because the server can't read them.

**66. The phone's browser warns about the certificate, and that is explained instead of avoided.** Without a domain, no authority can vouch for a computer at home. The alternatives were sending the files in the clear over the Wi-Fi, or going through somebody else's server. The panel says beforehand that the warning will appear and what to choose.

**67. The Android app shows the files instead of keeping them all.** A phone has less room, and Android doesn't let a program watch a folder for long. Files come when they are opened, and those marked to be kept are updated now and then. What is sent waits in a list on the phone until the server confirms it, so closing the app or losing the connection doesn't lose anything. A file that changed on both ends becomes two, as on a computer.

**68. The app is small on purpose.** The connection, the encryption and the rules are the same Rust code as everywhere, through a dozen functions. The screens are a page inside the app, like the panel, which can't reach the network. The rest is Java against what Android itself brings, without Gradle or libraries: there is less to keep up to date, and the app takes up what the Rust code does.

**69. Photos are copied, never synced.** They only travel from the phone to the computer. Deleting one on either side doesn't touch the other, which is what a person expects from a phone that is running out of room. What was already copied is remembered, so deleting or moving it on the computer doesn't bring it back.

**70. A folder that a device doesn't keep is never seen as deleted.** The danger of choosing folders is that a missing file looks the same as a deleted one. That's why the device forgets a file before taking it out: if the power goes out in between, the worst that happens is that it finds it again. Nothing is taken out until the server has it, nothing missing in those folders is sent as a deletion while they are being emptied, and what is taken out goes to the replaced versions, not straight to nothing. Once a folder is empty, whatever the person puts in it is synced as usual.

**71. It looks for a new version only when somebody asks.** A program that promises to talk only to your devices can't ask GitHub every day on its own. The other side is that a person has to remember to do it. What is downloaded is checked against the hashes published with the release, over a connection that Windows verifies, and only from GitHub's addresses. Until releases are signed, that is as trustworthy as downloading it by hand from the same page, no more.

**72. Android 10 is the oldest that works, but its browser component has to be from 2023 or later.** The screens of the app are shown by Android System WebView, which is updated from the store, apart from the system. Supporting the one from 2019 would mean translating the page with one more tool, for the few phones that never updated it. Those see a message that says what to update, instead of an empty screen.

**73. The app is published only with its own key.** Android accepts an update only if it's signed with the same key as what is installed. Publishing it once with a key for testing would leave those people without updates, so the release doesn't include the app until that key exists. Losing the key would have the same effect: it needs a copy in a safe place.
