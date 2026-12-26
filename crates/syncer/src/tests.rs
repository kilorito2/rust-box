mod brake;
mod cloud;
mod parts;
mod pocket;
mod skip;
mod view;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::Method;
use hyper::body::{Body as _, Frame, Incoming};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use rustbox_api::{code, route};
use rustbox_host::Host;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::fault::Fault;
use crate::files::{TMP_DIR, TRASH_DIR};
use crate::root::tests::link_dir;
use crate::root::unix_nanos;
use crate::{Client, Config, Error, Phase, Syncer};
use cloud::{Cloud, Pc, show, sync_all, text};

/// Two devices on a new server.
async fn pair() -> (Arc<Cloud>, Pc, Pc) {
    let c = Cloud::new().await;
    let (a, b) = (c.pc("pc1").await, c.pc("pc2").await);
    (c, a, b)
}

#[tokio::test]
async fn replicates_both_ways() {
    let (_c, mut a, mut b) = pair().await;
    a.write("hello.txt", "1");
    a.write("docs/año/ñandú.txt", "2");
    a.write("vacío.txt", "");
    b.write("from-b.txt", "3");
    sync_all(&mut [&mut a, &mut b]).await;
    let want = "docs/año/ñandú.txt=2; from-b.txt=3; hello.txt=1; vacío.txt=";
    a.expect(want);
    b.expect(want);

    b.write("hello.txt", "one");
    sync_all(&mut [&mut b, &mut a]).await;
    assert_eq!(a.tree()["hello.txt"], "one", "the change didn't arrive");
    assert_eq!(a.replaced(), [b"1"]);

    a.rm("docs");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("from-b.txt=3; hello.txt=one; vacío.txt=");
    b.expect_trash("2");
    assert_eq!(b.dirs(), "");
}

#[tokio::test]
async fn no_loops() {
    let (c, mut a, mut b) = pair().await;
    a.write("x.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    c.intercept(move |server, req| {
        if req.uri().path() == route::CONTENT {
            count.fetch_add(1, Ordering::SeqCst);
        }
        async { Some(server.handle(req).await) }
    });
    sync_all(&mut [&mut a, &mut b]).await;
    a.reopen().await;
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(writes.load(Ordering::SeqCst), 0, "transfers with nothing changed");
}

#[tokio::test]
async fn conflict_when_both_change_it() {
    let (_c, mut a, mut b) = pair().await;
    a.write("n.txt", "base");
    sync_all(&mut [&mut a, &mut b]).await;
    a.write("n.txt", "from A");
    b.write("n.txt", "from B");
    sync_all(&mut [&mut a, &mut b]).await;
    a.expect_conflict("n.txt", "from A", "pc2", "from B");
    b.expect_conflict("n.txt", "from A", "pc2", "from B");
}

#[tokio::test]
async fn conflict_when_both_create_the_same_name() {
    let (_c, mut a, mut b) = pair().await;
    a.write("n.txt", "from A");
    b.write("N.TXT", "from B");
    sync_all(&mut [&mut a, &mut b]).await;
    assert!(a.tree().len() == 2 && b.tree().len() == 2, "{} / {}", show(&a.tree()), show(&b.tree()));
}

#[tokio::test]
async fn same_content_is_no_conflict() {
    let (_c, mut a, mut b) = pair().await;
    a.write("n.txt", "same");
    b.write("n.txt", "same");
    sync_all(&mut [&mut a, &mut b]).await;
    a.expect("n.txt=same");
    b.expect("n.txt=same");
}

#[tokio::test]
async fn delete_against_change_the_change_wins() {
    let (_c, mut a, mut b) = pair().await;
    a.write("1.txt", "x");
    a.write("2.txt", "x");
    sync_all(&mut [&mut a, &mut b]).await;
    a.rm("1.txt");
    b.write("1.txt", "new");
    a.write("2.txt", "new");
    b.rm("2.txt");
    sync_all(&mut [&mut a, &mut b]).await;
    a.expect("1.txt=new; 2.txt=new");
    b.expect("1.txt=new; 2.txt=new");
}

#[tokio::test]
async fn conflict_file_against_folder() {
    for file_first in [true, false] {
        let (_c, mut a, mut b) = pair().await;
        a.write("x", "file");
        b.write("x/y.txt", "inside");
        if file_first {
            sync_all(&mut [&mut a, &mut b]).await;
        } else {
            sync_all(&mut [&mut b, &mut a]).await;
        }
        let got = show(&a.tree());
        assert_eq!(got, show(&b.tree()));
        assert!(got.contains("file") && got.contains("inside") && got.contains("(conflict "), "{got}");
    }
}

