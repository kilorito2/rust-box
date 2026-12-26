//! Folders that a device doesn't keep. What matters most is that the others never lose
//! anything because of it.

use super::*;

/// Two devices with the same files, and what they have.
async fn full() -> (Arc<Cloud>, Pc, Pc) {
    let (c, mut a, mut b) = pair().await;
    for (path, text) in [("a.txt", "1"), ("Docs/b.txt", "2"), ("Docs/Big/c.txt", "3"), ("Docs/Big/In/d.txt", "4"), ("Bigger/e.txt", "5")] {
        a.write(path, text);
    }
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect(ALL);
    (c, a, b)
}

const ALL: &str = "Bigger/e.txt=5; Docs/Big/In/d.txt=4; Docs/Big/c.txt=3; Docs/b.txt=2; a.txt=1";
const LESS: &str = "Bigger/e.txt=5; Docs/b.txt=2; a.txt=1";

#[tokio::test]
async fn taken_out_and_brought_back() {
    let (c, mut a, mut b) = full().await;
    let before = c.store(|m| m.changes(0, 1).unwrap().latest_seq);
    b.skip(&["docs/big", "Docs/Big/In"]).await;
    sync_all(&mut [&mut b, &mut a]).await;
    b.expect(LESS);
    assert_eq!(b.dirs(), "Bigger Docs");
    a.expect(ALL);
    assert_eq!(b.replaced().len(), 2, "they are at hand for a while");
    assert!(b.core.lock().unwrap().leaving().is_empty());

    // Not even after starting again.
    b.skip(&["Docs/Big"]).await;
    sync_all(&mut [&mut b, &mut a]).await;
    b.expect(LESS);
    a.write("Docs/Big/new.txt", "6");
    a.write("Docs/Big/c.txt", "33");
    sync_all(&mut [&mut a, &mut b]).await;
    b.expect(LESS);

    b.skip(&[]).await;
    sync_all(&mut [&mut b, &mut a]).await;
    let all = "Bigger/e.txt=5; Docs/Big/In/d.txt=4; Docs/Big/c.txt=33; Docs/Big/new.txt=6; Docs/b.txt=2; a.txt=1";
    b.expect(all);
    a.expect(all);
    assert!(c.store(|m| m.changes(before, 100).unwrap().changes.iter().all(|e| !e.deleted)), "something was deleted");

    // Choosing it a second time works just the same.
    b.skip(&["Docs/Big"]).await;
    sync_all(&mut [&mut b, &mut a]).await;
    b.expect(LESS);
    a.expect(all);
}

#[tokio::test]
async fn what_was_not_sent_is_sent_first() {
    let (_c, mut a, mut b) = full().await;
    b.write("Docs/Big/c.txt", "changed here");
    b.write("Docs/Big/new.txt", "created here");
    b.write("Docs/Big/both.txt", "from B");
    a.write("Docs/Big/both.txt", "from A");
    a.write("Docs/Big/In/d.txt", "newer");
    a.sync().await;
    b.skip(&["Docs/Big"]).await;
    sync_all(&mut [&mut b, &mut a]).await;
    b.expect(LESS);
    a.expect_conflict("Docs/Big/both.txt", "from A", "pc2", "from B");
    let tree = a.tree();
    assert_eq!((&*tree["Docs/Big/c.txt"], &*tree["Docs/Big/new.txt"], &*tree["Docs/Big/In/d.txt"]), ("changed here", "created here", "newer"));
}

/// The person deletes the folder by hand, before or after choosing not to keep it.
#[tokio::test]
async fn deleting_it_by_hand_deletes_nothing_elsewhere() {
    let (_c, mut a, mut b) = full().await;
    b.syncer.take().unwrap().close().await;
    b.rm("Docs/Big");
    b.syncer = Some(Syncer::open(Config { skip: vec!["Docs/Big".into()], ..b.config() }).await.unwrap());
    sync_all(&mut [&mut b, &mut a]).await;
    a.expect(ALL);
    b.expect(LESS);

    // The one that holds it goes, except for what wasn't here.
    b.rm("Docs");
    sync_all(&mut [&mut b, &mut a]).await;
    a.expect("Bigger/e.txt=5; Docs/Big/In/d.txt=4; Docs/Big/c.txt=3; a.txt=1");
    b.expect("Bigger/e.txt=5; a.txt=1");
    assert_eq!(b.dirs(), "Bigger Docs");

    // An empty folder with its name, that comes and goes.
    b.mkdir("Docs/Big");
    sync_all(&mut [&mut b, &mut a]).await;
    b.rm("Docs/Big");
    sync_all(&mut [&mut b, &mut a]).await;
    a.expect("Bigger/e.txt=5; Docs/Big/In/d.txt=4; Docs/Big/c.txt=3; a.txt=1");
}

