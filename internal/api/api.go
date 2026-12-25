// Package api defines the HTTP contract shared by the server and the client.
package api

import "time"

// API routes. All except PathPair require "Authorization: Bearer <key>".
const (
	PathPair     = "/api/v1/pair"           // POST: trades an invitation for the device key
	PathContent  = "/api/v1/files/content"  // GET, PUT, DELETE with ?path=
	PathRestore  = "/api/v1/files/restore"  // POST ?path=&version=: goes back to an earlier version
	PathVersions = "/api/v1/files/versions" // GET ?path=: history of one file
	PathFiles    = "/api/v1/files"          // GET ?folder= or ?q=: folder contents or search
	PathTrash    = "/api/v1/trash"          // GET: deleted files that can be recovered
	PathChanges  = "/api/v1/changes"        // GET ?since=: changes, deletions included
	PathStatus   = "/api/v1/status"         // GET: totals, devices and activity
	PathHistory  = "/api/v1/history"        // GET ?days=&offset=: changes per day and device
)

// Custom headers.
const (
	HeaderSHA256  = "X-Rustbox-Sha256"  // hash of the content, in hexadecimal
	HeaderVersion = "X-Rustbox-Version" // version of the file being served
	HeaderMTime   = "X-Rustbox-Mtime"   // original modification time, in Unix milliseconds
)

// Error codes the client tells apart.
const (
	CodeInvalid         = "INVALID_REQUEST"
	CodeUnauthorized    = "UNAUTHORIZED"
	CodeNotFound        = "NOT_FOUND"
	CodeVersionConflict = "VERSION_CONFLICT"
	CodePathCollision   = "PATH_COLLISION"
	CodeHashMismatch    = "HASH_MISMATCH"
	CodeContentMissing  = "CONTENT_MISSING"
	CodeBadInvite       = "BAD_INVITE"
	CodeNoSpace         = "NO_SPACE"
	CodeInternal        = "INTERNAL"
)

// Entry is the state of a path. A deletion is kept as a tombstone
// (Deleted=true) so the other devices find out about it.
type Entry struct {
	Path       string    `json:"path"`
	IsDir      bool      `json:"isDir"`
	Size       int64     `json:"size"`
	SHA256     string    `json:"sha256"` // empty for folders
	Version    int64     `json:"version"`
	Seq        int64     `json:"seq"`
	Deleted    bool      `json:"isDeleted"`
	Client     string    `json:"client"`
	ModifiedAt time.Time `json:"modifiedAt"` // when it reached the server
	MTime      int64     `json:"mtimeMs"`    // file time on the source device; 0 = unknown
}

// FileList is a list of entries. More means there are more than fit.
type FileList struct {
	Files []Entry `json:"files"`
	More  bool    `json:"hasMore"`
}

// Changes is a page of changes ordered by Seq.
type Changes struct {
	ServerID  string  `json:"serverId"`
	LatestSeq int64   `json:"latestSeq"`
	Changes   []Entry `json:"changes"`
	HasMore   bool    `json:"hasMore"`
}

// Device is a linked device.
type Device struct {
	ID        int64     `json:"id"`
	Name      string    `json:"name"`
	CreatedAt time.Time `json:"createdAt"`
	LastSeen  time.Time `json:"lastSeen"`
	Connected bool      `json:"isConnected"`
}

// HistoryRow counts what one device did in one day.
type HistoryRow struct {
	Day     int64  `json:"day"` // days since 1970 in the asker's local time
	Client  string `json:"client"`
	Changed int64  `json:"changed"`
	Deleted int64  `json:"deleted"`
}

// History holds the changes of the last few days. Days without changes are left out.
type History struct {
	Rows []HistoryRow `json:"rows"`
}

// Status sums up the state of the server.
type Status struct {
	FileCount  int64    `json:"fileCount"`
	TotalBytes int64    `json:"totalBytes"`
	Devices    []Device `json:"devices"`
	Activity   []Entry  `json:"activity"`
}

// PairRequest trades in an invitation.
type PairRequest struct {
	Secret string `json:"secret"`
	Name   string `json:"name"`
}

// PairResponse delivers the device key. Name may differ from the requested one if
// another device already had it.
type PairResponse struct {
	Name  string `json:"name"`
	Token string `json:"token"`
}

// ErrorBody is the one shape of every error response.
type ErrorBody struct {
	Error ErrorDetail `json:"error"`
}

// ErrorDetail carries a code for programs and a message for people.
type ErrorDetail struct {
	Code    string `json:"code"`
	Message string `json:"message"`
}
