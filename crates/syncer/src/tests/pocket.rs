//! A phone, next to a computer that has the whole folder.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use hyper::Method;
use rustbox_api::route;

use super::cloud::{Cloud, Pc};
use super::parts::noise;
use crate::{Pocket, View};

struct Phone {
    pocket: Pocket,
    dir: PathBuf,
}

async fn start(sealed: bool) -> (Arc<Cloud>, Pc, Phone) {
    let c = Cloud::new_as(sealed).await;
    let pc = c.pc("pc1").await;
    let dir = c.dir.join("phone");
    let phone = open(&c, &pc, dir);
    (c, pc, phone)
}

fn open(c: &Cloud, pc: &Pc, dir: PathBuf) -> Phone {
    let (client, token) = (pc.remote.client.clone(), pc.remote.token.clone());
    let view = match &c.vault {
        Some(key) => View::new(client, token, key.clone()),
        None => View::plain(client, token),
    };
    Phone { pocket: Pocket::open(view, &dir).unwrap(), dir }
}

impl Phone {
    async fn send(&self, data: &[u8], path: &str) -> anyhow::Result<String> {
        fs::write(self.pocket.outbox().join("1"), data).unwrap();
        let e = self.pocket.send("1", path, 1_700_000_000_000, 0).await?;
        assert_eq!(e.mtime, 1_700_000_000_000);
        Ok(e.path)
    }

    async fn read(&self, path: &str) -> Vec<u8> {
        fs::read(self.pocket.fetch(path).await.unwrap().1).unwrap()
    }

    fn files(&self) -> usize {
        fs::read_dir(self.dir.join("files")).unwrap().count()
    }
}

#[tokio::test]
async fn sends_without_replacing() {
    for sealed in [false, true] {
        let (_c, mut pc, phone) = start(sealed).await;
        assert_eq!(phone.send(b"one", "Photos/2026/a.jpg").await.unwrap(), "Photos/2026/a.jpg");
        assert_eq!(phone.send(b"one", "Photos/2026/a.jpg").await.unwrap(), "Photos/2026/a.jpg", "it was already there");
        assert_eq!(phone.send(b"two", "Photos/2026/A.jpg").await.unwrap(), "Photos/2026/A (2).jpg");
        let large = noise(5 << 20);
        assert_eq!(phone.send(&large, "large.bin").await.unwrap(), "large.bin");
        assert_eq!(phone.send(b"", "empty.txt").await.unwrap(), "empty.txt");
        assert!(phone.send(b"x", "../a").await.is_err());
        assert!(phone.pocket.send("../index.json", "a", 0, 0).await.is_err());
        pc.sync().await;
        let tree = pc.tree();
        assert_eq!((tree.len(), &*tree["Photos/2026/a.jpg"], &*tree["Photos/2026/A (2).jpg"]), (4, "one", "two"));
        assert_eq!(fs::read(pc.dir.join("large.bin")).unwrap(), large);
        assert!(phone.pocket.going().is_empty());

        // What was edited on the phone replaces only the version it came from.
        let version = phone.pocket.view.versions("empty.txt").await.unwrap().files[0].version;
        for (text, name) in [("edited", "empty.txt"), ("late", "empty (2).txt")] {
            fs::write(phone.pocket.outbox().join("1"), text).unwrap();
            assert_eq!(phone.pocket.send("1", "empty.txt", 0, version).await.unwrap().path, name);
        }
        assert_eq!((phone.read("empty.txt").await, phone.read("empty (2).txt").await), (b"edited".to_vec(), b"late".to_vec()));

        // What was deleted leaves its name free.
        pc.rm("large.bin");
        pc.sync().await;
        assert_eq!(phone.send(b"again", "large.bin").await.unwrap(), "large.bin");
    }
}