#[tokio::test]
async fn file_becomes_folder() {
    let (_c, mut a, mut b) = pair().await;
    a.write("x", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    a.rm("x");
    a.write("x/y", "2");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("x/y=2");
    a.rm("x");
    a.write("x", "3");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("x=3");
}

#[tokio::test]
async fn server_down_then_catches_up() {
    let (c, mut a, mut b) = pair().await;
    a.write("stays.txt", "1");
    a.write("delete.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    c.stop().await;
    a.write("stays.txt", "2");
    a.write("new.txt", "3");
    b.rm("delete.txt");
    for p in [&mut a, &mut b] {
        assert!(p.cycle().await.is_err(), "it should have reported that the server is gone");
    }
    a.expect("delete.txt=1; new.txt=3; stays.txt=2");
    a.reopen().await; // the client restarts too
    c.start("rustbox.db");
    sync_all(&mut [&mut a, &mut b]).await;
    a.expect("new.txt=3; stays.txt=2");
    b.expect("new.txt=3; stays.txt=2");
}

#[tokio::test]
async fn lost_response_is_not_a_conflict() {
    let (c, mut a, mut b) = pair().await;
    a.write("a.txt", "1");
    c.intercept(|server, req| async {
        let write = [Method::PUT, Method::DELETE].contains(req.method());
        let res = server.handle(req).await;
        (!write).then_some(res) // it's applied, but the response is lost
    });
    a.cycle().await.expect_err("the response was lost");
    c.behave();
    sync_all(&mut [&mut a, &mut b]).await;
    a.expect("a.txt=1");
    b.expect("a.txt=1");
}

#[tokio::test]
async fn foreign_or_restored_server_never_deletes() {
    let (c, mut a, mut b) = pair().await;
    a.write("a.txt", "1");
    a.write("b.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    c.stop().await;
    c.start("other.db"); // new, empty database
    let r = a.cycle().await;
    assert!(matches!(r, Err(Error::Unlinked)), "{r:?}");
    a.relink();
    b.relink();
    sync_all(&mut [&mut a, &mut b]).await;
    a.expect("a.txt=1; b.txt=1");
    b.expect("a.txt=1; b.txt=1");

    // Server restored from an old copy, with the same identity.
    c.stop().await;
    let old = fs::read(c.dir.join("other.db")).unwrap();
    c.start("other.db");
    a.write("a.txt", "2");
    a.write("c.txt", "new");
    sync_all(&mut [&mut a, &mut b]).await;
    c.stop().await;
    fs::write(c.dir.join("other.db"), old).unwrap();
    c.start("other.db");
    sync_all(&mut [&mut a, &mut b]).await; // the keys were already in the copy
    for p in [&a, &b] {
        let tree = show(&p.tree());
        assert!(tree.contains("=2") && tree.contains("c.txt=new"), "{} lost data: {tree}", p.name);
    }
}

#[tokio::test]
async fn corrupt_download_never_reaches_the_folder() {
    let (c, mut a, mut b) = pair().await;
    a.write("a.txt", "good");
    sync_all(&mut [&mut a, &mut b]).await;
    a.write("a.txt", "better");
    a.sync().await;
    let served = Arc::new(AtomicUsize::new(0));
    let count = served.clone();
    c.intercept(move |server, req| {
        let content = req.uri().path() == route::CONTENT;
        count.fetch_add(content.into(), Ordering::SeqCst);
        async move {
            let res = server.handle(req).await;
            if !content {
                return Some(res);
            }
            let (head, body) = res.into_parts();
            let mut data = body.collect().await.unwrap().to_bytes().to_vec();
            *data.last_mut().unwrap() ^= 1;
            Some(hyper::Response::from_parts(head, text(200, data).into_body()))
        }
    });
    b.sync().await;
    b.expect("a.txt=good");
    assert!(served.load(Ordering::SeqCst) > 0 && b.problems().len() == 1, "the problem wasn't visible: {:?}", b.handle().status());
    c.behave();
    b.sync().await;
    b.expect("a.txt=better");
    assert_eq!(b.temporaries(), 0);
}

#[tokio::test]
async fn malicious_server_cannot_escape() {
    let outside = rustbox_testutil::dir();
    let (c, mut a, mut b) = pair().await;
    link_dir(&outside, &b.full("link"));
    a.write("link/stolen.txt", "x");
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "wrote outside the folder");
    fs::symlink_metadata(b.full("link")).expect("touched the user's link");

    c.intercept(|server, req| async {
        if req.uri().path() != route::CHANGES {
            return Some(server.handle(req).await);
        }
        let entry = |path: &str, seq: i64| {
            serde_json::json!({"path": path, "isDir": false, "size": 1, "sha256": "a".repeat(64), "version": 1, "seq": seq,
                "isDeleted": false, "client": "x", "modifiedAt": "2026-01-01T00:00:00Z", "mtimeMs": 0})
        };
        let changes = [entry("../outside.txt", 1), entry(".rustbox/state.db", 2)];
        Some(text(200, serde_json::json!({"serverId": "evil", "latestSeq": 2, "changes": changes, "hasMore": false}).to_string()))
    });
    let mut d = c.pc("pc3").await;
    let result = d.cycle().await;
    assert_eq!(result.is_ok(), c.vault.is_none(), "with end-to-end encryption, nobody but the devices can write: {result:?}");
    d.expect("");
}

/// Hidden links are specific to Windows.
#[cfg(windows)]
#[tokio::test]
async fn system_links_are_silent() {
    let target = rustbox_testutil::dir();
    let (_c, mut a, mut b) = pair().await;
    let link = a.full("My Música"); // like the ones Windows leaves in Documents
    link_dir(&target, &link);
    assert!(std::process::Command::new("attrib").args(["+h", "+s", "/l"]).arg(&link).status().unwrap().success());
    a.write("a.txt", "a");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("a.txt=a");
    assert_eq!(a.problems(), [], "warns about a Windows link");
    b.write("My Música/song.txt", "x"); // this one does have to be reported
    sync_all(&mut [&mut b, &mut a]).await;
    assert!(!a.problems().is_empty(), "doesn't report that there is something it can't download");
    fs::symlink_metadata(link).expect("touched the Windows link");
}

#[tokio::test]
async fn silent_server_is_noticed() {
    let c = Cloud::new().await;
    let a = c.pc("pc1").await;
    let (tx, mut arrived) = mpsc::unbounded_channel();
    c.intercept(move |_, _| {
        tx.send(()).unwrap();
        std::future::pending() // like an unplugged cable: neither answers nor closes
    });
    let (cycle, _guard) = a.start();
    let pulling = tokio::spawn(async move { cycle.pull().await });
    arrived.recv().await.unwrap();
    tokio::time::pause(); // from here on, waits are skipped
    let start = tokio::time::Instant::now();
    let r = pulling.await.unwrap();
    assert!(matches!(r, Err(Fault::Unreachable(_))), "{r:?}");
    assert!(start.elapsed() < crate::remote::PING_TIMEOUT + Duration::from_secs(5), "took {:?} to notice", start.elapsed());
    assert!(crate::remote::PING_TIMEOUT < crate::remote::JSON_TIMEOUT);
}

#[tokio::test]
async fn ignores_temporaries() {
    let (_c, mut a, mut b) = pair().await;
    for n in ["~$report.docx", "a.tmp", "b.crdownload", "Thumbs.db", ".~lock.x#", "folder.tmp/x.txt", "c.txt~"] {
        a.write(n, "no");
    }
    a.write("yés.txt", "yes");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("yés.txt=yes");
}

/// Exclusive locking is specific to Windows.
#[cfg(windows)]
#[tokio::test]
async fn locked_file_is_not_a_deletion() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_c, mut a, mut b) = pair().await;
    a.write("a.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    a.write("a.txt", "22");
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(a.full("a.txt")).unwrap();
    a.sync().await;
    assert_eq!(a.problems()[0].reason, "it's open in another program");
    b.write("a.txt", "333");
    sync_all(&mut [&mut b]).await;
    a.sync().await;
    drop(lock);
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect_conflict("a.txt", "333", "pc1", "22");
}

#[tokio::test]
async fn only_one_client_per_folder() {
    let c = Cloud::new().await;
    let mut a = c.pc("pc1").await;
    match Syncer::open(a.config()).await {
        Err(Error::Other(e)) if e.chain().any(|c| matches!(c.downcast_ref(), Some(rustbox_lock::Error::Held))) => {}
        Err(e) => panic!("{e:?}"),
        Ok(_) => panic!("two clients opened the same folder"),
    }
    a.write("a.txt", "1");
    a.sync().await; // the attempt didn't break anything
}

#[tokio::test]
async fn empty_folders() {
    let (_c, mut a, mut b) = pair().await;
    a.mkdir("émpty/inside");
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(b.dirs(), "émpty émpty/inside");
    b.rm("émpty/inside");
    sync_all(&mut [&mut b, &mut a]).await;
    assert_eq!(a.dirs(), "émpty");

    // Emptying a folder doesn't delete it; deleting it does, even with system litter inside.
    a.write("émpty/x.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    a.rm("émpty/x.txt");
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(b.dirs(), "émpty");
    b.write("émpty/Thumbs.db", "isn't synced");
    a.rm("émpty");
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!((a.dirs().as_str(), b.dirs().as_str()), ("", ""));

    // One deletes the folder and the other adds something: what was added stays.
    a.write("work/1.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    a.rm("work");
    b.write("work/2.txt", "2");
    sync_all(&mut [&mut a, &mut b]).await;
    a.expect("work/2.txt=2");
    b.expect("work/2.txt=2");
}

#[tokio::test]
async fn case_only_rename() {
    let (c, mut a, mut b) = pair().await;
    a.write("Photos/summer.jpg", "1");
    a.write("Photos/sub/x.txt", "2");
    sync_all(&mut [&mut a, &mut b]).await;
    a.rename("Photos/summer.jpg", "Photos/SUMMER.jpg");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("Photos/SUMMER.jpg=1; Photos/sub/x.txt=2");
    b.rename("Photos", "PHOTOS");
    sync_all(&mut [&mut b, &mut a]).await;
    a.expect("PHOTOS/SUMMER.jpg=1; PHOTOS/sub/x.txt=2");
    a.write("PHOTOS/new.txt", "3");
    b.write("PHOTOS/sub/other.txt", "4");
    sync_all(&mut [&mut a, &mut b]).await;
    let want = "PHOTOS/SUMMER.jpg=1; PHOTOS/new.txt=3; PHOTOS/sub/other.txt=4; PHOTOS/sub/x.txt=2";
    a.expect(want);
    b.expect(want);
    c.quiet(&mut [&mut a, &mut b]).await;
}

#[tokio::test]
async fn keeps_modification_date() {
    let (c, mut a, mut b) = pair().await;
    a.write("photo.jpg", "1");
    let set = |p: &Pc, when: SystemTime| fs::File::options().write(true).open(p.full("photo.jpg")).unwrap().set_modified(when).unwrap();
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_246_616_430);
    set(&a, when);
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(fs::metadata(b.full("photo.jpg")).unwrap().modified().unwrap(), when);
    // Changing only the date isn't a content change, and it isn't reread every time.
    let now = SystemTime::now() - Duration::from_secs(60 * 60);
    set(&a, now);
    c.quiet(&mut [&mut a, &mut b]).await;
    let recorded = a.core.lock().unwrap().state.files["photo.jpg"].mtime;
    assert!([unix_nanos(now) / 100 * 100, unix_nanos(now)].contains(&recorded), "the new date wasn't recorded");
}

/// Moves a folder: whoever moved it doesn't upload it and the other one doesn't
/// download it.
#[tokio::test]
async fn move_does_not_transfer() {
    let (c, mut a, mut b) = pair().await;
    for i in 0..6 {
        a.write(&format!("trip/{i}.jpg"), i.to_string().repeat(1000));
    }
    sync_all(&mut [&mut a, &mut b]).await;
    let moved = Arc::new(AtomicUsize::new(0));
    let count = moved.clone();
    c.intercept(move |server, req| {
        if req.uri().path() == route::CONTENT && (req.method() == Method::GET || !req.body().is_end_stream()) {
            count.fetch_add(1, Ordering::SeqCst);
        }
        async { Some(server.handle(req).await) }
    });
    a.rename("trip", "Trip 2026");
    sync_all(&mut [&mut a, &mut b]).await;
    let tree = b.tree();
    assert!(tree.len() == 6 && show(&tree).starts_with("Trip 2026/0.jpg=0000"), "b: {}", show(&tree));
    assert_eq!(b.dirs(), "Trip 2026");
    assert_eq!(moved.load(Ordering::SeqCst), 0, "files were transferred needlessly");
}

#[tokio::test]
async fn folder_missing() {
    let c = Cloud::new().await;
    let mut a = c.pc("pc1").await;
    a.write("a.txt", "1");
    a.sync().await;
    let other = rustbox_testutil::dir();
    let cfg = Config { dir: other.to_path_buf(), must_exist: true, ..a.config() };
    assert!(matches!(Syncer::open(cfg).await, Err(Error::FolderMissing)));
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
}

#[tokio::test]
async fn invalid_options() {
    let c = Cloud::new().await;
    let mut a = c.pc("pc1").await;
    for (name, token, want) in [("a/b", "x", "invalid device name: \"a/b\""), ("pc", "", "the connection to the server is missing")] {
        let e = Syncer::open(Config { name: name.into(), token: token.into(), ..a.config() }).await.err().unwrap();
        assert!(e.to_string().starts_with(want), "{e}");
    }
}

/// After every round, all content that was on the disk has to still be in the folder, in
/// the trash or on the server; and at the end both have to match. With `interrupted`,
/// most cycles are dropped halfway.
async fn random_operations(seed: u64, interrupted: bool, sealed: bool) {
    let mut rnd = StdRng::seed_from_u64(seed);
    let c = if sealed { Cloud::new_as(true).await } else { Cloud::new().await };
    let (a, b) = (c.pc("pc1").await, c.pc("pc2").await);
    let mut pcs = [a, b];
    let names = ["a.txt", "A.TXT", "b", "b/c.txt", "d/e/f.txt", "d/g.txt", "D/e"];
    for step in 0..60 {
        let p = &mut pcs[rnd.random_range(0..2)];
        let full = p.actual(names[rnd.random_range(0..names.len())]);
        // They may clash with a file or a folder.
        match rnd.random_range(0..8) {
            5 => drop(fs::create_dir_all(&full)),
            6 => {
                let to = names[rnd.random_range(0..names.len())];
                let dst = p.actual(to);
                // If it's the same one, only the case changes.
                let dst = if dst == full { full.with_file_name(to.rsplit('/').next().unwrap()) } else { dst };
                let _ = fs::rename(&full, dst);
            }
            0 | 1 => {
                let _ = fs::create_dir_all(full.parent().unwrap());
                if fs::write(&full, format!("content {step}")).is_ok() {
                    // Contents aren't reread while size and time match. Written this fast,
                    // two files could share both, and moving one over the other go unnoticed.
                    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 + step);
                    fs::File::options().write(true).open(&full).unwrap().set_modified(when).unwrap();
                }
            }
            2 => drop(fs::remove_file(&full).or_else(|_| fs::remove_dir(&full))),
            _ => {
                let before = p.everything();
                if interrupted {
                    let _ = timeout(Duration::from_micros(rnd.random_range(0..30_000)), p.cycle()).await;
                    p.reopen().await; // waits for what was left running
                } else {
                    p.cycle().await.unwrap();
                }
                let after: HashSet<_> = p.everything().into_values().collect();
                for (f, v) in before {
                    assert!(after.contains(&v) || c.has(v.as_bytes()), "seed {seed}, step {step}: lost {f} = {v:?}");
                }
                if interrupted {
                    assert_eq!(p.temporaries(), 0);
                }
            }
        }
    }
    let [mut a, mut b] = pcs;
    sync_all(&mut [&mut a, &mut b]).await;
    c.quiet(&mut [&mut a, &mut b]).await;
    // The case may differ: on Windows it's the same file.
    assert_eq!(a.dirs().to_lowercase(), b.dirs().to_lowercase(), "seed {seed}: the folders don't converge");
    assert_eq!(show(&a.tree()).to_lowercase(), show(&b.tree()).to_lowercase(), "seed {seed}: don't converge");
}

/// Each seed has its own runtime, so they don't make each other wait.
fn random_seeds(first: u64, interrupted: bool) {
    std::thread::scope(|threads| {
        for i in 0..4 {
            threads.spawn(move || {
                for seed in (first..first + 12).skip(i).step_by(4) {
                    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                    runtime.block_on(random_operations(seed, interrupted, false));
                }
            });
        }
    });
}

#[test]
fn random_never_loses_content() {
    random_seeds(1, false);
}

/// The same, with cycles that are dropped at any point.
#[test]
fn interruptions_never_lose_content() {
    random_seeds(101, true);
}

/// Where "a.txt" and "A.txt" can coexist (Linux), both are held back with a warning,
/// neither is lost, and renaming one makes them sync.
#[tokio::test]
async fn case_twins() {
    let (_c, mut a, mut b) = pair().await;
    a.write("a.txt", "one");
    if a.full("A.TXT").exists() {
        return; // they are the same file here
    }
    a.write("photos/1.jpg", "photo");
    sync_all(&mut [&mut a, &mut b]).await;
    a.write("A.TXT", "two");
    a.write("Photos/2.jpg", "another");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("a.txt=one; photos/1.jpg=photo");
    assert_eq!(a.problems().len(), 2, "{:?}", a.problems());
    assert_eq!(a.tree().len(), 4, "{}", show(&a.tree()));
    a.rename("A.TXT", "a2.txt");
    a.rename("Photos", "Photos 2");
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(show(&a.tree()), show(&b.tree()));
    assert_eq!((b.tree().len(), a.problems().len()), (4, 0));
    // A file shows up with the exact name another device gave this one.
    a.write("note.txt", "mine");
    assert!(!a.folder.twin("note.txt", "NOTE.txt").unwrap());
    a.write("NOTE.txt", "another");
    assert!(a.folder.twin("note.txt", "NOTE.txt").unwrap());
}

async fn eventually(what: &str, ok: impl Fn() -> bool) {
    for _ in 0..2000 {
        if ok() {
            return;
        }
        sleep(Duration::from_millis(30)).await;
    }
    panic!("didn't happen in time: {what}");
}

/// Exercises the real loop with notifications, two clients and an outage.
#[tokio::test]
async fn run() {
    let (c, mut a, mut b) = pair().await;
    let (dir_a, dir_b) = (a.dir.to_path_buf(), b.dir.to_path_buf());
    let stop = CancellationToken::new();
    let statuses = [a.handle(), b.handle()];
    let loops: Vec<_> = [&mut a, &mut b]
        .into_iter()
        .map(|p| {
            p.poll = Duration::from_millis(200);
            let (mut syncer, stop) = (p.syncer.take().unwrap(), stop.clone());
            tokio::spawn(async move { (syncer.run(stop).await, syncer) })
        })
        .collect();
    let has = |p: std::path::PathBuf, content: &'static str| move || fs::read(&p).is_ok_and(|b| b == content.as_bytes());

    a.write("d/e/f.txt", "1");
    eventually("added", has(dir_b.join("d/e/f.txt"), "1")).await;
    sleep(Duration::from_millis(500)).await; // the new folders are being watched by now
    fs::rename(dir_b.join("d"), dir_b.join("renamed")).expect("watching prevents renaming a folder");
    eventually("renamed", has(dir_a.join("renamed/e/f.txt"), "1")).await;
    eventually("without the old folder", || !dir_a.join("d").exists()).await;
    eventually("up to date", || statuses.iter().all(|h| h.status().phase == Phase::Ok)).await;
    c.stop().await;
    b.write("g.txt", "2");
    eventually("offline", || statuses.iter().all(|h| h.status().phase == Phase::Offline)).await;
    c.start("rustbox.db");
    statuses[1].kick();
    eventually("caught up", has(dir_a.join("g.txt"), "2")).await;

    // With the device removed, it ends on its own.
    c.store(|m| m.devices().unwrap().iter().filter(|d| d.name == "pc1").for_each(|d| m.remove_device(d.id).unwrap()));
    eventually("unlinked", || statuses[0].status().phase == Phase::Unlinked).await;
    stop.cancel();
    for (i, task) in loops.into_iter().enumerate() {
        let (result, syncer) = task.await.unwrap();
        assert!(if i == 0 { matches!(result, Err(Error::Unlinked)) } else { result.is_ok() }, "{i}: {result:?}");
        timeout(Duration::from_secs(30), syncer.close()).await.expect("something still uses the folder");
    }
}

/// Sends a piece and then nothing else, without closing. It reports when it's asked for more.
struct Stuck(Option<Bytes>, mpsc::UnboundedSender<()>);

impl hyper::body::Body for Stuck {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        match self.0.take() {
            Some(data) => Poll::Ready(Some(Ok(Frame::data(data)))),
            None => {
                let _ = self.1.send(());
                Poll::Pending
            }
        }
    }
}

