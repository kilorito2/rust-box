use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde_json::Value;

use crate::panel::{Instance, KEY_HEADER};

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ANSWER: u64 = 1 << 20;

/// Talks to a program that is already open.
pub struct Remote(Instance);

impl Remote {
    /// Looks for an open program with that configuration.
    pub fn find(home: &Path) -> anyhow::Result<Remote> {
        let remote = Remote(Instance::read(home)?);
        remote.enter_url()?;
        Ok(remote)
    }

    /// Asks for an address that opens the panel.
    pub fn enter_url(&self) -> anyhow::Result<String> {
        let out = self.post("/api/code")?;
        Ok(out["url"].as_str().context("the open program answered something else")?.to_owned())
    }

    /// Asks it to close.
    pub fn quit(&self) -> anyhow::Result<()> {
        self.post("/api/quit").map(drop)
    }

    fn post(&self, route: &str) -> anyhow::Result<Value> {
        let answer = send(&self.0.addr, "POST", route, &[(KEY_HEADER, &self.0.key)], b"{}", TIMEOUT)?;
        if answer.status != 200 {
            bail!("the open program answered {}", answer.status);
        }
        Ok(serde_json::from_slice(&answer.body)?)
    }
}

pub struct Answer {
    pub status: u16,
    /// The headers, as they came.
    #[cfg_attr(not(test), allow(dead_code))]
    pub head: String,
    pub body: Vec<u8>,
}

/// A minimal HTTP request, without the async runtime: there may be none yet.
pub fn send(addr: &str, method: &str, route: &str, headers: &[(&str, &str)], body: &[u8], timeout: Duration) -> anyhow::Result<Answer> {
    let end = Instant::now() + timeout;
    let mut conn = TcpStream::connect_timeout(&addr.parse::<SocketAddr>()?, timeout)?;
    conn.set_write_timeout(Some(timeout))?;
    let mut request = format!("{method} {route} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    if !headers.iter().any(|(name, _)| *name == "Host") {
        request += &format!("Host: {addr}\r\n");
    }
    for (name, value) in headers {
        request += &format!("{name}: {value}\r\n");
    }
    conn.write_all(&[request.as_bytes(), b"\r\n", body].concat())?;

    let (mut data, mut chunk) = (Vec::new(), [0; 16 << 10]);
    loop {
        let left = end.checked_duration_since(Instant::now()).filter(|t| !t.is_zero()).context("it took too long to answer")?;
        conn.set_read_timeout(Some(left))?;
        let n = conn.read(&mut chunk)?;
        data.extend_from_slice(&chunk[..n]);
        if n == 0 || data.len() as u64 > MAX_ANSWER {
            break;
        }
    }
    parse(&data).context("incomplete answer")
}

fn parse(data: &[u8]) -> Option<Answer> {
    let split = data.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&data[..split]).into_owned();
    let status = head.strip_prefix("HTTP/1.")?.split(' ').nth(1)?.parse().ok()?;
    let length = head.lines().filter_map(|l| l.split_once(':')).find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
    let body = &data[split + 4..];
    let body = match length {
        Some((_, n)) => body.get(..n.trim().parse().ok()?)?,
        None => body,
    };
    Some(Answer { status, body: body.to_vec(), head })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        let go = parse(b"HTTP/1.1 200 OK\r\nContent-Type: x\r\ncontent-length: 2\r\n\r\n{}extra").unwrap();
        assert_eq!((go.status, go.body.as_slice()), (200, &b"{}"[..]));
        for bad in [
            "",
            "HTTP/1.1 200 OK\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}",
            "HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n{}",
            "SSH-2.0\r\n\r\n",
            "HTTP/1.1\r\n\r\n",
        ] {
            assert!(parse(bad.as_bytes()).is_none(), "{bad:?}");
        }
    }
}