/// Once it was taken out, what somebody puts in it is synced like anything else.
#[tokio::test]
async fn new_files_in_it() {
    let (c, mut a, mut b) = full().await;
    b.skip(&["Docs/Big"]).await;
    sync_all(&mut [&mut b, &mut a]).await;
    b.write("Docs/Big/note.txt", "from B");
    sync_all(&mut [&mut b, &mut a]).await;
    assert_eq!(a.tree()["Docs/Big/note.txt"], "from B");
    b.expect(&LESS.replace("Docs/b.txt", "Docs/Big/note.txt=from B; Docs/b.txt"));
    a.write("Docs/Big/note.txt", "from A");
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!(b.tree()["Docs/Big/note.txt"], "from A");
    b.write("Docs/Big/c.txt", "same name");
    sync_all(&mut [&mut b, &mut a]).await;
    a.expect_conflict("Docs/Big/c.txt", "3", "pc2", "same name");
    b.rm("Docs/Big/note.txt");
    sync_all(&mut [&mut b, &mut a]).await;
    assert!(!a.tree().contains_key("Docs/Big/note.txt") && a.tree().contains_key("Docs/Big/In/d.txt"));
    c.quiet(&mut [&mut a, &mut b]).await;
}

/// Another device deletes or renames it.
#[tokio::test]
async fn the_others_go_on() {
    let (_c, mut a, mut b) = full().await;
    b.skip(&["Docs/Big"]).await;
    sync_all(&mut [&mut b, &mut a]).await;
    a.rename("Docs/Big", "Docs/Large");
    sync_all(&mut [&mut a, &mut b]).await;
    let want = "Bigger/e.txt=5; Docs/Large/In/d.txt=4; Docs/Large/c.txt=3; Docs/b.txt=2; a.txt=1";
    a.expect(want);
    b.expect(want);
}

/// Closing it at any point never makes the others lose anything, and it goes on later.
#[tokio::test]
async fn cut_short_at_any_point() {
    for cut in 0..6 {
        let (_c, mut a, mut b) = full().await;
        b.write("Docs/Big/new.txt", "6");
        b.skip(&["Docs"]).await;
        for _ in 0..cut {
            b.cycle().await.unwrap();
        }
        if cut % 2 == 0 {
            b.skip(&["Docs"]).await;
            sync_all(&mut [&mut b, &mut a]).await;
            b.expect("Bigger/e.txt=5; a.txt=1");
        } else {
            b.skip(&[]).await; // changed their mind
            sync_all(&mut [&mut b, &mut a]).await;
            b.expect(&a.tree().iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; "));
        }
        a.expect("Bigger/e.txt=5; Docs/Big/In/d.txt=4; Docs/Big/c.txt=3; Docs/Big/new.txt=6; Docs/b.txt=2; a.txt=1");
    }
}

/// A file that a program is using waits, without the rest waiting for it nor trying nonstop.
#[cfg(windows)]
#[tokio::test]
async fn a_file_in_use() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_c, mut a, mut b) = full().await;
    let used = fs::OpenOptions::new().read(true).share_mode(1).open(b.full("Docs/Big/c.txt")).unwrap();
    b.skip(&["Docs/Big"]).await;
    b.sync().await;
    b.expect("Bigger/e.txt=5; Docs/Big/c.txt=3; Docs/b.txt=2; a.txt=1");
    assert_eq!(b.problems().len(), 1);
    drop(used);
    b.sync().await;
    b.expect(LESS);
    a.sync().await;
    a.expect(ALL);
}
