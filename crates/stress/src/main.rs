//! Puts the real program to the test: many files, random changes on both devices and
//! sudden kills. It only works inside `./sandbox`. With `-server`, the files are on a
//! server of their own, encrypted end to end, which is also killed.
//!
//! ```text
//! cargo run -p rustbox-stress -- -exe target/release/RustBox.exe -files 20000 -seconds 40
//! ```

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio, exit};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use rustbox_flags::Flags;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// One "device": the program with its own configuration, driven through its panel.
struct Machine {
    exe: PathBuf,
    home: PathBuf,
    dir: PathBuf,
    panel: String,
    key: String,
    process: Option<Child>,
}

impl Machine {
    fn start(&mut self) -> Result<()> {
        let file = self.home.join("panel.json");
        let _ = fs::remove_file(&file);
        let mut command = Command::new(&self.exe);
        command.arg("-home").arg(&self.home).args(["-panel", &self.panel, "-lan", "127.0.0.1", "-background", "-no-tray"]).stderr(Stdio::null());
        self.process = Some(command.spawn().context("open the program")?);
        for _ in 0..300 {
            if let Some(key) = fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()?["key"].as_str().map(str::to_owned)) {
                self.key = key;
                if self.get("state").is_ok() {
                    return Ok(());
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!("didn't start: look at {}", self.home.join("logs").display())
    }

    fn kill(&mut self) {
        if let Some(mut p) = self.process.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
    }

    fn get(&self, route: &str) -> Result<Value> {
        self.call("GET", route, "")
    }

    fn post(&self, route: &str, body: &Value) -> Result<Value> {
        self.call("POST", route, &body.to_string())
    }

    fn call(&self, method: &str, route: &str, body: &str) -> Result<Value> {
        let mut s = TcpStream::connect(&self.panel)?;
        s.set_read_timeout(Some(Duration::from_secs(60)))?;
        let (panel, key, length) = (&self.panel, &self.key, body.len());
        write!(s, "{method} /api/{route} HTTP/1.1\r\nHost: {panel}\r\nX-Rustbox-Panel: {key}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}")?;
        let mut answer = Vec::new();
        s.read_to_end(&mut answer)?;
        let split = answer.windows(4).position(|w| w == b"\r\n\r\n").context("unexpected response")?;
        let (head, data) = (&answer[..split], &answer[split + 4..]);
        let ok = head.starts_with(b"HTTP/1.1 200 ");
        // Without a length the body comes in chunks, whose sizes surround it.
        let chunked = String::from_utf8_lossy(head).to_ascii_lowercase().contains("transfer-encoding: chunked");
        let value: Value = if chunked { serde_json::from_slice(&join_chunks(data)?)? } else { serde_json::from_slice(data)? };
        ensure!(ok, "{}", value["error"].as_str().unwrap_or("unexpected response"));
        Ok(value)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A server without an interface.
struct Server {
    exe: PathBuf,
    data: PathBuf,
    port: u16,
    process: Option<Child>,
}

impl Server {
    /// Returns the link codes it was asked for.
    fn start(&mut self, codes: usize) -> Result<Vec<String>> {
        let mut command = Command::new(&self.exe);
        command.arg("-addr").arg(format!("127.0.0.1:{}", self.port)).arg("-data").arg(&self.data).args(["-codes", &codes.to_string()]);
        let mut process = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("open the server")?;
        let lines = BufReader::new(process.stdout.take().context("read the codes")?).lines();
        self.process = Some(process);
        let list = lines.take(codes).collect::<Result<Vec<_>, _>>()?;
        ensure!(list.len() == codes, "the server didn't start");
        Ok(list)
    }

    fn kill(&mut self) {
        if let Some(mut p) = self.process.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

fn join_chunks(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = data.windows(2).position(|w| w == b"\r\n").context("unexpected response")?;
        let size = usize::from_str_radix(std::str::from_utf8(&data[..end])?, 16)?;
        if size == 0 {
            return Ok(out);
        }
        out.extend(data.get(end + 2..end + 2 + size).context("the response was cut")?);
        data = data.get(end + 4 + size..).context("the response was cut")?;
    }
}

/// Each file's hash; folders get none.
fn tree(root: &Path) -> Result<HashMap<PathBuf, Option<[u8; 32]>>> {
    let (mut out, mut pending) = (HashMap::new(), vec![root.to_owned()]);
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_name() == ".rustbox" {
                continue;
            }
            let path = entry.path();
            let rel = path.strip_prefix(root)?.to_owned();
            if entry.file_type()?.is_dir() {
                pending.push(path);
                out.insert(rel, None);
            } else {
                out.insert(rel, Some(Sha256::digest(fs::read(&path)?).into()));
            }
        }
    }
    Ok(out)
}

fn compare(a: &Machine, b: &Machine) -> Result<()> {
    let (x, y) = (tree(&a.dir)?, tree(&b.dir)?);
    if let Some((p, _)) = x.iter().find(|(p, h)| y.get(*p) != Some(h)) {
        bail!("differs between the two devices: {}", p.display());
    }
    if let Some(p) = y.keys().find(|p| !x.contains_key(*p)) {
        bail!("extra on the second one: {}", p.display());
    }
    Ok(())
}

fn calm(m: &Machine) -> Result<()> {
    let sync = &m.get("state")?["sync"];
    let problems = sync["problems"].as_array().is_some_and(|p| !p.is_empty());
    ensure!(sync["phase"] == "ok" && !problems, "{}: {sync}", m.home.display());
    Ok(())
}

/// Waits for both to finish and match.
fn settle(a: &Machine, b: &Machine, limit: Duration) -> Result<()> {
    let start = Instant::now();
    loop {
        let result = calm(a).and_then(|()| calm(b)).and_then(|()| compare(a, b));
        match result {
            Err(e) if start.elapsed() > limit => return Err(e.context("they didn't end up the same")),
            Err(_) => thread::sleep(Duration::from_millis(300)),
            Ok(()) => return Ok(()),
        }
    }
}

/// May clash with the program: that's part of the test.
fn write(path: &Path, text: &str) {
    let _ = path.parent().map(fs::create_dir_all);
    let _ = fs::write(path, text);
}

fn main() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let (mut exe, mut server) = ("target/release/RustBox.exe".to_owned(), String::new());
    let (mut files, mut seconds, mut port, mut seed, mut keep) = ("20000".to_owned(), "40".to_owned(), "8290".to_owned(), (now as u64).to_string(), false);
    Flags::new()
        .text("exe", &mut exe, "program to test")
        .text("server", &mut server, "server without an interface, to keep the files there encrypted end to end")
        .text("files", &mut files, "initial files")
        .text("seconds", &mut seconds, "how long the random changes with kills last")
        .text("port", &mut port, "first panel port")
        .text("seed", &mut seed, "random seed")
        .switch("keep", &mut keep, "don't delete the test folder")
        .parse();
    let result = (|| {
        let sandbox = std::path::absolute(format!("sandbox/stress/{now}-{port}"))?;
        println!("folder: {} seed: {seed}", sandbox.display());
        let server = if server.is_empty() { None } else { Some(std::path::absolute(server)?) };
        run(&std::path::absolute(exe)?, server, &sandbox, files.parse()?, Duration::from_secs(seconds.parse()?), port.parse()?, seed.parse()?)?;
        if !keep {
            fs::remove_dir_all(&sandbox)?; // if it failed, it stays for inspection
        }
        anyhow::Ok(())
    })();
    if let Err(e) = result {
        eprintln!("FAILED: {e:#}");
        exit(1);
    }
    println!("All good.");
}

fn run(exe: &Path, server: Option<PathBuf>, sandbox: &Path, count: usize, length: Duration, port: u16, seed: u64) -> Result<()> {
    let mut rnd = StdRng::seed_from_u64(seed);
    let machine = |i: u16| Machine {
        exe: exe.to_owned(),
        home: sandbox.join(format!("config{i}")),
        dir: sandbox.join(format!("Device {i}")),
        panel: format!("127.0.0.1:{}", port + i),
        key: String::new(),
        process: None,
    };
    let mut pcs = [machine(1), machine(2)];
    let mut server = server.map(|exe| Server { exe, data: sandbox.join("server"), port: port + 3, process: None });
    for i in 0..count {
        let file = format!("group {}/sub {}/file {i}.txt", i % 40, i % 400);
        write(&pcs[0].dir.join(file), &format!("content {i}\n").repeat(rnd.random_range(0..200)));
    }
    let mut timer = Instant::now();
    let mut lap = |what: String| {
        println!("{what:<44} {:6.1} s", timer.elapsed().as_secs_f32());
        timer = Instant::now();
    };
    for m in &mut pcs {
        m.start()?;
    }
    let code = server.as_mut().map(|s| s.start(1)).transpose()?;
    link(&pcs[0], &pcs[1], code.as_ref().map(|c| c[0].as_str()))?;
    settle(&pcs[0], &pcs[1], Duration::from_secs(600))?;
    lap(format!("copy {count} files from one device to the other"));
    pcs[1].kill();
    pcs[1].start()?;
    settle(&pcs[0], &pcs[1], Duration::from_secs(60))?;
    lap("reopen and check everything".into());

    let (mut canary, mut kills, mut ops) = (HashMap::new(), 0, 0);
    let (start, mut next_kill) = (Instant::now(), Duration::from_secs(3));
    while start.elapsed() < length {
        let m = &mut pcs[rnd.random_range(0..2)];
        change(m, &mut rnd, ops, &mut canary);
        ops += 1;
        if start.elapsed() > next_kill {
            m.kill();
            kills += 1;
            thread::sleep(Duration::from_millis(rnd.random_range(0..800)));
            m.start()?;
            if let Some(s) = server.as_mut().filter(|_| rnd.random_range(0..2) == 0) {
                s.kill();
                s.start(0)?;
            }
            next_kill = start.elapsed() + Duration::from_millis(rnd.random_range(1500..4500));
        }
        thread::sleep(Duration::from_millis(rnd.random_range(0..60)));
    }
    lap(format!("{ops} random changes with {kills} kills"));
    settle(&pcs[0], &pcs[1], Duration::from_secs(180))?;
    lap("match again".into());
    for (rel, text) in &canary {
        let got = fs::read_to_string(pcs[1].dir.join(rel)).with_context(|| format!("lost {rel}"))?;
        ensure!(got == *text, "changed {rel}");
    }
    println!("{} untouchable files, all intact", canary.len());
    Ok(())
}

/// `code` is the one of the server, if the first device isn't the one that stores the files.
fn link(a: &Machine, b: &Machine, code: Option<&str>) -> Result<()> {
    if let Some(code) = code {
        a.post("setup", &json!({"role": "member", "dir": a.dir, "name": "one", "code": code}))?;
    } else {
        a.post("setup", &json!({"role": "host", "dir": a.dir, "name": "one"}))?;
        a.post("settings", &json!({"lan": true}))?;
    }
    let mut code = Err(anyhow!("no code"));
    for _ in 0..50 {
        code = a.post("invite", &json!({}));
        if code.is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    b.post("setup", &json!({"role": "member", "dir": b.dir, "name": "two", "code": code?["code"]}))?;
    for m in [a, b] {
        m.post("settings", &json!({"neverHold": true}))?; // nobody is here to answer
    }
    Ok(())
}

/// Does something random in the folder of a device.
fn change(m: &Machine, rnd: &mut StdRng, op: usize, canary: &mut HashMap<String, String>) {
    let path = m.dir.join(format!("random {}/f{}.txt", rnd.random_range(0..5), rnd.random_range(0..30)));
    match rnd.random_range(0..9) {
        0..=3 => write(&path, &format!("{op} {}\n", rnd.random::<u64>()).repeat(rnd.random_range(0..3000))),
        4 => {
            let _ = fs::remove_file(path);
        }
        5 => {
            let _ = fs::rename(path, m.dir.join(format!("random {}/moved {}.txt", rnd.random_range(0..5), rnd.random_range(0..30))));
        }
        6 => {
            let from = path.parent().unwrap_or(&m.dir);
            let _ = fs::rename(from, m.dir.join(format!("folder {}", rnd.random_range(0..4))));
        }
        7 => {
            // A few MB of which only a bit changes.
            let path = m.dir.join(format!("random {}/large {}.bin", rnd.random_range(0..5), rnd.random_range(0..2)));
            let mut data = fs::read(&path).unwrap_or_default();
            if data.len() < 2 << 20 {
                data = (0..rnd.random_range(1 << 18..1 << 20)).flat_map(|_| rnd.random::<u64>().to_le_bytes()).collect();
            }
            let at = rnd.random_range(0..data.len());
            data.splice(at..at, op.to_string().into_bytes());
            let _ = path.parent().map(fs::create_dir_all);
            let _ = fs::write(path, data);
        }
        _ => {
            // Nobody else touches it: it has to survive intact.
            let (rel, text) = (format!("untouchable/{op}.txt"), format!("unique {op}"));
            write(&m.dir.join(&rel), &text);
            canary.insert(rel, text);
        }
    }
}
