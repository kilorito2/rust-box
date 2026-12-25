use std::fs;
use std::time::Duration;

use super::*;

async fn wait_for(w: &mut Watcher, path: &str) {
    let found = async {
        while let Some(p) = w.events.recv().await {
            if p == path {
                return;
            }
        }
        panic!("the notifications ended");
    };
    tokio::time::timeout(Duration::from_secs(10), found).await.unwrap_or_else(|_| panic!("nobody reported {path:?}"));
}

#[tokio::test]
async fn reports_changes_at_any_level() {
    let dir = rustbox_testutil::dir();
    fs::create_dir_all(dir.join("a/ñ")).unwrap();
    let (folder, gone) = Folder::open(&dir, "pc1".into(), false).unwrap();
    let mut w = Watcher::new(&dir, Arc::new(folder)).unwrap();
    w.refresh().await;
    tokio::time::sleep(Duration::from_millis(200)).await; // until it's really watching
    fs::write(dir.join("a/ñ/x.txt"), "1").unwrap();
    wait_for(&mut w, "a/ñ/x.txt").await;
    fs::rename(dir.join("a"), dir.join("b")).expect("watching prevents renaming a folder");
    wait_for(&mut w, "b").await;
    w.refresh().await;
    fs::write(dir.join("b/ñ/y.txt"), "1").unwrap();
    wait_for(&mut w, "b/ñ/y.txt").await;
    fs::remove_file(dir.join("b/ñ/y.txt")).unwrap();
    wait_for(&mut w, "b/ñ/y.txt").await;

    drop(w);
    let released = tokio::time::timeout(Duration::from_secs(10), gone).await;
    assert!(released.expect("it still uses the folder").is_err());
}

/// With the queue full nothing breaks: there's already a cycle pending.
#[tokio::test]
async fn a_flood_of_changes() {
    let dir = rustbox_testutil::dir();
    let (folder, _gone) = Folder::open(&dir, "pc1".into(), false).unwrap();
    let mut w = Watcher::new(&dir, Arc::new(folder)).unwrap();
    w.refresh().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for i in 0..2000 {
        fs::write(dir.join(format!("{i} {}", "x".repeat(100))), "").unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    while w.events.try_recv().is_ok() {}
    fs::write(dir.join("last.txt"), "").unwrap();
    wait_for(&mut w, "last.txt").await;
}
