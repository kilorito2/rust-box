//! Moving only what changed, and hiding everything from the server.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper::Method;
use rustbox_api::{Entry, code, header, route};
use rustbox_vault::Key;

use super::cloud::{Cloud, Pc, sync_all, text};
use super::{fs, random_operations, stall_uploads};
use crate::fault::Fault;

const MB: usize = 1 << 20;

/// It can't be compressed.
pub fn noise(size: usize) -> Vec<u8> {
    let mut x = rand::random::<u64>() | 1;
    let next = |_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    };
    (0..size).map(next).collect()
}

async fn pair(sealed: bool) -> (Arc<Cloud>, Pc, Pc) {
    let c = Cloud::new_as(sealed).await;
    let (a, b) = (c.pc("pc1").await, c.pc("pc2").await);
    (c, a, b)
}

fn read(p: &Pc, name: &str) -> Vec<u8> {
    fs::read(p.full(name)).unwrap()
}

#[tokio::test]
async fn only_what_changed_travels() {
    for sealed in [false, true] {
        let (c, mut a, mut b) = pair(sealed).await;
        let mut data = noise(30 * MB);
        a.write("big.bin", &data);
        sync_all(&mut [&mut a, &mut b]).await;
        assert!(read(&b, "big.bin") == data);
        let first = c.traffic();
        assert!((60 * MB as u64..62 * MB as u64).contains(&first), "{first}");

        // Something inserted in the middle moves everything after it.
        data.splice(15 * MB..15 * MB, *b"hello");
        a.write("big.bin", &data);
        a.sync().await;
        let up = c.traffic();
        b.sync().await;
        let down = c.traffic();
        assert!(read(&b, "big.bin") == data);
        let limit = 9 * MB as u64;
        assert!(up < limit && down < limit, "sealed {sealed}: {up} up, {down} down");

        // On a conflict too, and it doesn't matter who has the older one.
        a.write("big.bin", &data[..20 * MB]);
        data[MB] ^= 1;
        b.write("big.bin", &data);
        a.sync().await;
        c.traffic();
        b.sync().await;
        assert!(c.traffic() < 2 * limit);
        assert!(read(&b, "big.bin") == data[..20 * MB].iter().enumerate().map(|(i, x)| x ^ u8::from(i == MB)).collect::<Vec<_>>());
        assert_eq!(b.tree().len(), 2);
        assert_eq!((a.temporaries(), b.temporaries()), (0, 0));
        assert_eq!(b.problems(), []);
    }
}

/// A content that repeats itself only goes once.
#[tokio::test]
async fn repeated_chunks_travel_once() {
    for sealed in [false, true] {
        let (c, mut a, mut b) = pair(sealed).await;
        a.write("zeros.bin", vec![0; 40 * MB]);
        a.sync().await;
        assert!(c.traffic() < 5 * MB as u64);
        b.sync().await;
        if sealed {
            assert!(c.traffic() < 5 * MB as u64);
        }
        assert!(read(&b, "zeros.bin") == vec![0; 40 * MB]);
    }
}

/// Servers from before this existed.
#[tokio::test]
async fn an_older_server_gets_whole_files() {
    let (c, mut a, mut b) = pair(false).await;
    let old = |req: &hyper::Request<hyper::body::Incoming>| [route::STORE, route::CHUNKS].contains(&req.uri().path());
    c.intercept(move |server, req| async move {
        assert!(!req.uri().query().unwrap_or_default().contains("parts="));
        if old(&req) { Some(text(404, "404 page not found")) } else { Some(server.handle(req).await) }
    });
    let mut data = noise(5 * MB);
    a.write("big.bin", &data);
    sync_all(&mut [&mut a, &mut b]).await;
    data[0] ^= 1;
    a.write("big.bin", &data);
    sync_all(&mut [&mut a, &mut b]).await;
    assert!(read(&b, "big.bin") == data);
}

#[tokio::test]
async fn whatever_goes_wrong_ends_in_the_right_content() {
    for sealed in [false, true] {
        let (c, mut a, mut b) = pair(sealed).await;
        let mut data = noise(6 * MB);
        a.write("big.bin", &data);
        sync_all(&mut [&mut a, &mut b]).await;
        data[0] ^= 1;
        a.write("big.bin", &data);
        a.sync().await;
        // The chunks can't be fetched on their own, or arrive altered.
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        c.intercept(move |server, req| {
            let count = count.clone();
            async move {
                if req.uri().path() == route::CHUNKS && req.uri().query() == Some("") {
                    count.fetch_add(1, Ordering::SeqCst);
                    return Some(text(200, "\x01\0\0\0x"));
                }
                Some(server.handle(req).await)
            }
        });
        b.sync().await;
        // With the list the server gives, and with the one from reading the file.
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        assert!(read(&b, "big.bin") == data && b.problems().is_empty());
        assert_eq!(b.temporaries(), 0);
    }
}

