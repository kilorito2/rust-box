//! Too much changing at once, which could be ransomware or a slip of the hand.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::cloud::{Cloud, Pc, sync_all};
use crate::{Answer, Phase, Syncer};

/// Two devices with 60 files, and the first one asks before sending too much.
async fn start() -> (Arc<Cloud>, Pc, Pc) {
    let c = Cloud::new().await;
    let (mut a, mut b) = (c.pc("pc1").await, c.pc("pc2").await);
    a.reopen_with(true).await;
    for i in 0..60 {
        a.write(&format!("d{}/{i}.txt", i % 3), format!("content {i}"));
    }
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(b.tree().len(), 60);
    (c, a, b)
}

/// What ransomware does: another content and another name.
fn scramble(a: &Pc, files: std::ops::Range<usize>) {
    for i in files {
        a.write(&format!("d{}/{i}.txt.locked", i % 3), format!("#$%{i}"));
        a.rm(&format!("d{}/{i}.txt", i % 3));
    }
}

#[tokio::test]
async fn stops_and_undoes_it() {
    let (_c, mut a, mut b) = start().await;
    let before = b.tree();
    scramble(&a, 0..50);
    for i in 50..60 {
        a.write(&format!("d{}/{i}.txt", i % 3), "written over");
    }
    sync_all(&mut [&mut a, &mut b]).await;
    let held = a.handle().status().held.unwrap();
    assert_eq!((held.changed, held.deleted, held.sent), (10, 50, 0));
    assert_eq!(b.tree(), before, "it reached the other device");

    a.reopen_with(true).await; // restarting isn't an answer
    sync_all(&mut [&mut a, &mut b]).await;
    assert!(a.handle().status().held.is_some());

    a.handle().answer(Answer::Undo);
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(a.handle().status().held, None);
    for (path, text) in &before {
        assert_eq!((a.tree().get(path), b.tree().get(path)), (Some(text), Some(text)), "{path}");
    }
    a.expect_trash("written over");
}

#[tokio::test]
async fn sends_it_if_it_was_on_purpose() {
    let (_c, mut a, mut b) = start().await;
    for d in ["d0", "d1", "d2"] {
        a.rm(d);
    }
    sync_all(&mut [&mut a, &mut b]).await;
    assert!(a.handle().status().held.is_some() && b.tree().len() == 60);
    a.handle().answer(Answer::Send);
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!((a.handle().status().held, b.tree().len()), (None, 0));
}

/// Tidying up loses nothing, so it doesn't bother anybody.
#[tokio::test]
async fn moving_is_not_losing() {
    let (_c, mut a, mut b) = start().await;
    for d in ["d0", "d1", "d2"] {
        fs::create_dir_all(a.dir.join("all")).unwrap();
        fs::rename(a.dir.join(d), a.dir.join("all").join(d)).unwrap();
    }
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(a.handle().status().held, None);
    assert!(b.tree().len() == 60 && b.tree().contains_key("all/d1/1.txt"));
}

#[tokio::test]
async fn slow_scrambling_stops_too() {
    let (_c, mut a, mut b) = start().await;
    for i in 0..5 {
        scramble(&a, i * 10..i * 10 + 10);
        sync_all(&mut [&mut a, &mut b]).await;
    }
    let held = a.handle().status().held.unwrap();
    assert!(held.sent < 40 && held.sent + held.deleted == 40 + 10, "{held:?}");
    assert!((60 - held.sent..=60).contains(&b.tree().keys().filter(|p| !p.ends_with(".locked")).count()));
}

/// The way it really runs, and as the panel sees it.
#[tokio::test]
async fn says_that_it_is_waiting() {
    let (_c, mut a, mut b) = start().await;
    scramble(&a, 0..60);
    let (handle, stop) = (a.handle(), CancellationToken::new());
    let until = |phase| {
        let handle = handle.clone();
        async move {
            let wait = async {
                while handle.status().phase != phase {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
            };
            timeout(Duration::from_secs(20), wait).await.expect("it didn't get there");
        }
    };
    let drive = async {
        until(Phase::Held).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!((handle.status().phase, handle.status().held.unwrap().deleted), (Phase::Held, 60));
        handle.answer(Answer::Undo);
        until(Phase::Ok).await;
        stop.cancel();
    };
    let syncer: &mut Syncer = &mut a;
    let (done, ()) = tokio::join!(syncer.run(stop.clone()), drive);
    done.unwrap();
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(b.tree().len(), 120, "nothing was lost");
}
