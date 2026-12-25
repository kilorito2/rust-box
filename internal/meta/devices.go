package meta

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"

	"rust-box/internal/api"
)

// ErrBadInvite means the invitation doesn't exist, was used or has expired.
var ErrBadInvite = errors.New("that code was already used or has expired: create a new one")

// seenEvery limits how often a device's last connection is saved.
const seenEvery = time.Minute

func hashSecret(s string) []byte { h := sha256.Sum256([]byte(s)); return h[:] }

// AddInvite stores a single-use invitation and discards expired ones.
func (s *Store) AddInvite(ctx context.Context, secret string, ttl time.Duration) error {
	return s.tx(ctx, func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, `DELETE FROM invites WHERE expires_at < ?`, s.now().UnixMilli()); err != nil {
			return err
		}
		_, err := tx.ExecContext(ctx, `INSERT INTO invites VALUES (?,?)`, hashSecret(secret), s.now().Add(ttl).UnixMilli())
		return err
	})
}

// Redeem trades an invitation for a new device's key.
func (s *Store) Redeem(ctx context.Context, secret, name string) (d api.Device, token string, err error) {
	err = s.tx(ctx, func(tx *sql.Tx) error {
		res, err := tx.ExecContext(ctx, `DELETE FROM invites WHERE secret_hash=? AND expires_at >= ?`, hashSecret(secret), s.now().UnixMilli())
		if err != nil {
			return err
		}
		if n, err := res.RowsAffected(); err != nil || n == 0 {
			return errors.Join(err, ErrBadInvite)
		}
		d, token, err = s.addDevice(ctx, tx, name)
		return err
	})
	return d, token, err
}

// AddDevice registers a device without an invitation: only for the server itself.
func (s *Store) AddDevice(ctx context.Context, name string) (d api.Device, token string, err error) {
	err = s.tx(ctx, func(tx *sql.Tx) error {
		d, token, err = s.addDevice(ctx, tx, name)
		return err
	})
	return d, token, err
}

func (s *Store) addDevice(ctx context.Context, tx *sql.Tx, name string) (d api.Device, token string, err error) {
	if !api.ValidClientName(name) {
		return d, "", fmt.Errorf("invalid device name: %q", name)
	}
	// Reinstalling a device registers it again: it gets a number instead of failing.
	unique := name
	for n := 2; ; n++ {
		var taken bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM devices WHERE name_key=?)`, api.Key(unique)).Scan(&taken); err != nil {
			return d, "", err
		}
		if !taken {
			break
		}
		suffix := fmt.Sprintf(" %d", n)
		r := []rune(name)
		unique = strings.TrimRight(string(r[:min(len(r), 40-len(suffix))]), " .") + suffix
	}
	token = rand.Text() + rand.Text()
	now := s.now().UTC().Truncate(time.Millisecond)
	res, err := tx.ExecContext(ctx, `INSERT INTO devices (name, name_key, token_hash, created_at, last_seen) VALUES (?,?,?,?,?)`,
		unique, api.Key(unique), hashSecret(token), now.UnixMilli(), now.UnixMilli())
	if err != nil {
		return d, "", err
	}
	id, err := res.LastInsertId()
	return api.Device{ID: id, Name: unique, CreatedAt: now, LastSeen: now}, token, err
}

const deviceCols = `SELECT id, name, created_at, last_seen FROM devices`

func scanDevice(r scanner) (d api.Device, err error) {
	var created, seen int64
	err = r.Scan(&d.ID, &d.Name, &created, &seen)
	if errors.Is(err, sql.ErrNoRows) {
		err = ErrNotFound
	}
	d.CreatedAt, d.LastSeen = time.UnixMilli(created).UTC(), time.UnixMilli(seen).UTC()
	return d, err
}

// Authenticate returns the device that owns a key, or ErrNotFound.
func (s *Store) Authenticate(ctx context.Context, token string) (api.Device, error) {
	d, err := scanDevice(s.db.QueryRowContext(ctx, deviceCols+` WHERE token_hash=?`, hashSecret(token)))
	if err != nil {
		return d, err
	}
	if now := s.now(); now.Sub(d.LastSeen) > seenEvery {
		if _, err := s.db.ExecContext(ctx, `UPDATE devices SET last_seen=? WHERE id=?`, now.UnixMilli(), d.ID); err != nil {
			return d, err
		}
	}
	return d, nil
}

// Devices lists the linked devices.
func (s *Store) Devices(ctx context.Context) ([]api.Device, error) {
	rows, err := s.db.QueryContext(ctx, deviceCols+` ORDER BY name_key`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []api.Device{}
	for rows.Next() {
		d, err := scanDevice(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// RemoveDevice revokes a device's key. Its files are left alone.
func (s *Store) RemoveDevice(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM devices WHERE id=?`, id)
	if err != nil {
		return err
	}
	if n, err := res.RowsAffected(); err != nil || n == 0 {
		return errors.Join(err, ErrNotFound)
	}
	return nil
}