/// An upload that is cut goes on from where it was.
#[tokio::test]
async fn an_interrupted_upload_goes_on() {
    for sealed in [false, true] {
        let (c, mut a, mut b) = pair(sealed).await;
        let data = noise(24 * MB);
        a.write("big.bin", &data);
        a.remote.stall = Duration::from_millis(300);
        let half = AtomicBool::new(true);
        c.intercept(move |server, req| {
            let cut = req.uri().query().unwrap_or_default().contains("parts=1") && half.swap(false, Ordering::SeqCst);
            async move {
                if !cut {
                    return Some(server.handle(req).await);
                }
                // Long enough for a good part to arrive.
                let _ = tokio::time::timeout(Duration::from_millis(250), server.handle(req)).await;
                None
            }
        });
        let _ = a.cycle().await;
        a.remote.stall = crate::remote::STALL_TIMEOUT;
        c.traffic();
        sync_all(&mut [&mut a, &mut b]).await;
        assert!(read(&b, "big.bin") == data);
    }
}

#[tokio::test]
async fn changes_while_uploading_in_parts() {
    for sealed in [false, true] {
        let (c, mut a, mut b) = pair(sealed).await;
        a.write("big.bin", noise(20 * MB));
        let mut arrived = stall_uploads(&c);
        let path = a.full("big.bin");
        let last = noise(20 * MB);
        let (new, dst) = (last.clone(), path.clone());
        let usual = std::mem::replace(&mut a.remote.stall, Duration::from_secs(2));
        let changing = async {
            arrived.recv().await.unwrap();
            fs::write(&dst, &new).unwrap();
        };
        let _ = tokio::join!(a.cycle(), changing);
        c.behave();
        a.remote.stall = usual; // a busy computer can take longer than that to send it all
        sync_all(&mut [&mut a, &mut b]).await;
        assert!(read(&b, "big.bin") == last);
    }
}

