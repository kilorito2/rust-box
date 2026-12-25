// Package meta keeps the server's metadata in SQLite.
package meta

import (
	"context"
	"crypto/rand"
	"database/sql"
	"errors"
	"fmt"
	"net/url"
	"path/filepath"
	"strings"
	"time"

	_ "modernc.org/sqlite" // SQLite driver without CGO

	"rust-box/internal/api"
)

// Errors the HTTP layer tells apart.
var (
	ErrNotFound        = errors.New("not found")
	ErrVersionConflict = errors.New("the file changed on the server")
	ErrPathCollision   = errors.New("the path clashes with an existing file or folder")
	ErrNewerDatabase   = errors.New("the data belongs to a newer version of the program: update it")
)

// migrations take the database from one version to the next. A published one is
// never edited: a new one is appended.
//
// versions is the full history; files points to the current version of each path.
// garbage lists contents that may no longer be used by anyone.
var migrations = []string{`
CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS versions (
	seq INTEGER PRIMARY KEY AUTOINCREMENT,
	key TEXT NOT NULL, path TEXT NOT NULL,
	size INTEGER NOT NULL, sha256 TEXT NOT NULL,
	version INTEGER NOT NULL, deleted INTEGER NOT NULL,
	client TEXT NOT NULL, modified_at INTEGER NOT NULL,
	UNIQUE (key, version)
);
CREATE TABLE IF NOT EXISTS files (
	key TEXT PRIMARY KEY,
	seq INTEGER NOT NULL UNIQUE REFERENCES versions(seq),
	deleted INTEGER NOT NULL
) WITHOUT ROWID;`, `
ALTER TABLE versions ADD COLUMN is_dir INTEGER NOT NULL DEFAULT 0;
ALTER TABLE versions ADD COLUMN mtime INTEGER NOT NULL DEFAULT 0;
ALTER TABLE versions ADD COLUMN purged INTEGER NOT NULL DEFAULT 0;
CREATE INDEX versions_sha ON versions(sha256);
CREATE TABLE garbage (sha256 TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE devices (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT NOT NULL, name_key TEXT NOT NULL UNIQUE,
	token_hash BLOB NOT NULL UNIQUE,
	created_at INTEGER NOT NULL, last_seen INTEGER NOT NULL
);
CREATE TABLE invites (secret_hash BLOB PRIMARY KEY, expires_at INTEGER NOT NULL) WITHOUT ROWID;`,
}

const entryCols = `v.path, v.is_dir, v.size, v.sha256, v.version, v.seq, v.deleted, v.client, v.modified_at, v.mtime`

// Store is the file catalog.
type Store struct {
	db  *sql.DB
	id  string
	now func() time.Time
}

// Open opens or creates the database, and upgrades it if it comes from an older version.
func Open(ctx context.Context, path string) (*Store, error) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return nil, err
	}
	dsn := url.URL{Scheme: "file", Path: "/" + strings.TrimPrefix(filepath.ToSlash(abs), "/"),
		RawQuery: "_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)&_pragma=synchronous(FULL)&_pragma=foreign_keys(ON)&_txlock=immediate"}
	db, err := sql.Open("sqlite", dsn.String())
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1) // SQLite has a single writer: this way there is no SQLITE_BUSY
	s := &Store{db: db, now: time.Now}
	if err := s.init(ctx); err != nil {
		_ = db.Close()
		return nil, err
	}
	return s, nil
}

func (s *Store) init(ctx context.Context) error {
	for {
		done, err := s.migrate(ctx)
		if err != nil {
			return err
		}
		if done {
			break
		}
	}
	if _, err := s.db.ExecContext(ctx, `INSERT OR IGNORE INTO settings VALUES ('server_id', ?)`, rand.Text()); err != nil {
		return err
	}
	return s.db.QueryRowContext(ctx, `SELECT value FROM settings WHERE name='server_id'`).Scan(&s.id)
}

