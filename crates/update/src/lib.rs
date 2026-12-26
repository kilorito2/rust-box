//! Looks for a newer version and brings it, only when the person asks. It's the one part of
//! the program that talks to somebody else's computer: the page of the releases.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::{Request, Response, StatusCode, Uri, header};
use hyper_util::rt::TokioIo;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

const REPOSITORY: &str = "kilorito2/rust-box";
const SUMS: &str = "SHA256SUMS.txt";

/// Without news for this long, the other end is gone.
const PATIENCE: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 5;
const MAX_LIST: usize = 8 << 20;
const MAX_SUMS: usize = 64 << 10;
/// The program is a tenth of this.
const MAX_PROGRAM: u64 = 200 << 20;

/// The name of this program among the files of a release.
pub const PROGRAM: &str = if cfg!(target_arch = "aarch64") { "RustBox-arm64.exe" } else { "RustBox.exe" };

/// Where the releases are.
#[derive(Clone, Debug)]
pub struct Source {
    list: String,
    files: String,
    /// Only tests do without encryption.
    plain: bool,
}

impl Default for Source {
    fn default() -> Source {
        Source {
            list: format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=30"),
            files: format!("https://github.com/{REPOSITORY}/releases"),
            plain: false,
        }
    }
}

type Version = (u32, u32, u32);

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
}

fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.').map(|n| if n.bytes().all(|b| b.is_ascii_digit()) { n.parse().ok() } else { None });
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

impl Source {
    /// One that tests run on this computer.
    pub fn local(url: &str) -> Source {
        Source { list: format!("{url}/list"), files: format!("{url}/files"), plain: true }
    }

    /// The page where the person can see what is new in a version.
    pub fn page(&self, version: &str) -> String {
        format!("{}/tag/v{version}", self.files)
    }

    /// The newest version, if it's newer than `current`.
    pub async fn newest(&self, current: &str) -> anyhow::Result<Option<String>> {
        let current = version(current).context("this version has no number")?;
        let list = self.read(&self.list, MAX_LIST).await?;
        let list: Vec<Release> = serde_json::from_slice(&list).context("unexpected response from the page of the releases")?;
        let has = |r: &Release, name| r.assets.iter().any(|a| a.name == name);
        let newest = list
            .iter()
            // While this one is a beta, the others are too.
            .filter(|r| !r.draft && (!r.prerelease || current.0 == 0) && has(r, PROGRAM) && has(r, SUMS))
            .filter_map(|r| version(r.tag_name.strip_prefix('v')?))
            .max();
        Ok(newest.filter(|v| *v > current).map(|(a, b, c)| format!("{a}.{b}.{c}")))
    }

    /// Brings the program of a version to `dir` and checks that it's whole. `progress`
    /// hears how much of it is here, from 0 to 1.
    pub async fn download(&self, version: &str, dir: &Path, progress: &(dyn Fn(f64) + Send + Sync)) -> anyhow::Result<PathBuf> {
        let at = format!("{}/download/v{version}", self.files);
        let sums = self.read(&format!("{at}/{SUMS}"), MAX_SUMS).await?;
        let sums = String::from_utf8_lossy(&sums);
        let want = sums.lines().filter_map(|l| l.split_once("  ")).find(|(_, name)| *name == PROGRAM).map(|(sum, _)| sum.to_ascii_lowercase());
        let want = want.context("the release doesn't say how to check the program")?;

        let mut res = self.get(&format!("{at}/{PROGRAM}")).await?;
        let total = res.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        if total.is_some_and(|n| n > MAX_PROGRAM) {
            bail!("the file is too large to be the program");
        }
        fs::create_dir_all(dir).await?;
        // The name can't be the final one until it was checked.
        let (temp, done) = (dir.join("download.tmp"), dir.join("RustBox.exe"));
        let mut file = fs::File::create(&temp).await.with_context(|| format!("write in {}", dir.display()))?;
        let (mut sha, mut got) = (Sha256::new(), 0u64);
        let result: anyhow::Result<()> = async {
            while let Some(data) = piece(&mut res).await? {
                got += data.len() as u64;
                if got > MAX_PROGRAM {
                    bail!("the file is too large to be the program");
                }
                sha.update(&data);
                file.write_all(&data).await.context("save the program")?;
                if let Some(total) = total.filter(|n| *n > 0) {
                    progress((got as f64 / total as f64).min(1.0));
                }
            }
            file.sync_all().await.context("save the program")?;
            if data_encoding::HEXLOWER.encode(&sha.finalize()) != want {
                bail!("the program arrived damaged: try again");
            }
            Ok(())
        }
        .await;
        drop(file);
        let result = match result {
            Ok(()) => fs::rename(&temp, &done).await.context("save the program"),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            let _ = fs::remove_file(&temp).await;
            return Err(e);
        }
        Ok(done)
    }

