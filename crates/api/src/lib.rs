//! The HTTP contract shared by the server and the client.

mod invite;
pub mod parts;
mod path;

pub use invite::{BadInvite, Fingerprint, Invite, valid_host};
pub use path::{BadPath, META_DIR, key, valid_client_name, valid_sha256, validate_path};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// API routes. All except [`route::PAIR`] require `Authorization: Bearer <key>`.
pub mod route {
    /// POST: trades an invitation for the device key.
    pub const PAIR: &str = "/api/v1/pair";
    /// GET, PUT, DELETE with `?path=`.
    pub const CONTENT: &str = "/api/v1/files/content";
    /// POST `?path=&version=`: goes back to an earlier version.
    pub const RESTORE: &str = "/api/v1/files/restore";
    /// GET `?path=`: history of one file.
    pub const VERSIONS: &str = "/api/v1/files/versions";
    /// GET `?folder=` or `?q=`: folder contents or search.
    pub const FILES: &str = "/api/v1/files";
    /// GET: deleted files that can be recovered. DELETE `?path=` or `?all=1`: removes them
    /// for good, with the same restriction as [`INVITES`].
    pub const TRASH: &str = "/api/v1/trash";
    /// GET `?since=`: changes, deletions included.
    pub const CHANGES: &str = "/api/v1/changes";
    /// GET: totals, devices and activity.
    pub const STATUS: &str = "/api/v1/status";
    /// GET `?days=&offset=`: changes per day and device.
    pub const HISTORY: &str = "/api/v1/history";
    /// GET: how contents are stored, to be able to send only the chunks that changed.
    pub const STORE: &str = "/api/v1/store";
    /// POST names of chunks: returns the chunks or, with `?missing=1`, which ones it lacks.
    pub const CHUNKS: &str = "/api/v1/chunks";
    /// POST: registers an invitation made by a linked device. Like the next one, only where
    /// contents are encrypted end to end: there, the server is nobody's computer.
    pub const INVITES: &str = "/api/v1/invites";
    /// DELETE `?id=`: unlinks a device.
    pub const DEVICES: &str = "/api/v1/devices";
}

/// Custom headers.
pub mod header {
    /// Hash of the content, in hexadecimal.
    pub const SHA256: &str = "x-rustbox-sha256";
    /// Version of the file being served.
    pub const VERSION: &str = "x-rustbox-version";
    /// Original modification time, in Unix milliseconds.
    pub const MTIME: &str = "x-rustbox-mtime";
    /// The body is made of chunks, as [`crate::parts`] tells: `list` only holds their names;
    /// `all`, also what's in them.
    pub const PARTS: &str = "x-rustbox-parts";
    /// See [`crate::Entry::sealed`].
    pub const SEALED: &str = "x-rustbox-sealed";
    /// Proves that a device has the key of the files, without giving it away.
    pub const VAULT: &str = "x-rustbox-vault";
}

/// Error codes the client tells apart.
pub mod code {
    pub const INVALID_REQUEST: &str = "INVALID_REQUEST";
    pub const UNAUTHORIZED: &str = "UNAUTHORIZED";
    pub const NOT_FOUND: &str = "NOT_FOUND";
    pub const VERSION_CONFLICT: &str = "VERSION_CONFLICT";
    pub const PATH_COLLISION: &str = "PATH_COLLISION";
    pub const HASH_MISMATCH: &str = "HASH_MISMATCH";
    pub const CONTENT_MISSING: &str = "CONTENT_MISSING";
    pub const BAD_INVITE: &str = "BAD_INVITE";
    pub const NO_SPACE: &str = "NO_SPACE";
    /// The folder that contains it isn't there, and the server can't make up its name.
    pub const FOLDER_MISSING: &str = "FOLDER_MISSING";
    /// The device doesn't have the key that these files are encrypted with.
    pub const NEEDS_KEY: &str = "NEEDS_KEY";
    pub const INTERNAL: &str = "INTERNAL";
}

/// The state of a path. A deletion is kept as a tombstone (`deleted`) so the other
/// devices find out about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub path: String,
    pub is_dir: bool,
    pub size: i64,
    /// Empty for folders.
    pub sha256: String,
    pub version: i64,
    pub seq: i64,
    #[serde(rename = "isDeleted")]
    pub deleted: bool,
    pub client: String,
    /// When it reached the server.
    #[serde(with = "time::serde::rfc3339")]
    pub modified_at: OffsetDateTime,
    /// File time on the source device; 0 = unknown.
    #[serde(rename = "mtimeMs")]
    pub mtime: i64,
    /// With end-to-end encryption, what only the devices can read. `path` and `sha256` are
    /// then codes that tell the server nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sealed: String,
}

/// A list of entries. `more` means there are more than fit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileList {
    pub files: Vec<Entry>,
    #[serde(rename = "hasMore")]
    pub more: bool,
}

/// A page of changes ordered by `seq`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Changes {
    pub server_id: String,
    pub latest_seq: i64,
    pub changes: Vec<Entry>,
    pub has_more: bool,
}

/// A linked device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: i64,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen: OffsetDateTime,
    #[serde(rename = "isConnected")]
    pub connected: bool,
}

/// What one device did in one day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    /// Days since 1970 in the asker's local time.
    pub day: i64,
    pub client: String,
    pub changed: i64,
    pub deleted: i64,
}

/// The changes of the last few days. Days without changes are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub rows: Vec<HistoryRow>,
}

/// Sums up the state of the server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub file_count: i64,
    pub total_bytes: i64,
    pub devices: Vec<Device>,
    pub activity: Vec<Entry>,
}

/// How a server stores contents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreInfo {
    /// Contents are encrypted end to end, so each device works out the rest from its key.
    #[serde(rename = "isSealed")]
    pub sealed: bool,
    pub cuts: Option<Cuts>,
}

/// How contents are cut into chunks and how these are named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cuts {
    pub seed: u64,
    /// In hexadecimal.
    pub key: String,
}

/// Trades in an invitation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PairRequest {
    pub secret: String,
    pub name: String,
    /// See [`header::VAULT`]. Older devices don't send it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vault: String,
}

fn is_false(b: &bool) -> bool {
    !b
}

/// Delivers the device key. `name` may differ from the requested one if another
/// device already had it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairResponse {
    pub name: String,
    pub token: String,
    /// The files are encrypted end to end, with the key of the request.
    #[serde(default, rename = "isSealed", skip_serializing_if = "is_false")]
    pub sealed: bool,
}

/// Registers an invitation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InviteRequest {
    pub secret: String,
}

/// The one shape of every error response.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

/// A code for programs and a message for people.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
}

/// Writes the parameters of an address, `a=1&b=2`.
pub fn query<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

/// Reads one of the parameters of an address; empty if it's missing.
pub fn param(query: Option<&str>, name: &str) -> String {
    form_urlencoded::parse(query.unwrap_or_default().as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let q = query([("path", "año/a&b=c +%.txt"), ("version", "3")]);
        assert!(q.is_ascii() && !q.contains(' '));
        assert_eq!((param(Some(&q), "path").as_str(), param(Some(&q), "version").as_str(), param(Some(&q), "x").as_str()), ("año/a&b=c +%.txt", "3", ""));
        assert_eq!(param(None, "path"), "");
    }
}
