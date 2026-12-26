use hyper::header::{HeaderValue, WWW_AUTHENTICATE};
use hyper::http::request::Parts;
use hyper::{Response, StatusCode};
use rustbox_api::{ErrorBody, ErrorDetail, code};
use rustbox_meta as meta;
use rustbox_storage as storage;

use crate::body::{self, Body};

/// Why a request wasn't fulfilled.
#[derive(Debug)]
pub enum Fail {
    /// Something the other side can understand: a code for programs and a message for people.
    Known(StatusCode, &'static str, String),
    /// Anything else is only told to the log.
    Internal(anyhow::Error),
}

pub fn invalid(message: impl Into<String>) -> Fail {
    Fail::Known(StatusCode::BAD_REQUEST, code::INVALID_REQUEST, message.into())
}

pub fn not_found() -> Fail {
    Fail::Known(StatusCode::NOT_FOUND, code::NOT_FOUND, "not found".into())
}

impl From<meta::Error> for Fail {
    fn from(err: meta::Error) -> Self {
        let (status, code) = match err {
            meta::Error::NotFound => return not_found(),
            meta::Error::VersionConflict => (StatusCode::CONFLICT, code::VERSION_CONFLICT),
            meta::Error::PathCollision => (StatusCode::CONFLICT, code::PATH_COLLISION),
            meta::Error::BadInvite => (StatusCode::FORBIDDEN, code::BAD_INVITE),
            meta::Error::FolderMissing => (StatusCode::CONFLICT, code::FOLDER_MISSING),
            meta::Error::NeedsKey | meta::Error::Outdated => (StatusCode::FORBIDDEN, code::NEEDS_KEY),
            meta::Error::NewerDatabase | meta::Error::Other(_) => return Self::Internal(err.into()),
        };
        Self::Known(status, code, err.to_string())
    }
}

impl From<storage::Error> for Fail {
    fn from(err: storage::Error) -> Self {
        let (status, code) = match err {
            storage::Error::HashMismatch => (StatusCode::UNPROCESSABLE_ENTITY, code::HASH_MISMATCH),
            storage::Error::Missing => (StatusCode::NOT_FOUND, code::CONTENT_MISSING),
            storage::Error::NoSpace => {
                tracing::error!("disk full");
                (StatusCode::INSUFFICIENT_STORAGE, code::NO_SPACE)
            }
            storage::Error::NotFound | storage::Error::WrongKey | storage::Error::Other(_) => return Self::Internal(err.into()),
        };
        Self::Known(status, code, err.to_string())
    }
}

impl From<anyhow::Error> for Fail {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

impl Fail {
    pub fn into_response(self, head: &Parts) -> Response<Body> {
        self.about(head, head.uri.path())
    }

    /// The same, for an address that can't be written to the log as it is.
    pub fn about(self, head: &Parts, route: &str) -> Response<Body> {
        let (status, code, message) = match self {
            Self::Known(status, code, message) => (status, code, message),
            Self::Internal(err) => {
                tracing::error!(method = %head.method, route, err = format!("{err:#}"), "internal error");
                (StatusCode::INTERNAL_SERVER_ERROR, code::INTERNAL, "internal server error".into())
            }
        };
        let detail = ErrorDetail { code: code.into(), message };
        let mut res = body::json(status, &ErrorBody { error: detail }).unwrap_or_else(|_| body::text(status, "internal server error\n"));
        if status == StatusCode::UNAUTHORIZED {
            res.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        res
    }
}