#[tokio::test]
async fn opens_and_keeps() {
    for sealed in [false, true] {
        let (c, mut pc, phone) = start(sealed).await;
        let mut large = noise(6 << 20);
        fs::write(pc.dir.join("large.bin"), &large).unwrap();
        pc.write("docs/a.txt", "1");
        pc.write("b.txt", "2");
        pc.sync().await;
        assert_eq!(phone.read("docs/a.txt").await, b"1");
        assert_eq!(phone.read("b.txt").await, b"2");
        assert_eq!(phone.read("large.bin").await, large);
        assert!(phone.pocket.fetch("nothing.txt").await.is_err());
        assert!(phone.pocket.fetch("docs").await.is_err());
        phone.pocket.pin("docs/a.txt", true).await.unwrap();

        // Only what changed travels.
        large[3 << 20] ^= 1;
        fs::write(pc.dir.join("large.bin"), &large).unwrap();
        pc.write("docs/a.txt", "new");
        pc.sync().await;
        c.traffic();
        assert_eq!(phone.read("large.bin").await, large);
        assert!(c.traffic() < 5 << 20, "it brought all of it again");
        assert_eq!(phone.pocket.refresh().await.unwrap(), 1);
        assert_eq!(phone.pocket.refresh().await.unwrap(), 0);
        assert_eq!(phone.files(), 3);

        // Without a connection, and after closing.
        c.stop().await;
        let phone = open(&c, &pc, phone.dir.clone());
        let (kept, at, fresh) = phone.pocket.fetch("docs/a.txt").await.unwrap();
        assert_eq!((fs::read(at).unwrap().as_slice(), fresh, kept.pinned), (&b"new"[..], false, true));
        phone.pocket.clear().unwrap();
        assert_eq!(phone.pocket.kept().iter().map(|k| k.path.as_str()).collect::<Vec<_>>(), ["docs/a.txt"]);
        assert_eq!(phone.files(), 1);
        c.start("rustbox.db");
        pc.rm("docs");
        pc.sync().await;
        assert_eq!(phone.pocket.refresh().await.unwrap(), 1);
        assert_eq!((phone.pocket.kept().len(), phone.files()), (0, 0));
    }
}

#[tokio::test]
async fn organizes() {
    for sealed in [false, true] {
        let (c, mut pc, phone) = start(sealed).await;
        for path in ["trip/day 1/a.jpg", "trip/b.jpg", "other.txt"] {
            pc.write(path, path);
        }
        pc.sync().await;
        let pocket = &phone.pocket;
        pocket.pin("trip/b.jpg", true).await.unwrap();
        pocket.rename("trip", "Holidays/Trip").await.unwrap();
        assert_eq!(pocket.kept()[0].path, "Holidays/Trip/b.jpg");
        assert_eq!(phone.read("Holidays/Trip/b.jpg").await, b"trip/b.jpg");
        assert!(pocket.rename("other.txt", "Holidays").await.is_err(), "it replaced something");
        assert!(pocket.rename("Holidays", "Holidays/x").await.is_err());
        pocket.rename("other.txt", "OTHER.txt").await.unwrap();
        pocket.make_folder("New/Inside").await.unwrap();
        assert!(pocket.make_folder("new").await.is_err());
        pc.sync().await;
        assert_eq!(pc.tree().into_keys().collect::<Vec<_>>(), ["Holidays/Trip/b.jpg", "Holidays/Trip/day 1/a.jpg", "OTHER.txt"]);
        assert!(pc.dir.join("New/Inside").is_dir());

        pocket.remove("holidays").await.unwrap();
        assert!(pocket.kept().is_empty());
        pc.sync().await;
        assert_eq!(pc.tree().into_keys().collect::<Vec<_>>(), ["OTHER.txt"]);
        let trash = pocket.view.trash().await.unwrap().files;
        let gone = trash.iter().find(|e| e.path == "Holidays/Trip/b.jpg").unwrap();
        pocket.view.restore(&gone.path, pocket.view.versions(&gone.path).await.unwrap().files.iter().find(|v| !v.deleted).unwrap().version).await.unwrap();
        assert_eq!(phone.read("Holidays/Trip/b.jpg").await, b"trip/b.jpg");
        assert_eq!(pocket.view.search("B.JPG").await.unwrap().files.len(), 1);
        drop(c);
    }
}

#[tokio::test]
async fn a_cut_upload_can_be_tried_again() {
    let (c, pc, phone) = start(true).await;
    c.intercept(|server, req| async move {
        if req.method() == Method::PUT && req.uri().path() == route::CONTENT {
            return None;
        }
        Some(server.handle(req).await)
    });
    fs::write(phone.pocket.outbox().join("1"), "photo").unwrap();
    assert!(phone.pocket.send("1", "a.jpg", 0, 0).await.is_err());
    let phone = open(&c, &pc, phone.dir.clone());
    c.behave();
    assert_eq!(phone.pocket.send("1", "a.jpg", 0, 0).await.unwrap().path, "a.jpg");
}
