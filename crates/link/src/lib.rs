//! Connects a device to its server. It doesn't use certificate authorities: it
//! recognizes the server by the fingerprint of its public key, which travels in the
//! link code.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Incoming;
use hyper::{Request, Response};
use rustbox_api::Fingerprint;
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

/// The address used in requests: the name is symbolic, the client picks the actual
/// connection.
pub const BASE_URL: &str = "https://rustbox.internal";

/// The body of a request.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

/// A body with these bytes, which may be none.
#[allow(unused_variables)]
pub fn body(data: impl Into<Bytes>) -> Body {
    todo!()
}

/// Why a request got no response.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A different server answers at that address.
    #[error("the address responds, but it isn't your server")]
    WrongServer,
    #[error("{0:#}")]
    Unreachable(anyhow::Error),
}

/// What gets called with the server's new list of addresses, to save it.
pub type Changed = Box<dyn Fn(Vec<String>) + Send + Sync>;

/// Talks only to one server: it tries its known addresses and, if none responds, looks
/// for it on the local network. It reuses connections; clones share them.
#[derive(Clone)]
pub struct Client {}

#[allow(unused_variables)]
impl Client {
    /// Remembers an already linked server. `fingerprint` is hexadecimal.
    pub fn new(hosts: &[String], fingerprint: &str, changed: Option<Changed>) -> anyhow::Result<Client> {
        todo!()
    }
    /// Talks to a server without encryption: only for tests.
    pub fn plain(addr: SocketAddr) -> Client {
        todo!()
    }
    /// Sends a request whose address starts with [`BASE_URL`] and waits for the head of
    /// the response. It never follows redirects.
    pub async fn request(&self, req: Request<Body>) -> Result<Response<Incoming>, Error> {
        todo!()
    }
}

/// What has to be saved to connect again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Paired {
    pub name: String,
    pub token: String,
    pub hosts: Vec<String>,
    pub fingerprint: String,
}

/// Trades in a link code. The message of the error is for people; its causes, for the
/// log.
#[allow(unused_variables)]
pub async fn pair(code: &str, name: &str) -> anyhow::Result<Paired> {
    todo!()
}

/// Identifies the public key of a certificate, in DER.
#[allow(unused_variables)]
pub fn fingerprint(certificate: &[u8]) -> anyhow::Result<Fingerprint> {
    todo!()
}

/// Asks `targets` and returns the addresses that answered.
#[allow(unused_variables)]
pub async fn discover(fingerprint: &Fingerprint, targets: &[SocketAddr]) -> Vec<String> {
    todo!()
}

/// Replies to [`discover`]'s questions until it's canceled.
#[allow(unused_variables)]
pub async fn answer(socket: UdpSocket, fingerprint: Fingerprint, port: u16) {
    todo!()
}

/// This device's addresses on private networks or VPNs, starting with the one used to
/// reach the outside.
pub fn local_ips() -> Vec<Ipv4Addr> {
    todo!()
}