// migrate applies one step. The change and the version number are committed together.
func (s *Store) migrate(ctx context.Context) (done bool, err error) {
	err = s.tx(ctx, func(tx *sql.Tx) error {
		var v int
		if err := tx.QueryRowContext(ctx, `PRAGMA user_version`).Scan(&v); err != nil {
			return err
		}
		if v > len(migrations) {
			return ErrNewerDatabase
		}
		if done = v == len(migrations); done {
			return nil
		}
		if _, err := tx.ExecContext(ctx, migrations[v]); err != nil {
			return fmt.Errorf("upgrade the database to version %d: %w", v+1, err)
		}
		_, err := tx.ExecContext(ctx, fmt.Sprintf(`PRAGMA user_version=%d`, v+1))
		return err
	})
	return done, err
}

func (s *Store) tx(ctx context.Context, fn func(*sql.Tx) error) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback() //nolint:errcheck // does nothing after Commit
	if err := fn(tx); err != nil {
		return err
	}
	return tx.Commit()
}

// Close closes the database.
func (s *Store) Close() error { return s.db.Close() }

// ID identifies this database; if it changes, clients discard their history.
func (s *Store) ID() string { return s.id }

type scanner interface{ Scan(...any) error }

func scanEntry(r scanner) (e api.Entry, err error) {
	var ms int64
	err = r.Scan(&e.Path, &e.IsDir, &e.Size, &e.SHA256, &e.Version, &e.Seq, &e.Deleted, &e.Client, &ms, &e.MTime)
	if errors.Is(err, sql.ErrNoRows) {
		err = ErrNotFound
	}
	e.ModifiedAt = time.UnixMilli(ms).UTC()
	return e, err
}

func (s *Store) query(ctx context.Context, q string, args ...any) ([]api.Entry, error) {
	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []api.Entry{}
	for rows.Next() {
		e, err := scanEntry(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, e)
	}
	return out, rows.Err()
}

type querier interface {
	QueryRowContext(context.Context, string, ...any) *sql.Row
}

func current(ctx context.Context, q querier, key string) (api.Entry, error) {
	return scanEntry(q.QueryRowContext(ctx, `SELECT `+entryCols+` FROM files f JOIN versions v ON v.seq=f.seq WHERE f.key=?`, key))
}

// Get returns the current version, which may be a tombstone.
func (s *Store) Get(ctx context.Context, path string) (api.Entry, error) {
	return current(ctx, s.db, api.Key(path))
}

// GetVersion returns a version from the history that still has its content.
func (s *Store) GetVersion(ctx context.Context, path string, version int64) (api.Entry, error) {
	return scanEntry(s.db.QueryRowContext(ctx, `SELECT `+entryCols+` FROM versions v WHERE v.key=? AND v.version=? AND v.purged=0`, api.Key(path), version))
}

// Versions returns the history of a path, newest first.
func (s *Store) Versions(ctx context.Context, path string, limit int) ([]api.Entry, error) {
	return s.query(ctx, `SELECT `+entryCols+` FROM versions v WHERE v.key=? AND v.purged=0 ORDER BY v.version DESC LIMIT ?`, api.Key(path), limit)
}

// Write is a write requested by a device. Base is the version that device
// believed to be current (0 = didn't exist).
type Write struct {
	Path   string
	Base   int64
	IsDir  bool
	SHA256 string
	Size   int64
	MTime  int64
	Client string
}

// CheckPut predicts whether Put would accept the write, to avoid receiving a
// large file for nothing. The decision that counts is Put's, inside the transaction.
func (s *Store) CheckPut(ctx context.Context, w Write) error {
	return s.tx(ctx, func(tx *sql.Tx) error {
		_, _, err := checkPut(ctx, tx, w)
		return err
	})
}

// ancestors returns the folders that contain p, from the outside in.
func ancestors(p string) (out []string) {
	for i, c := range p {
		if c == '/' {
			out = append(out, p[:i])
		}
	}
	return out
}

func checkPut(ctx context.Context, tx *sql.Tx, w Write) (cur api.Entry, done bool, err error) {
	key := api.Key(w.Path)
	cur, err = current(ctx, tx, key)
	if err != nil && !errors.Is(err, ErrNotFound) {
		return cur, false, err
	}
	if err == nil && !cur.Deleted && cur.IsDir == w.IsDir && cur.SHA256 == w.SHA256 && cur.Path == w.Path {
		return cur, true, nil // retry of an upload whose response was lost
	}
	if cur.Version != w.Base {
		return cur, false, ErrVersionConflict
	}
	for _, a := range ancestors(key) {
		if e, err := current(ctx, tx, a); err == nil && !e.Deleted && !e.IsDir {
			return cur, false, ErrPathCollision
		} else if err != nil && !errors.Is(err, ErrNotFound) {
			return cur, false, err
		}
	}
	if !w.IsDir {
		err = noChildren(ctx, tx, key)
	} else {
		err = nil
	}
	return cur, false, err
}

