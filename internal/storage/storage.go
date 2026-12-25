// Package storage keeps file contents, identified by their hash.
package storage

import (
	"context"
	"errors"
	"io"
)

// Errors the caller tells apart.
var (
	ErrHashMismatch = errors.New("the content doesn't match the declared hash")
	ErrNotFound     = errors.New("content not found")
	ErrNoSpace      = errors.New("the server's disk is full")
)

// Blobs is a content-addressed store. The key is the SHA-256 in hexadecimal, so
// an object never changes or gets overwritten. An S3 backend only has to
// implement these methods.
type Blobs interface {
	// Put reads r to the end and publishes it only if its hash is sha.
	// It is idempotent. Returns ErrHashMismatch, leaving no trace, if it doesn't match.
	Put(ctx context.Context, sha string, r io.Reader) (size int64, err error)
	// Open returns the content, or ErrNotFound. The caller closes the reader.
	Open(ctx context.Context, sha string) (io.ReadCloser, error)
	// Has tells whether the content is already stored, and its size.
	Has(ctx context.Context, sha string) (size int64, ok bool, err error)
	// Delete removes a piece of content; it doesn't fail if missing. Only the cleanup
	// (server.Collect) uses it, after confirming that no version needs it.
	Delete(ctx context.Context, sha string) error
}
