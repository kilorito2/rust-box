//! What the interface shows when the server can't read the files.

use std::sync::Arc;

use http_body_util::BodyExt;
use rustbox_api::{FileList, Invite, code, route};
use rustbox_vault::Key;

use super::cloud::{Cloud, Pc, sync_all, text};
use super::parts::noise;
use crate::view::{OFFLINE, View};

async fn start() -> (Arc<Cloud>, Pc, View) {
    let c = Cloud::new_as(true).await;
    let a = c.pc("pc1").await;
    let view = View::new(a.remote.client.clone(), a.remote.token.clone(), c.vault.clone().unwrap());
    (c, a, view)
}

fn names(list: &FileList) -> String {
    list.files.iter().map(|e| e.path.as_str()).collect::<Vec<_>>().join(" ")
}

async fn content(view: &View, path: &str, version: i64) -> anyhow::Result<Vec<u8>> {
    let (size, body) = view.content(path, version).await?;
    let data = body.collect().await?.to_bytes().to_vec();
    assert_eq!(size, data.len() as u64);
    Ok(data)
}

#[tokio::test]
async fn lists_and_searches() {
    let (c, mut a, view) = start().await;
    assert_eq!(names(&view.list("").await.unwrap()), "");
    for path in ["Zeta/Deep/plan.txt", "Zeta/b.txt", "año.txt", "Beta.txt"] {
        a.write(path, path);
    }
    a.sync().await;
    assert_eq!(names(&view.list("").await.unwrap()), "Zeta año.txt Beta.txt");
    assert_eq!(names(&view.list("zeta").await.unwrap()), "Zeta/Deep Zeta/b.txt");
    assert_eq!(names(&view.list("nothing").await.unwrap()), "");
    assert_eq!(names(&view.search("ETA").await.unwrap()), "Zeta Zeta/Deep Beta.txt Zeta/b.txt Zeta/Deep/plan.txt");
    a.write("beta 2.txt", "x");
    a.rm("Zeta");
    a.sync().await;
    assert_eq!(names(&view.search("ETA").await.unwrap()), "beta 2.txt Beta.txt", "the search is out of date");
    let entry = &view.list("").await.unwrap().files[0];
    assert_eq!((entry.path.as_str(), entry.size, entry.sealed.as_str()), ("año.txt", 8, ""));

    let status = view.status().await.unwrap();
    assert_eq!((status.file_count, status.activity.len()), (3, 7));
    assert!(status.activity.iter().any(|e| e.path == "Zeta/b.txt" && e.deleted));
    assert_eq!(view.history(&[("days", "7"), ("offset", "0")]).await.unwrap()["rows"].as_array().unwrap().len(), 1);

    // A server put back from an old copy, or another one at the same address.
    c.stop().await;
    c.start("other.db");
    a.relink();
    let mut view = view;
    view.remote.token = a.remote.token.clone();
    assert_eq!(names(&view.search("eta").await.unwrap()), "");
}

#[tokio::test]
async fn large_folders() {
    let (_c, mut a, view) = start().await;
    for i in 0..2050 {
        a.write(&format!("many/{i:04}.txt"), "x");
    }
    a.write("other.txt", "x");
    a.sync().await;
    let list = view.list("Many").await.unwrap();
    assert_eq!((list.files.len(), list.more), (2000, true));
    assert_eq!((list.files[0].path.as_str(), list.files[1999].path.as_str()), ("many/0000.txt", "many/1999.txt"));
}

#[tokio::test]
async fn downloads() {
    let (c, mut a, view) = start().await;
    let mut big = noise(9 << 20);
    big.extend(vec![0; 20 << 20]); // the same chunk several times
    big.extend_from_slice(b"end");
    a.write("d/big.bin", &big);
    a.write("empty.txt", "");
    a.write("v.txt", "one");
    a.sync().await;
    a.write("v.txt", "three");
    a.sync().await;
    assert!(content(&view, "D/BIG.bin", 0).await.unwrap() == big);
    assert_eq!(content(&view, "empty.txt", 0).await.unwrap(), b"");
    assert_eq!(content(&view, "v.txt", 0).await.unwrap(), b"three");
    assert_eq!(content(&view, "v.txt", 1).await.unwrap(), b"one");
    assert_eq!(content(&view, "no.txt", 0).await.unwrap_err().to_string(), "not found");
    assert!(content(&view, "d", 0).await.is_err());

    // The person cancels it halfway.
    let (_, mut body) = view.content("d/big.bin", 0).await.unwrap();
    body.frame().await.unwrap().unwrap();
    drop(body);

    // A server that hands over the right chunks in another order.
    c.intercept(|server, req| async move {
        if req.uri().path() != route::CONTENT {
            return Some(server.handle(req).await);
        }
        let (head, body) = server.handle(req).await.into_parts();
        let mut data = body.collect().await.unwrap().to_bytes().to_vec();
        let (first, second) = data[4..].split_at_mut(32);
        first.swap_with_slice(&mut second[..32]);
        Some(hyper::Response::from_parts(head, http_body_util::Full::new(data.into()).map_err(|never| match never {}).boxed_unsync()))
    });
    let (size, body) = view.content("d/big.bin", 0).await.unwrap();
    assert_eq!(size, big.len() as u64);
    assert!(body.collect().await.is_err(), "it passed for complete");
    c.behave();
    c.settle().await;
}