/// Everything the server gets: requests and what it keeps.
#[tokio::test]
async fn the_server_sees_nothing() {
    let (c, mut a, mut b) = pair(true).await;
    let seen = Arc::new(Mutex::new(String::new()));
    let log = seen.clone();
    c.intercept(move |server, req| {
        *log.lock().unwrap() += &format!("{req:?}");
        async move { Some(server.handle(req).await) }
    });
    let hash = crate::files::sha256(b"confidential");
    a.write("Taxes/Secret plan.txt", "confidential");
    a.write("Taxes/other.txt", "x");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("Taxes/Secret plan.txt=confidential; Taxes/other.txt=x");
    b.rename("Taxes/Secret plan.txt", "Taxes/SECRET plan.txt");
    b.rm("Taxes/other.txt");
    sync_all(&mut [&mut b, &mut a]).await;
    a.expect("Taxes/SECRET plan.txt=confidential");
    a.expect_trash("x");
    c.quiet(&mut [&mut a, &mut b]).await;

    let changes = c.store(|m| m.changes(0, 100).unwrap().changes);
    let all = format!("{}{changes:?}", seen.lock().unwrap()).to_lowercase();
    assert!(all.len() > 1000);
    for secret in ["taxes", "secret plan", "other", "confidential", &hash] {
        assert!(!all.contains(secret), "the server found out about {secret:?}");
    }
    c.stop().await;
    let mut left = vec![c.dir.to_path_buf()];
    while let Some(p) = left.pop() {
        if p.is_dir() {
            left.extend(fs::read_dir(p).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        let data = fs::read(&p).unwrap();
        for secret in [&b"Taxes"[..], b"taxes", b"lan.txt", b"confidential"] {
            assert!(!data.windows(secret.len()).any(|w| w == secret), "{} has {:?}", p.display(), String::from_utf8_lossy(secret));
        }
    }
}

/// Alters the pages of changes on their way to the devices.
fn alter(c: &Cloud, change: impl Fn(&mut Vec<Entry>) + Send + Sync + 'static) {
    let change = Arc::new(change);
    c.intercept(move |server, req| {
        let change = change.clone();
        async move {
            let changes = req.uri().path() == route::CHANGES;
            let res = server.handle(req).await;
            if !changes {
                return Some(res);
            }
            let data = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
            let mut page: rustbox_api::Changes = serde_json::from_slice(&data).unwrap();
            change(&mut page.changes);
            Some(text(200, serde_json::to_vec(&page).unwrap()))
        }
    });
}

#[tokio::test]
async fn a_server_that_lies_is_found_out() {
    let (c, mut a, mut b) = pair(true).await;
    a.write("a.txt", "one");
    a.write("b.txt", "two");
    sync_all(&mut [&mut a, &mut b]).await;
    a.write("a.txt", "three");
    a.sync().await;
    let lies: [fn(&mut Vec<Entry>); 6] = [
        |l| l[0].deleted = true,
        |l| l[0].version += 1,
        |l| l[0].is_dir = true,
        |l| l[0].sha256 = "ab".repeat(32),
        |l| l[0].path = "a".repeat(26),
        |l| l[0].sealed.clear(),
    ];
    for (i, lie) in lies.into_iter().enumerate() {
        alter(&c, move |l| {
            if !l.is_empty() {
                lie(l)
            }
        });
        b.cycle().await.expect_err(&format!("it believed lie {i}"));
        b.expect("a.txt=one; b.txt=two");
    }
    c.behave();
    b.sync().await;
    b.expect("a.txt=three; b.txt=two");

    // Another file's content, passed off as this one's.
    a.write("a.txt", "four");
    a.sync().await;
    let other = c.store(|m| m.changes(0, 10).unwrap().changes.into_iter().find(|e| e.version == 1).unwrap().path);
    c.intercept(move |server, req| {
        let (mut head, body) = req.into_parts();
        if head.method == Method::GET && head.uri.path() == route::CONTENT {
            head.uri = format!("{}?path={other}&parts=all", route::CONTENT).parse().unwrap();
        }
        async move { Some(server.handle(hyper::Request::from_parts(head, body)).await) }
    });
    b.sync().await;
    b.expect("a.txt=three; b.txt=two");
    assert_eq!(b.problems().len(), 1);
    c.settle().await;
}

#[tokio::test]
async fn a_device_with_another_key_is_refused() {
    let (c, mut a, _b) = pair(true).await;
    a.write("a.txt", "one");
    a.sync().await;
    for vault in [None, Some(Key::random())] {
        let dir = rustbox_testutil::dir();
        let cfg = crate::Config { dir: dir.to_path_buf(), vault, quiet: Duration::ZERO, ..a.config() };
        let mut wrong = crate::Syncer::open(cfg).await.unwrap();
        fs::write(dir.join("mine.txt"), "mine").unwrap();
        let (cycle, _guard) = wrong.start();
        let result = cycle.pull().await;
        assert!(matches!(&result, Err(e @ Fault::Server { .. }) if e.has_code(code::NEEDS_KEY)), "{result:?}");
        wrong.cycle().await.unwrap_err();
        assert_eq!(fs::read_dir(&*dir).unwrap().count(), 2, "something was downloaded");
    }
    assert_eq!(c.store(|m| m.changes(0, 10).unwrap().changes.len()), 1);
}

/// One deletes a folder while the other adds something several levels below.
#[tokio::test]
async fn a_deleted_folder_comes_back() {
    for sealed in [false, true] {
        let (c, mut a, mut b) = pair(sealed).await;
        a.write("x/y/z/1.txt", "1");
        a.write("x/y/2.txt", "2");
        sync_all(&mut [&mut a, &mut b]).await;
        a.rm("x");
        b.write("x/y/z/new.txt", "3");
        b.write("x/y/2.txt", "changed");
        sync_all(&mut [&mut a, &mut b]).await;
        a.expect("x/y/2.txt=changed; x/y/z/new.txt=3");
        b.expect("x/y/2.txt=changed; x/y/z/new.txt=3");
        c.quiet(&mut [&mut a, &mut b]).await;
        assert_eq!((a.problems(), b.problems()), (vec![], vec![]));
    }
}

/// So deep that the server couldn't store its name.
#[tokio::test]
async fn too_deep() {
    let (_c, mut a, mut b) = pair(true).await;
    a.write(&format!("{}/x.txt", vec!["d"; 160].join("/")), "1");
    a.write("ok.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect("ok.txt=1");
    assert!(a.problems().iter().any(|p| p.reason == "it's inside too many folders"), "{:?}", a.problems());
}

/// Headers of a download, as any device gets them.
#[tokio::test]
async fn whole_downloads_are_refused_when_sealed() {
    let (c, mut a, mut b) = pair(true).await;
    a.write("a.txt", "one");
    a.sync().await;
    c.intercept(|server, req| async move {
        let mut res = server.handle(req).await;
        res.headers_mut().remove(header::PARTS);
        Some(res)
    });
    b.sync().await;
    b.expect("");
    assert_eq!(b.problems().len(), 1);
    c.settle().await;
}

/// The two modes at once, and whatever the variable of the other tests says.
#[test]
fn random_operations_end_to_end() {
    std::thread::scope(|threads| {
        for i in 0..4u64 {
            threads.spawn(move || {
                for seed in (201..209).skip(i as usize).step_by(4) {
                    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                    runtime.block_on(random_operations(seed, seed % 2 == 0, true));
                }
            });
        }
    });
}

/// Replacing a file reads it only once if the server still has its version, and what is
/// replaced goes neither to the trash nor over what somebody just wrote.
#[tokio::test]
async fn replaced_files() {
    for sealed in [false, true] {
        let (c, mut a, mut b) = pair(sealed).await;
        let mut data = noise(12 * MB);
        a.write("big.bin", &data);
        a.write("small.txt", "one");
        sync_all(&mut [&mut a, &mut b]).await;
        let first = data.clone();
        let whole = Arc::new(AtomicUsize::new(0));
        let count = whole.clone();
        c.intercept(move |server, req| {
            // Without `version=`, it's asking for the new one; the first try has to be enough.
            let query = req.uri().query().unwrap_or_default().to_owned();
            if req.method() == Method::GET && req.uri().path() == route::CONTENT && !query.contains("version=") && query.contains("big") {
                count.fetch_add(1, Ordering::SeqCst);
            }
            async move { Some(server.handle(req).await) }
        });
        // Something moved from the end to the beginning, something new and something gone.
        data.rotate_right(4 * MB);
        data[6 * MB] ^= 1;
        data.truncate(11 * MB);
        a.write("big.bin", &data);
        a.write("small.txt", "two");
        sync_all(&mut [&mut a, &mut b]).await;
        assert!(read(&b, "big.bin") == data);
        if !sealed {
            assert_eq!(whole.load(Ordering::SeqCst), 1);
        }
        let kept = b.replaced();
        assert_eq!(kept.len(), 2, "{sealed}");
        assert!(kept.contains(&b"one".to_vec()) && kept.contains(&first));
        assert_eq!(fs::read_dir(b.full(crate::files::TRASH_DIR)).unwrap().count(), 0);

        // The server forgot the earlier version: it reads the file to find out.
        c.store(|m| m.purge_older(time::OffsetDateTime::now_utc() + time::Duration::DAY).unwrap());
        c.behave();
        for i in 1..3 {
            data[i * MB] ^= 1;
            a.write("big.bin", &data);
            a.sync().await;
            c.store(|m| m.purge_older(time::OffsetDateTime::now_utc() + time::Duration::DAY).unwrap());
            b.sync().await;
            assert!(read(&b, "big.bin") == data && b.problems().is_empty());
        }
    }
}

/// Somebody writes to the file while the next version is on its way.
#[tokio::test]
async fn an_edit_in_the_last_moment_is_kept() {
    for sealed in [false, true] {
        for same_time in [false, true] {
            let (c, mut a, mut b) = pair(sealed).await;
            let mut data = noise(12 * MB);
            a.write("big.bin", &data);
            sync_all(&mut [&mut a, &mut b]).await;
            let mut mine = data.clone();
            data[MB] ^= 1;
            a.write("big.bin", &data);
            a.sync().await;
            mine[9 * MB] ^= 1;
            let (path, edit) = (b.full("big.bin"), mine.clone());
            let once = Arc::new(AtomicBool::new(true));
            c.intercept(move |server, req| {
                // By then the old file is being read, or was already.
                if req.method() == Method::POST && req.uri().path() == route::CHUNKS && once.swap(false, Ordering::SeqCst) {
                    let before = fs::metadata(&path).unwrap().modified().unwrap();
                    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
                    std::io::Write::write_all(&mut file, &edit).unwrap();
                    if same_time {
                        file.set_modified(before).unwrap(); // some programs do that
                    }
                }
                async move { Some(server.handle(req).await) }
            });
            sync_all(&mut [&mut b, &mut a]).await;
            for p in [&a, &b] {
                assert!(read(p, "big.bin") == data, "{sealed} {same_time}");
                let copies: Vec<_> =
                    fs::read_dir(&*p.dir).unwrap().map(|e| e.unwrap()).filter(|e| e.file_name().to_string_lossy().contains("(conflict")).collect();
                assert_eq!(copies.len(), 1, "{sealed} {same_time}");
                assert!(fs::read(copies[0].path()).unwrap() == mine);
            }
        }
    }
}

/// A file too large to leave a copy behind with each change.
#[tokio::test]
async fn very_large_replaced_files_are_not_kept() {
    let (_c, mut a, mut b) = pair(false).await;
    let mut data = noise(MB).repeat(24);
    a.write("big.bin", &data);
    sync_all(&mut [&mut a, &mut b]).await;
    data[12 * MB] ^= 1;
    a.write("big.bin", &data);
    sync_all(&mut [&mut a, &mut b]).await;
    assert!(read(&b, "big.bin") == data);
    assert_eq!(b.replaced().len(), 0);
    a.rm("big.bin");
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(fs::read_dir(b.full(crate::files::TRASH_DIR)).unwrap().count(), 1, "what is deleted is always kept");
}