    /// A whole answer, if it isn't larger than `max`.
    async fn read(&self, url: &str, max: usize) -> anyhow::Result<Vec<u8>> {
        let mut res = self.get(url).await?;
        let mut all = Vec::new();
        while let Some(data) = piece(&mut res).await? {
            all.extend_from_slice(&data);
            if all.len() > max {
                bail!("unexpected response from the page of the releases");
            }
        }
        Ok(all)
    }

    async fn get(&self, url: &str) -> anyhow::Result<Response<Incoming>> {
        let mut url: Uri = url.parse()?;
        for _ in 0..=MAX_REDIRECTS {
            let res = timeout(PATIENCE, self.ask(&url)).await.unwrap_or_else(|_| Err(anyhow!("it doesn't answer"))).context("couldn't reach GitHub")?;
            if !res.status().is_redirection() {
                return match res.status() {
                    StatusCode::OK => Ok(res),
                    StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
                        Err(anyhow!("GitHub got too many questions from this connection: try again in an hour"))
                    }
                    other => Err(anyhow!("GitHub answered {other}")),
                };
            }
            let to = res.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()).context("GitHub sent it nowhere")?;
            url = to.parse().context("GitHub sent it nowhere")?;
        }
        bail!("GitHub sent it around in circles");
    }

    async fn ask(&self, url: &Uri) -> anyhow::Result<Response<Incoming>> {
        let host = url.host().context("an address without a name")?;
        if self.plain {
            let tcp = TcpStream::connect((host, url.port_u16().unwrap_or(80))).await?;
            return send(tcp, url, host).await;
        }
        // Whoever answers proves its name to Windows, but it still has to be one of these.
        let trusted = host == "github.com" || host == "api.github.com" || host.ends_with(".githubusercontent.com");
        if url.scheme_str() != Some("https") || !trusted {
            bail!("it was sent to {host}, which isn't GitHub");
        }
        let tcp = TcpStream::connect((host, url.port_u16().unwrap_or(443))).await?;
        // It asks the system who to trust, so it also works where an antivirus looks inside
        // the connections.
        let config = ClientConfig::builder_with_provider(rustbox_link::crypto()).with_safe_default_protocol_versions()?.with_platform_verifier()?;
        let tls = TlsConnector::from(Arc::new(config.with_no_client_auth())).connect(ServerName::try_from(host.to_owned())?, tcp).await?;
        send(tls, url, host).await
    }
}

async fn send(io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, url: &Uri, host: &str) -> anyhow::Result<Response<Incoming>> {
    let (mut ask, connection) = http1::handshake(TokioIo::new(io)).await?;
    tokio::spawn(connection);
    let path = url.path_and_query().map_or("/", |p| p.as_str());
    // GitHub wants a name, and this one says nothing about whoever is asking.
    let req = Request::get(path).header(header::HOST, host).header(header::USER_AGENT, "rust-box").header(header::ACCEPT, "*/*");
    Ok(ask.send_request(req.body(Empty::<Bytes>::new())?).await?)
}

async fn piece(res: &mut Response<Incoming>) -> anyhow::Result<Option<Bytes>> {
    loop {
        match timeout(PATIENCE, res.frame()).await.context("the download stopped")? {
            None => return Ok(None),
            Some(frame) => {
                if let Ok(data) = frame.context("the download was cut")?.into_data() {
                    return Ok(Some(data));
                }
            }
        }
    }
}
