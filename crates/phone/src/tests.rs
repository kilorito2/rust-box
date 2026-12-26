use std::fs;

use qrcodegen::{QrCode, QrCodeEcc};
use rustbox_api::Invite;
use rustbox_host::Host;

use super::*;

fn ask(phone: &Phone, what: &str, ask: Value) -> Value {
    serde_json::from_str(&phone.call(what, &ask.to_string()).unwrap_or_else(|e| panic!("{what}: {e}"))).unwrap()
}

#[test]
fn links_and_works() {
    let dir = rustbox_testutil::dir();
    let host_rt = Runtime::new().unwrap();
    let (host, code) = host_rt.block_on(async {
        let host = Host::open(&dir.join("server")).await.unwrap();
        host.listen("127.0.0.1:0").await.unwrap();
        let code = host.invite(&["127.0.0.1".into()], &[]).await.unwrap();
        (host, code)
    });
    let phone = Phone::new().unwrap();
    assert_eq!(phone.call("list", "{}").unwrap_err(), "this phone isn't linked yet");
    assert!(phone.call("pair", r#"{"code":"RUST1","name":"My phone"}"#).unwrap_err().contains("code"));
    let session = ask(&phone, "pair", json!({ "code": format!(" {code}\n"), "name": "My phone" }));
    let home = dir.join("phone");
    let open = ask(&phone, "open", json!({ "session": session, "dir": home }));
    assert_eq!(open["name"], "My phone");

    fs::write(Path::new(open["outbox"].as_str().unwrap()).join("photo"), "data").unwrap();
    let name = ask(&phone, "tidy", json!({ "name": "12:30?.jpg" }))["name"].clone();
    assert_eq!(name, "12_30_.jpg");
    let path = format!("Photos/{}", name.as_str().unwrap());
    assert_eq!(ask(&phone, "send", json!({ "file": "photo", "path": path, "mtimeMs": 5000 }))["path"], path.as_str());
    let list = ask(&phone, "list", json!({ "path": "Photos" }));
    assert_eq!((&list["files"][0]["path"], &list["files"][0]["mtimeMs"]), (&json!(path), &json!(5000)));
    assert_eq!(ask(&phone, "list", json!({}))["files"][0]["isDir"], true);
    let got = ask(&phone, "fetch", json!({ "path": path }));
    assert_eq!(fs::read(got["file"].as_str().unwrap()).unwrap(), b"data");
    ask(&phone, "pin", json!({ "path": path, "on": true }));
    assert_eq!(ask(&phone, "kept", json!({}))["files"][0]["isPinned"], true);
    ask(&phone, "rename", json!({ "path": "Photos", "to": "Pictures" }));
    ask(&phone, "remove", json!({ "path": "Pictures" }));
    assert_eq!(ask(&phone, "trash", json!({}))["files"].as_array().unwrap().len(), 2, "each path has its own history");
    let status = ask(&phone, "status", json!({}));
    assert_eq!((&status["name"], &status["isSealed"], &status["fileCount"]), (&json!("My phone"), &json!(false), &json!(0)));

    // Opening it again is what happens every time the app starts.
    let session = ask(&phone, "session", json!({}));
    ask(&phone, "open", json!({ "session": session, "dir": home }));
    ask(&phone, "search", json!({ "text": "x" }));
    host_rt.block_on(host.close());
    assert_eq!(phone.call("list", "{}").unwrap_err(), rustbox_syncer::OFFLINE);
}

/// Draws a code as a camera would see it: large, on a gray background and with noise.
#[test]
fn reads_codes() {
    let invite = Invite::new(&[7; 32], &["192.168.100.200:47600".into(), "100.100.100.100:47600".into(), "home.example.net:47600".into()]);
    for text in [invite.to_string(), invite.with_vault([9; 32]).to_string()] {
        let code = QrCode::encode_text(&text, QrCodeEcc::Medium).unwrap();
        let (scale, margin) = (6, 40);
        let (width, height) = (usize::try_from(code.size()).unwrap() * scale + 2 * margin, usize::try_from(code.size()).unwrap() * scale + 3 * margin);
        let stride = width + 24;
        let mut gray = vec![0; stride * height];
        for y in 0..height {
            for x in 0..width {
                let at = |v: usize| (v as i32 - margin as i32).div_euclid(scale as i32);
                let level: u8 = if code.get_module(at(x), at(y)) { 50 } else { 190 };
                gray[y * stride + x] = level + ((x * 31 + y * 17) % 23) as u8;
            }
        }
        assert_eq!(read_code(&gray, width, height, stride).as_deref(), Some(text.as_str()));
        assert_eq!(read_code(&gray, width, height + 1, stride), None, "it's shorter than it says");
    }
    assert_eq!(read_code(&[128; 640 * 480], 640, 480, 640), None);
    assert_eq!(read_code(&[], 0, 0, 0), None);
}
