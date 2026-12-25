//! Connects a device to its server. It doesn't use certificate authorities: it
//! recognizes the server by the fingerprint of its public key, which travels in the
//! link code.

mod client;
mod discover;
mod outgoing;
mod pair;
#[cfg(test)]
mod testserver;
mod tls;

pub use client::{Changed, Client, HeadTimeout};
pub use discover::{answer, discover, local_ips};
pub use pair::{NeedsKey, Paired, pair};
pub use tls::{crypto, fingerprint};

use std::io;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};

/// The address used in requests: the name is symbolic, the client picks the actual
/// connection.
pub const BASE_URL: &str = "https://rustbox.internal";

/// The body of a request.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

/// A body with these bytes, which may be none.
pub fn body(data: impl Into<Bytes>) -> Body {
    Full::new(data.into()).map_err(|never| match never {}).boxed_unsync()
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
