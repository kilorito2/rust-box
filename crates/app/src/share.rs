//! Links that a phone opens by scanning a code from the screen.

use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use qrcodegen::{QrCode, QrCodeEcc};
use serde::Serialize;
use serde_json::{Value, json};

use crate::core::{Core, Running, blocking};

/// A link that still works, as the panel lists it. Its address isn't here: it's only
/// shown when it's created.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    id: u64,
    path: String,
    is_taking: bool,
    minutes_left: u64,
}

impl Running {
    /// Empty if this device doesn't store the files or it isn't open.
    pub fn links(&self) -> Vec<Link> {
        let Ok(host) = self.host.try_read() else { return Vec::new() };
        let links = host.as_ref().map(|h| h.server.shared_links()).unwrap_or_default();
        let left = |until: Instant| until.saturating_duration_since(Instant::now()).as_secs().div_ceil(60);
        links.into_iter().map(|g| Link { id: g.id, path: g.path, is_taking: g.takes, minutes_left: left(g.until) }).collect()
    }
}

impl Core {
    /// Creates a link to something in the folder, or to send files to it.
    pub async fn share(self: Arc<Self>, path: String, takes: bool, minutes: i64) -> anyhow::Result<Value> {
        if self.view().is_some() {
            bail!("these files are encrypted end to end: only your devices can read them");
        }
        let (_run, host) = self.need_host().await?;
        let cfg = self.config();
        if !cfg.lan {
            bail!("other devices have to be allowed to connect first");
        }
        let port = host.port();
        let mut hosts: Vec<_> = self.addresses().await?.iter().map(|ip| format!("{ip}:{port}")).collect();
        hosts.extend(Some(cfg.public_host).filter(|h| !h.is_empty()));
        if hosts.is_empty() {
            bail!("this device isn't connected to any network");
        }
        let server = host.server.clone();
        let ttl = Duration::from_secs(u64::try_from(minutes).unwrap_or(0).saturating_mul(60));
        let (guest, secret) = blocking(move || server.share(&path, takes, ttl)).await?;
        let mut places = Vec::new();
        for host in hosts {
            let url = format!("https://{host}{}{secret}", rustbox_host::GUEST_PREFIX);
            places.push(json!({ "host": host, "url": url, "qr": qr(&url)? }));
        }
        Ok(json!({ "id": guest.id, "places": places }))
    }

    pub async fn unshare(self: Arc<Self>, id: i64) -> anyhow::Result<()> {
        let (_run, host) = self.need_host().await?;
        host.server.unshare(u64::try_from(id).unwrap_or(0));
        Ok(())
    }
}

/// A QR code as the panel draws it.
pub fn qr(text: &str) -> anyhow::Result<Value> {
    let (size, path) = draw(text)?;
    Ok(json!({ "size": size, "path": path }))
}

/// The side of a code and its dark squares, as the outline of an SVG drawing.
fn draw(text: &str) -> anyhow::Result<(i32, String)> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok().context("the address is too long for a code")?;
    let (side, mut path) = (code.size(), String::new());
    for y in 0..side {
        let mut x = 0;
        while x < side {
            let run = (x..side).take_while(|x| code.get_module(*x, y)).count();
            if run > 0 {
                let _ = write!(path, "M{x} {y}h{run}v1h-{run}z"); // writing to a String doesn't fail
            }
            x += i32::try_from(run).unwrap_or(side) + 1;
        }
    }
    Ok((side, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws the outline again on a grid and compares it with the code.
    #[test]
    fn draws_the_whole_code() {
        let text = "https://192.168.100.200:47600/s/0123456789abcdef0123456789abcdef01234567";
        let (side, path) = draw(text).unwrap();
        let code = QrCode::encode_text(text, QrCodeEcc::Medium).unwrap();
        let mut dark = std::collections::HashSet::new();
        for piece in path.split('M').skip(1) {
            let (at, rest) = piece.split_once('h').unwrap();
            let (x, y) = at.split_once(' ').unwrap();
            let (x, y): (i32, i32) = (x.parse().unwrap(), y.parse().unwrap());
            let run: i32 = rest.split_once('v').unwrap().0.parse().unwrap();
            dark.extend((x..x + run).map(|x| (x, y)));
        }
        for (x, y) in (0..side).flat_map(|y| (0..side).map(move |x| (x, y))) {
            assert_eq!(code.get_module(x, y), dark.contains(&(x, y)), "{x} {y}");
        }
    }
}