// noChildren fails if there is anything live inside key.
func noChildren(ctx context.Context, tx *sql.Tx, key string) error {
	var n int
	// '0' is the character after '/': the range covers everything underneath.
	err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM files WHERE key > ? AND key < ? AND deleted=0)`, key+"/", key+"0").Scan(&n)
	if err == nil && n > 0 {
		err = ErrPathCollision
	}
	return err
}

// Put records a new version if the current one is still Base. Repeating the same
// upload returns the version already recorded. It creates missing folders, so
// everything live has a live folder.
func (s *Store) Put(ctx context.Context, w Write) (e api.Entry, err error) {
	err = s.tx(ctx, func(tx *sql.Tx) error {
		cur, done, err := checkPut(ctx, tx, w)
		if err != nil || done {
			e = cur
			return err
		}
		for _, a := range ancestors(w.Path) {
			dir, err := current(ctx, tx, api.Key(a))
			if err == nil && !dir.Deleted {
				continue
			}
			if err != nil && !errors.Is(err, ErrNotFound) {
				return err
			}
			if _, err := s.insert(ctx, tx, api.Entry{Path: a, IsDir: true, Version: dir.Version + 1, Client: w.Client}); err != nil {
				return err
			}
		}
		e, err = s.insert(ctx, tx, api.Entry{Path: w.Path, IsDir: w.IsDir, Size: w.Size, SHA256: w.SHA256, MTime: w.MTime, Version: cur.Version + 1, Client: w.Client})
		return err
	})
	return e, err
}

// Delete leaves a tombstone if the current version is base. The content and the
// history are kept. Deleting something already deleted does nothing; a folder
// can only be deleted when empty.
func (s *Store) Delete(ctx context.Context, path string, base int64, client string) (e api.Entry, err error) {
	err = s.tx(ctx, func(tx *sql.Tx) error {
		if e, err = current(ctx, tx, api.Key(path)); err != nil || e.Deleted {
			return err
		}
		if e.Version != base {
			return ErrVersionConflict
		}
		if err := noChildren(ctx, tx, api.Key(path)); err != nil {
			return err
		}
		e.Version++
		e.Deleted, e.Client = true, client
		e, err = s.insert(ctx, tx, e)
		return err
	})
	return e, err
}

func (s *Store) insert(ctx context.Context, tx *sql.Tx, e api.Entry) (api.Entry, error) {
	now, key := s.now().UTC().Truncate(time.Millisecond), api.Key(e.Path)
	res, err := tx.ExecContext(ctx, `INSERT INTO versions (key, path, is_dir, size, sha256, version, deleted, client, modified_at, mtime) VALUES (?,?,?,?,?,?,?,?,?,?)`,
		key, e.Path, e.IsDir, e.Size, e.SHA256, e.Version, e.Deleted, e.Client, now.UnixMilli(), e.MTime)
	if err != nil {
		return e, err
	}
	if e.Seq, err = res.LastInsertId(); err != nil {
		return e, err
	}
	e.ModifiedAt = now
	_, err = tx.ExecContext(ctx, `INSERT INTO files (key, seq, deleted) VALUES (?,?,?)
		ON CONFLICT(key) DO UPDATE SET seq=excluded.seq, deleted=excluded.deleted`, key, e.Seq, e.Deleted)
	return e, err
}

// more trims a query made with limit+1.
func more(list []api.Entry, limit int) api.FileList {
	if len(list) > limit {
		return api.FileList{Files: list[:limit], More: true}
	}
	return api.FileList{Files: list}
}

// Children returns what is directly inside a folder ("" = root), folders
// first.
func (s *Store) Children(ctx context.Context, folder string, limit int) (api.FileList, error) {
	from, to, skip := "", "\U0010FFFF", 0
	if folder != "" {
		k := api.Key(folder)
		from, to, skip = k+"/", k+"0", len([]rune(k))+1
	}
	list, err := s.query(ctx, `SELECT `+entryCols+` FROM files f JOIN versions v ON v.seq=f.seq
		WHERE f.deleted=0 AND f.key > ? AND f.key < ? AND instr(substr(f.key, ?), '/')=0
		ORDER BY v.is_dir DESC, f.key LIMIT ?`, from, to, skip+1, limit+1)
	return more(list, limit), err
}

// Search finds live files and folders whose path contains text.
func (s *Store) Search(ctx context.Context, text string, limit int) (api.FileList, error) {
	list, err := s.query(ctx, `SELECT `+entryCols+` FROM files f JOIN versions v ON v.seq=f.seq
		WHERE f.deleted=0 AND instr(f.key, ?) > 0 ORDER BY f.key LIMIT ?`, api.Key(text), limit+1)
	return more(list, limit), err
}

// Trash returns deleted files that can be recovered. It leaves out moved ones:
// their content is still live at another path.
func (s *Store) Trash(ctx context.Context, limit int) (api.FileList, error) {
	list, err := s.query(ctx, `SELECT `+entryCols+` FROM files f JOIN versions v ON v.seq=f.seq
		WHERE f.deleted=1 AND v.purged=0 AND v.is_dir=0
		AND NOT EXISTS (SELECT 1 FROM versions o JOIN files g ON g.seq=o.seq WHERE o.sha256=v.sha256 AND o.deleted=0)
		ORDER BY f.seq DESC LIMIT ?`, limit+1)
	return more(list, limit), err
}

// Changes returns the current state of the paths that changed after since.
func (s *Store) Changes(ctx context.Context, since int64, limit int) (api.Changes, error) {
	out := api.Changes{ServerID: s.id}
	// The maximum first: if something comes in between, LatestSeq falls short, not long.
	if err := s.db.QueryRowContext(ctx, `SELECT COALESCE(MAX(seq), 0) FROM versions`).Scan(&out.LatestSeq); err != nil {
		return out, err
	}
	list, err := s.query(ctx, `SELECT `+entryCols+` FROM files f JOIN versions v ON v.seq=f.seq
		WHERE f.seq > ? ORDER BY f.seq LIMIT ?`, since, limit+1)
	p := more(list, limit)
	out.Changes, out.HasMore = p.Files, p.More
	if n := len(out.Changes); n > 0 {
		out.LatestSeq = max(out.LatestSeq, out.Changes[n-1].Seq)
	}
	return out, err
}

// Summary fills in the totals and the recent activity.
func (s *Store) Summary(ctx context.Context, limit int) (st api.Status, err error) {
	if err = s.db.QueryRowContext(ctx, `SELECT COUNT(*), COALESCE(SUM(v.size), 0) FROM files f JOIN versions v ON v.seq=f.seq
		WHERE f.deleted=0 AND v.is_dir=0`).Scan(&st.FileCount, &st.TotalBytes); err != nil {
		return st, err
	}
	st.Activity, err = s.query(ctx, `SELECT `+entryCols+` FROM versions v WHERE v.is_dir=0 ORDER BY v.seq DESC LIMIT ?`, limit)
	return st, err
}

// historyScan limits how many changes are examined, so a huge history doesn't
// slow down the panel.
const historyScan = 200_000

// History counts the changes per day and device since day from. offset shifts
// the days to the asker's local time.
func (s *Store) History(ctx context.Context, from int64, offset time.Duration) (out api.History, err error) {
	const day = int64(24 * time.Hour / time.Millisecond)
	shift := offset.Milliseconds()
	rows, err := s.db.QueryContext(ctx, `SELECT (modified_at + ?) / ? AS day, client, SUM(deleted=0), SUM(deleted<>0) FROM versions
		WHERE seq > (SELECT COALESCE(MAX(seq), 0) FROM versions) - ? AND modified_at >= ? AND is_dir=0
		GROUP BY day, client ORDER BY day, client`, shift, day, historyScan, from*day-shift)
	if err != nil {
		return out, err
	}
	defer rows.Close()
	out.Rows = []api.HistoryRow{}
	for rows.Next() {
		var r api.HistoryRow
		if err := rows.Scan(&r.Day, &r.Client, &r.Changed, &r.Deleted); err != nil {
			return out, err
		}
		out.Rows = append(out.Rows, r)
	}
	return out, rows.Err()
}