/// A server whose downloads stop halfway.
fn stall_downloads(c: &Cloud) -> mpsc::UnboundedReceiver<()> {
    let (tx, stuck) = mpsc::unbounded_channel();
    c.intercept(move |server, req| {
        let (tx, content) = (tx.clone(), req.uri().path() == route::CONTENT && req.method() == Method::GET);
        async move {
            let res = server.handle(req).await;
            Some(if content { res.map(|_| Stuck(Some(Bytes::from_static(&[1, 0, 0, 0])), tx).boxed_unsync()) } else { res })
        }
    });
    stuck
}

/// A server that stops reading what is uploaded.
fn stall_uploads(c: &Cloud) -> mpsc::UnboundedReceiver<()> {
    let (tx, arrived) = mpsc::unbounded_channel();
    c.intercept(move |server, req| {
        let (tx, wanted) = (tx.clone(), req.method() != Method::PUT || req.uri().query().unwrap().contains("link=1"));
        async move {
            if wanted {
                return Some(server.handle(req).await);
            }
            drop(server);
            let mut body = req.into_body();
            body.frame().await.unwrap().unwrap();
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
            drop(body);
            None
        }
    });
    arrived
}

#[tokio::test]
async fn stalled_transfers_fail() {
    let (c, mut a, mut b) = pair().await;
    a.write("a.txt", "half and half");
    a.write("big.bin", vec![1; 20 << 20]);
    a.sync().await;
    let _stuck = stall_downloads(&c);
    b.remote.stall = Duration::from_millis(300);
    let (cycle, guard) = b.start();
    cycle.pull().await.unwrap();
    let r = cycle.reconcile().await;
    assert!(matches!(r, Err(Fault::Unreachable(_))), "{:?}", r.err());
    drop((cycle, guard));
    b.reopen().await; // waits for what was left running
    b.expect("");
    assert_eq!((b.temporaries(), b.handle().status().current.as_str()), (0, ""));
    c.behave();
    b.sync().await;
    assert_eq!(b.tree(), a.tree());

    let _stuck = stall_uploads(&c);
    b.remote.stall = Duration::from_millis(300);
    b.write("big.bin", parts::noise(20 << 20));
    let r = b.cycle().await;
    assert!(matches!(&r, Err(Error::Other(e)) if e.to_string() == "the transfer stalled"), "{r:?}");
    c.behave();
    b.reopen().await;
    sync_all(&mut [&mut b, &mut a]).await;
    assert_eq!(b.tree(), a.tree());
}