#[tokio::test]
async fn versions_and_trash() {
    let (c, mut a, view) = start().await;
    a.write("Docs/In/a.txt", "one");
    a.write("b.txt", "b");
    a.sync().await;
    a.write("Docs/In/a.txt", "three");
    a.sync().await;
    let versions = view.versions("docs/in/A.TXT").await.unwrap().files;
    assert_eq!(versions.iter().map(|e| (e.version, e.size)).collect::<Vec<_>>(), [(2, 5), (1, 3)]);
    assert_eq!(view.restore("Docs/In/a.txt", 1).await.unwrap().version, 3);
    a.sync().await;
    a.expect("Docs/In/a.txt=one; b.txt=b");
    assert!(view.restore("Docs/In/a.txt", 9).await.is_err());

    // Its folders have to come back too.
    a.rm("Docs");
    a.rm("b.txt");
    a.sync().await;
    let trash = view.trash().await.unwrap();
    assert_eq!(trash.files.len(), 2);
    let gone = trash.files.iter().find(|e| e.path == "Docs/In/a.txt").unwrap();
    assert_eq!(content(&view, &gone.path, gone.version).await.unwrap(), b"one");
    view.restore(&gone.path, gone.version).await.unwrap();
    a.sync().await;
    a.expect("Docs/In/a.txt=one");
    assert_eq!(a.problems(), vec![]);

    assert_eq!(names(&view.trash().await.unwrap()), "b.txt");
    view.empty_trash("b.txt").await.unwrap();
    assert_eq!(names(&view.trash().await.unwrap()), "");
    assert_eq!(view.empty_trash("").await.unwrap(), 0);
    c.quiet(&mut [&mut a]).await;
}

#[tokio::test]
async fn devices() {
    let (c, mut a, view) = start().await;
    let mut b = c.pc("pc2").await;
    a.write("a.txt", "1");
    sync_all(&mut [&mut a, &mut b]).await;
    let invite: Invite = view.invite(&["10.0.0.1:1".into()], &"ab".repeat(32)).await.unwrap().parse().unwrap();
    assert_eq!((invite.vault.as_ref(), &invite.hosts[0][..]), (Some(c.vault.as_ref().unwrap().bytes()), "10.0.0.1:1"));
    assert!(invite.matches(&[0xab; 32]));
    let check = rustbox_vault::Vault::new(c.vault.clone().unwrap()).check();
    c.store(|m| m.redeem(&invite.secret_text(), "pc3", &check)).unwrap();
    assert!(view.invite(&[], "xx").await.is_err());

    let list = view.status().await.unwrap().devices;
    assert_eq!(list.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["pc1", "pc2", "pc3"]);
    view.unlink(list[1].id).await.unwrap();
    assert!(matches!(b.cycle().await, Err(crate::Error::Unlinked)));
    assert_eq!(view.unlink(list[0].id).await.unwrap_err().to_string(), "this device can't be unlinked from itself");
}

#[tokio::test]
async fn failures() {
    let (c, mut a, view) = start().await;
    a.write("a.txt", "1");
    a.write("b.txt", "2");
    a.sync().await;
    let wrong = View::new(a.remote.client.clone(), a.remote.token.clone(), Key::random());
    assert!(wrong.list("").await.is_err());
    // It answers with the versions of another file.
    let other = view.remote.at("b.txt").unwrap();
    c.intercept(move |server, req| {
        let (mut head, body) = req.into_parts();
        if head.uri.path() == route::VERSIONS {
            head.uri = format!("{}?path={other}", route::VERSIONS).parse().unwrap();
        }
        async move { Some(server.handle(hyper::Request::from_parts(head, body)).await) }
    });
    assert!(view.versions("a.txt").await.is_err() && view.restore("a.txt", 1).await.is_err());
    c.intercept(|_, _| async { Some(text(500, format!(r#"{{"error":{{"code":"{}","message":"it broke"}}}}"#, code::INTERNAL))) });
    assert_eq!(view.list("").await.unwrap_err().to_string(), "it broke");
    c.intercept(|_, _| async { None });
    assert_eq!(view.list("").await.unwrap_err().to_string(), OFFLINE);
}

/// The server can't put back what it can't read, so the device does it.
#[tokio::test]
async fn back_to_a_moment() {
    let (c, mut a, view) = start().await;
    let mut b = c.pc("pc2").await;
    for (path, text) in [("Docs/a.txt", "one"), ("Docs/In/b.txt", "bee"), ("swap", "a file"), ("other.txt", "x")] {
        a.write(path, text);
    }
    sync_all(&mut [&mut a, &mut b]).await;
    let then = a.tree();
    let to = view.moment(&[]).await.unwrap().upto;
    a.write("Docs/a.txt", "scrambled");
    a.rm("Docs/In");
    a.rm("swap");
    a.write("swap/inside.txt", "now a folder");
    a.write("other.txt", "y");
    a.write("Docs/new.txt", "new");
    sync_all(&mut [&mut a, &mut b]).await;
    let after = b.tree();

    let moment = view.moment(&[("to", &to.to_string()), ("folder", "docs")]).await.unwrap();
    let totals = &moment.totals;
    assert_eq!((totals.recovered, totals.reverted, totals.removed, totals.lost), (1, 1, 1, 0));
    assert!(moment.differences.iter().all(|d| d.now.path.starts_with("Docs/") && d.now.sealed.is_empty()));
    let seen = view.moment(&[("to", &to.to_string())]).await.unwrap();
    let done = view.go_back(to, seen.upto, "").await.unwrap();
    assert_eq!(done.totals, seen.totals);
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!((a.tree(), b.tree()), (then.clone(), then));

    view.go_back(done.before, done.after, "").await.unwrap();
    sync_all(&mut [&mut a, &mut b]).await;
    assert_eq!((a.tree(), b.tree()), (after.clone(), after), "undone");
}
