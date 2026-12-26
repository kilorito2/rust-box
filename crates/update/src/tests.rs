use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Mutex;

use http_body_util::Full;
use hyper::server::conn::http1 as server;
use hyper::service::service_fn;
use tokio::net::TcpListener;

use super::*;

/// Pages by path. A text that starts with "->" sends somewhere else.
async fn serve(pages: &[(&str, &[u8])]) -> Source {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let pages: HashMap<String, Vec<u8>> = pages.iter().map(|(path, data)| ((*path).to_owned(), data.to_vec())).collect();
    let (pages, base) = (Arc::new(pages), url.clone());
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (pages, base) = (pages.clone(), base.clone());
            let answer = service_fn(move |req: Request<Incoming>| {
                let (page, base) = (pages.get(req.uri().path()).cloned(), base.clone());
                async move {
                    let (status, body, to) = match page {
                        None => (404, Vec::new(), String::new()),
                        Some(data) if data.starts_with(b"->") => (302, Vec::new(), base + &String::from_utf8_lossy(&data[2..])),
                        Some(data) => (200, data, String::new()),
                    };
                    Ok::<_, Infallible>(Response::builder().status(status).header(header::LOCATION, to).body(Full::new(Bytes::from(body))).unwrap())
                }
            });
            tokio::spawn(server::Builder::new().serve_connection(TokioIo::new(tcp), answer));
        }
    });
    Source::local(&url)
}

fn release(tag: &str, how: &str) -> String {
    let files = if how.contains("empty") { String::new() } else { format!(r#"{{"name":"{PROGRAM}"}},{{"name":"{SUMS}"}}"#) };
    format!(r#"{{"tag_name":"{tag}","draft":{},"prerelease":{},"assets":[{files}],"other":1}}"#, how.contains("draft"), how.contains("beta"))
}

#[tokio::test]
async fn which_one_is_newest() {
    let list = [
        ("v0.9.0", "beta"),
        ("v0.14.0", "beta"),
        ("v0.13.1", "beta"),
        ("v9.0.0", "draft"),
        ("v8.0.0", "empty"),
        ("v7", ""),
        ("v7.0.0-rc1", ""),
        ("7.0.0", ""),
        ("v+7.0.0", ""),
    ];
    let list = list.map(|(tag, how)| release(tag, how)).join(",");
    let source = serve(&[("/list", format!("[{list}]").as_bytes())]).await;
    for (current, want) in [("0.13.0", Some("0.14.0")), ("0.14.0", None), ("0.15.0", None), ("0.2.0", Some("0.14.0")), ("1.0.0", None)] {
        assert_eq!(source.newest(current).await.unwrap().as_deref(), want, "{current}");
    }
    assert!(source.page("0.14.0").ends_with("/tag/v0.14.0"));
    let list = [release("v1.2.0", ""), release("v2.0.0", "beta"), release("v1.10.0", "")].join(",");
    let source = serve(&[("/list", format!("[{list}]").as_bytes())]).await;
    assert_eq!(source.newest("1.2.0").await.unwrap().as_deref(), Some("1.10.0"), "without the betas");
    assert_eq!(source.newest("0.5.0").await.unwrap().as_deref(), Some("2.0.0"));

    let source = serve(&[("/list", b"<html>")]).await;
    assert!(source.newest("0.1.0").await.unwrap_err().to_string().contains("unexpected"));
    let source = serve(&[("/list", b"->/list")]).await;
    assert!(source.newest("0.1.0").await.unwrap_err().to_string().contains("circles"));
    let nobody = Source::local("http://127.0.0.1:9");
    assert!(nobody.newest("0.1.0").await.unwrap_err().to_string().contains("couldn't reach"));
}

#[tokio::test]
async fn brings_it_whole_or_not_at_all() {
    let dir = rustbox_testutil::dir();
    let program: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    let sum = data_encoding::HEXLOWER.encode(&Sha256::digest(&program));
    let good = format!("{}  LICENSES.txt\n{sum}  {PROGRAM}\n", "0".repeat(64));
    let other = format!("{}  {PROGRAM}\n", "0".repeat(64));
    let at = |v: &str, name: &str| format!("/files/download/v{v}/{name}");
    let source = serve(&[
        (&at("1.0.0", SUMS), good.as_bytes()),
        (&at("1.0.0", PROGRAM), b"->/elsewhere"),
        ("/elsewhere", &program),
        (&at("2.0.0", SUMS), other.as_bytes()),
        (&at("2.0.0", PROGRAM), &program),
        (&at("3.0.0", SUMS), b"nothing"),
        (&at("4.0.0", SUMS), good.as_bytes()),
    ])
    .await;
    let seen = Mutex::new(Vec::new());
    let done = source.download("1.0.0", &dir.join("new"), &|p| seen.lock().unwrap().push(p)).await.unwrap();
    assert_eq!(std::fs::read(&done).unwrap(), program);
    let seen = seen.into_inner().unwrap();
    assert!(seen.is_sorted() && seen.last() == Some(&1.0), "{seen:?}");

    for (version, why) in [("2.0.0", "damaged"), ("3.0.0", "how to check"), ("4.0.0", "404"), ("5.0.0", "404")] {
        let err = source.download(version, &dir.join(version), &|_| {}).await.unwrap_err().to_string();
        assert!(err.contains(why), "{version}: {err}");
        assert_eq!(std::fs::read_dir(dir.join(version)).map_or(0, Iterator::count), 0, "{version} left something behind");
    }
}

#[tokio::test]
async fn only_from_github() {
    let source = Source::default();
    for url in ["http://github.com/x", "https://example.com/x", "https://github.com.example.com/x", "https://evilgithubusercontent.com/x"] {
        assert!(source.ask(&url.parse().unwrap()).await.unwrap_err().to_string().contains("isn't GitHub"), "{url}");
    }
}

/// The real thing. It needs the Internet, so it only runs when asked for.
#[tokio::test]
#[ignore = "it needs the Internet"]
async fn the_real_one() {
    let (source, dir) = (Source::default(), rustbox_testutil::dir());
    let newest = source.newest("0.1.0").await.unwrap().unwrap();
    println!("newest: {newest}, {}", source.page(&newest));
    let done = source.download(&newest, &dir, &|_| {}).await.unwrap();
    assert!(std::fs::read(done).unwrap().starts_with(b"MZ"));
}