/// Canceling `run` stops it right away, even in the middle of a transfer.
#[tokio::test]
async fn stops_in_the_middle_of_a_transfer() {
    let (c, mut a, mut b) = pair().await;
    a.write("a.txt", "half and half");
    a.sync().await;
    let mut stuck = stall_downloads(&c);
    let stop = CancellationToken::new();
    let cancel = async {
        stuck.recv().await.unwrap();
        stop.cancel();
        std::time::Instant::now()
    };
    let (result, canceled) = tokio::join!(b.run(stop.clone()), cancel);
    result.unwrap();
    assert!(canceled.elapsed() < Duration::from_secs(1), "{:?}", canceled.elapsed());
    b.expect("");
    timeout(Duration::from_secs(30), b.reopen()).await.expect("something still uses the folder");
    assert_eq!(b.temporaries(), 0);

    // The same while uploading to someone who doesn't read.
    let mut arrived = stall_uploads(&c);
    b.write("big.bin", vec![7; 20 << 20]);
    let stop = CancellationToken::new();
    let cancel = async {
        arrived.recv().await.unwrap();
        stop.cancel();
        std::time::Instant::now()
    };
    let (result, canceled) = tokio::join!(b.run(stop.clone()), cancel);
    result.unwrap();
    assert!(canceled.elapsed() < Duration::from_secs(1), "{:?}", canceled.elapsed());
    timeout(Duration::from_secs(30), b.reopen()).await.expect("something still uses the folder");
    c.behave();
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(fs::read(a.full("big.bin")).unwrap(), vec![7; 20 << 20]);
}

