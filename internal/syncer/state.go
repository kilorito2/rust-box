package syncer

import (
	"context"
	"database/sql"
	"fmt"
	"net/url"
	"path/filepath"
	"strings"
	"time"

	_ "modernc.org/sqlite" // SQLite driver without CGO
)

// record is the base of a path plus the data that avoids recomputing its hash.
type record struct {
	Base
	Path  string
	Size  int64
	MTime int64 // UnixNano
}

// state remembers what was synced. It is loaded whole in memory, and every change
// is written to SQLite before being taken as done.
type state struct {
	db       *sql.DB
	serverID string
	files    map[string]record // by api.Key
}

func openState(ctx context.Context, path string) (*state, error) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return nil, err
	}
	// The exclusive lock keeps two clients from using the same folder. NORMAL is
	// enough: if a power cut loses the last notes, they are worked out again by
	// comparing the disk with the server.
	dsn := url.URL{Scheme: "file", Path: "/" + strings.TrimPrefix(filepath.ToSlash(abs), "/"),
		RawQuery: "_pragma=busy_timeout(500)&_pragma=locking_mode(EXCLUSIVE)&_pragma=journal_mode(WAL)&_pragma=synchronous(NORMAL)&_txlock=immediate"}
	db, err := sql.Open("sqlite", dsn.String())
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	db.SetConnMaxLifetime(0)
	s := &state{db: db, files: map[string]record{}}
	if err := s.load(ctx); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("open the state (is another client using this folder?): %w", err)
	}
	return s, nil
}

func (s *state) load(ctx context.Context) error {
	if _, err := s.db.ExecContext(ctx, `
		CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL);
		CREATE TABLE IF NOT EXISTS files (key TEXT PRIMARY KEY, path TEXT NOT NULL, version INTEGER NOT NULL,
			sha256 TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL) WITHOUT ROWID;
		INSERT OR REPLACE INTO settings VALUES ('opened_at', '`+time.Now().UTC().Format(time.RFC3339Nano)+`');`); err != nil {
		return err
	}
	if err := s.db.QueryRowContext(ctx, `SELECT COALESCE((SELECT value FROM settings WHERE name='server_id'), '')`).Scan(&s.serverID); err != nil {
		return err
	}
	rows, err := s.db.QueryContext(ctx, `SELECT key, path, version, sha256, size, mtime FROM files`)
	if err != nil {
		return err
	}
	defer rows.Close()
	for rows.Next() {
		var k string
		var r record
		if err := rows.Scan(&k, &r.Path, &r.Version, &r.Hash, &r.Size, &r.MTime); err != nil {
			return err
		}
		s.files[k] = r
	}
	return rows.Err()
}

func (s *state) set(ctx context.Context, key string, r record) error {
	if _, err := s.db.ExecContext(ctx, `INSERT OR REPLACE INTO files VALUES (?,?,?,?,?,?)`, key, r.Path, r.Version, r.Hash, r.Size, r.MTime); err != nil {
		return err
	}
	s.files[key] = r
	return nil
}

func (s *state) forget(ctx context.Context, key string) error {
	if _, err := s.db.ExecContext(ctx, `DELETE FROM files WHERE key=?`, key); err != nil {
		return err
	}
	delete(s.files, key)
	return nil
}

// useServer forgets the history if this is a different server: comparing versions
// from two different databases could be mistaken for deletions.
func (s *state) useServer(ctx context.Context, id string) (changed bool, err error) {
	if id == s.serverID {
		return false, nil
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback() //nolint:errcheck // does nothing after Commit
	if _, err := tx.ExecContext(ctx, `DELETE FROM files`); err != nil {
		return false, err
	}
	if _, err := tx.ExecContext(ctx, `INSERT OR REPLACE INTO settings VALUES ('server_id', ?)`, id); err != nil {
		return false, err
	}
	if err := tx.Commit(); err != nil {
		return false, err
	}
	s.serverID, s.files = id, map[string]record{}
	return true, nil
}

func (s *state) close() error { return s.db.Close() }
