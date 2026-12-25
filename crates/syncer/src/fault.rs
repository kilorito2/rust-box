//! What can go wrong while syncing, told apart by what has to be done about it.

use std::io;

use rustbox_api::ErrorDetail;

use crate::Error;

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error(transparent)]
    Fatal(Error),
    /// Cuts the cycle short: a folder changed its name and the paths already planned may
    /// be wrong.
    #[error("has to be compared again")]
    Replan,
    #[error("the file is being modified")]
    Changing,
    /// Whoever asked for this is no longer waiting.
    #[error("canceled")]
    Canceled,
    /// An error response from the server.
    #[error("server: {} ({status} {})", .detail.message, .detail.code)]
    Server { status: u16, detail: ErrorDetail },
    /// The server is gone, as opposed to a problem with one file.
    #[error("{0:#}")]
    Unreachable(anyhow::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0:#}")]
    Other(#[from] anyhow::Error),
}

impl Fault {
    pub fn has_code(&self, code: &str) -> bool {
        matches!(self, Fault::Server { detail, .. } if detail.code == code)
    }

    pub fn is_missing_file(&self) -> bool {
        matches!(self, Fault::Io(e) if e.kind() == io::ErrorKind::NotFound)
    }

    /// Says it for the person who has to do something about a file.
    pub fn reason(&self) -> String {
        match self {
            Fault::Server { detail, .. } => detail.message.clone(),
            Fault::Io(e) if crate::os::in_use(e) => "it's open in another program".into(),
            Fault::Io(e) if crate::os::disk_full(e) => "this disk is full".into(),
            Fault::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => "the system doesn't allow reading or changing it".into(),
            other => other.to_string(),
        }
    }
}

impl From<rusqlite::Error> for Fault {
    fn from(e: rusqlite::Error) -> Fault {
        Fault::Other(e.into())
    }
}

impl From<Fault> for Error {
    fn from(f: Fault) -> Error {
        match f {
            Fault::Fatal(e) => e,
            Fault::Io(e) => Error::Other(e.into()),
            Fault::Unreachable(e) | Fault::Other(e) => Error::Other(e),
            other => Error::Other(other.into()),
        }
    }
}
