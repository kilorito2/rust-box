package meta

import (
	"context"
	"database/sql"
	"time"

	"rust-box/internal/api"
)

// PurgeOlder forgets replaced versions and deletions older than cutoff. Live
// files are never touched, and tombstones remain (without content) for the
// devices that haven't found out yet. Contents that may no longer be used by
// anyone are listed in garbage.
func (s *Store) PurgeOlder(ctx context.Context, cutoff time.Time) (n int64, err error) {
	ms := cutoff.UnixMilli()
	return s.purge(ctx, `seq NOT IN (SELECT seq FROM files)
		AND (SELECT modified_at FROM versions n WHERE n.key=versions.key AND n.version>versions.version ORDER BY n.version LIMIT 1) < ?`,
		`deleted=1 AND purged=0 AND modified_at < ? AND seq IN (SELECT seq FROM files)`, ms)
}

// EmptyTrash permanently removes one deleted file, or all of them if path is "".
func (s *Store) EmptyTrash(ctx context.Context, path string) (n int64, err error) {
	if path == "" {
		return s.purge(ctx, `seq NOT IN (SELECT seq FROM files) AND ?=0 AND key IN (SELECT key FROM files WHERE deleted=1)`,
			`deleted=1 AND purged=0 AND ?=0 AND seq IN (SELECT seq FROM files)`, 0)
	}
	return s.purge(ctx, `seq NOT IN (SELECT seq FROM files) AND key=(SELECT key FROM files WHERE key=? AND deleted=1)`,
		`purged=0 AND seq=(SELECT seq FROM files WHERE key=? AND deleted=1)`, api.Key(path))
}

// purge deletes the rows matching old and empties the tombstones matching tomb.
// Both conditions take a single parameter.
func (s *Store) purge(ctx context.Context, old, tomb string, arg any) (n int64, err error) {
	err = s.tx(ctx, func(tx *sql.Tx) error {
		for _, q := range []string{
			`INSERT OR IGNORE INTO garbage SELECT sha256 FROM versions WHERE sha256<>'' AND ` + old,
			`INSERT OR IGNORE INTO garbage SELECT sha256 FROM versions WHERE sha256<>'' AND ` + tomb,
			// Tombstones first: old needs to see the following rows intact.
			`UPDATE versions SET purged=1 WHERE ` + tomb,
			`DELETE FROM versions WHERE ` + old,
		} {
			res, err := tx.ExecContext(ctx, q, arg)
			if err != nil {
				return err
			}
			if n, err = res.RowsAffected(); err != nil {
				return err
			}
		}
		return tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM garbage`).Scan(&n)
	})
	return n, err
}

// Garbage returns contents that are candidates for removal, following after.
func (s *Store) Garbage(ctx context.Context, after string, limit int) (out []string, err error) {
	rows, err := s.db.QueryContext(ctx, `SELECT sha256 FROM garbage WHERE sha256 > ? ORDER BY sha256 LIMIT ?`, after, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var sha string
		if err := rows.Scan(&sha); err != nil {
			return nil, err
		}
		out = append(out, sha)
	}
	return out, rows.Err()
}

// InUse tells whether any recoverable version uses that content.
func (s *Store) InUse(ctx context.Context, sha string) (used bool, err error) {
	err = s.db.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM versions WHERE sha256=? AND purged=0)`, sha).Scan(&used)
	return used, err
}

// Collected takes a content out of garbage, because it was removed or is in use.
func (s *Store) Collected(ctx context.Context, sha string) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM garbage WHERE sha256=?`, sha)
	return err
}