/// A server that answers while it's still receiving, and then discards the rest.
struct Early(Option<Bytes>, Incoming);

impl hyper::body::Body for Early {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if let Some(data) = self.0.take() {
            return Poll::Ready(Some(Ok(Frame::data(data))));
        }
        while let Some(Ok(_)) = std::task::ready!(Pin::new(&mut self.1).poll_frame(cx)) {}
        Poll::Ready(None)
    }
}

#[tokio::test]
async fn error_before_the_upload_ends() {
    let (c, mut a, mut b) = pair().await;
    a.write("big.bin", vec![1; 5 << 20]);
    a.write("small.txt", "1");
    c.intercept(|server, req| async {
        let big = req.method() == Method::PUT && req.headers().contains_key("expect");
        if !big {
            return Some(server.handle(req).await);
        }
        let mut body = req.into_body();
        body.frame().await.unwrap().unwrap();
        let error = format!(r#"{{"error":{{"code":"{}","message":"the server's disk is full"}}}}"#, code::NO_SPACE);
        Some(text(507, "").map(|_| Early(Some(error.into()), body).boxed_unsync()))
    });
    a.sync().await;
    let problems = a.problems();
    assert_eq!((problems.len(), problems[0].path.as_str(), problems[0].reason.as_str()), (1, "big.bin", "the server's disk is full"));
    b.sync().await;
    b.expect("small.txt=1");
    c.behave();
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(fs::read(b.full("big.bin")).unwrap(), vec![1; 5 << 20]);
}

/// If the content changes after computing its hash, the next cycle sends the new one.
#[tokio::test]
async fn changes_while_uploading() {
    for (before, after) in [("longer than before", "short"), ("short", "longer than before"), ("12345", "54321")] {
        let (c, mut a, mut b) = pair().await;
        a.write("a.txt", before);
        a.write("gone.txt", "x");
        let (cycle, guard) = a.start();
        cycle.pull().await.unwrap();
        let plan = cycle.core.lock().unwrap().plan(None, &cycle.stop).unwrap();
        a.write("a.txt", after);
        a.rm("gone.txt");
        let mut again = false;
        let tasks = plan.tasks.into_iter().map(Arc::new).collect();
        assert!(cycle.transfer(tasks, &mut again).await.unwrap().is_continue());
        assert!(again && a.problems().is_empty(), "{:?}", a.problems());
        drop(guard);
        assert_eq!(c.store(|m| m.changes(0, 10).unwrap().changes.len()), 0, "half a file was accepted");
        sync_all(&mut [&mut a, &mut b]).await;
        b.expect(&format!("a.txt={after}"));
    }
}

/// A failure of the program itself doesn't leave it unable to go on.
#[tokio::test]
async fn survives_a_panic() {
    let (_c, mut a, mut b) = pair().await;
    let (cycle, guard) = a.start();
    let r = cycle.with_core(|_| -> Result<(), Fault> { panic!("on purpose") }).await;
    assert!(matches!(&r, Err(Fault::Other(e)) if e.to_string().starts_with("internal failure")), "{r:?}");
    drop(guard);
    let r = cycle.with_core(|_| Ok(())).await;
    assert!(matches!(r, Err(Fault::Canceled)), "work was started after the cycle was dropped");
    a.write("a.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("a.txt=1");
}

/// The real server, with TLS, and files of several sizes.
#[tokio::test]
async fn with_the_real_server() {
    let data = rustbox_testutil::dir();
    let host = Host::open(&data).await.unwrap();
    host.listen("127.0.0.1:0").await.unwrap();
    let dirs = [rustbox_testutil::dir(), rustbox_testutil::dir()];
    let mut pcs = Vec::new();
    for (dir, name) in dirs.iter().zip(["pc1", "pc2"]) {
        let client = Client::new(&[format!("127.0.0.1:{}", host.port())], &host.fingerprint(), None).unwrap();
        let token = host.meta.add_device(name).unwrap().1;
        let cfg = Config { quiet: Duration::ZERO, ..Config::new(dir.to_path_buf(), client, token, name.into()) };
        pcs.push(Syncer::open(cfg).await.unwrap());
    }
    let sizes = [0, 1, (64 << 10) - 1, 64 << 10, (256 << 10) + 1, 1 << 20, (5 << 20) + 3];
    let content = |i: usize| (0..sizes[i]).map(|n| (n * 31 + i) as u8).collect::<Vec<u8>>();
    for i in 0..sizes.len() {
        fs::write(dirs[0].join(format!("{i}.bin")), content(i)).unwrap();
    }
    fs::write(dirs[0].join("same.bin"), content(6)).unwrap();
    for s in &mut pcs {
        while s.cycle().await.unwrap() {}
        assert_eq!(s.handle().status().problems, []);
    }
    for i in 0..sizes.len() {
        assert!(fs::read(dirs[1].join(format!("{i}.bin"))).unwrap() == content(i), "{i}.bin differs");
    }
    assert!(fs::read(dirs[1].join("same.bin")).unwrap() == content(6));
    assert_eq!(fs::read_dir(dirs[1].join(TMP_DIR)).unwrap().count() + fs::read_dir(dirs[1].join(TRASH_DIR)).unwrap().count(), 0);
    for s in pcs {
        s.close().await;
    }
    host.close().await;
}

/// A folder synced by the Go version goes on without comparing contents again.
#[test]
fn reads_the_state_go_wrote() {
    let dir = rustbox_testutil::dir();
    let file = dir.join("state.db");
    fs::write(&file, include_bytes!("../testdata/go-state.bin")).unwrap();
    let mut s = crate::state::State::open(&file).unwrap();
    let record = |path: &str, version, hash: &str, size, mtime| crate::state::Record {
        base: crate::decide::Base { version, hash: hash.into() },
        path: path.into(),
        size,
        mtime,
    };
    assert_eq!(s.files.len(), 2);
    assert_eq!(s.files["año/ñandú.txt"], record("Año/Ñandú.txt", 7, &"ab".repeat(32), 1234, 1_246_616_430_123_456_700));
    assert_eq!(s.files["año"], record("Año", 1, crate::decide::DIR_HASH, 0, 0));
    assert!(!s.use_server("server-1").unwrap());
}
