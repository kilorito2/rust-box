package storage

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"time"

	"rust-box/internal/api"
)

// Disk implements Blobs in a local folder.
type Disk struct{ dir, tmp string }

// NewDisk prepares the folder and discards uploads that were left half done.
func NewDisk(dir string) (*Disk, error) {
	d := &Disk{dir: dir, tmp: filepath.Join(dir, "tmp")}
	if err := os.MkdirAll(d.tmp, 0o700); err != nil {
		return nil, err
	}
	stale, err := filepath.Glob(filepath.Join(d.tmp, "upload-*"))
	if err != nil {
		return nil, err
	}
	for _, f := range stale {
		_ = os.Remove(f) // a stray temporary file is no reason not to start
	}
	return d, nil
}

func (d *Disk) path(sha string) (string, error) {
	if !api.ValidSHA256(sha) {
		return "", errors.New("invalid hash")
	}
	return filepath.Join(d.dir, sha[:2], sha), nil
}

// Put writes to a temporary file, checks the hash and only then renames it.
func (d *Disk) Put(ctx context.Context, sha string, r io.Reader) (size int64, err error) {
	dst, err := d.path(sha)
	if err != nil {
		return 0, err
	}
	f, err := os.CreateTemp(d.tmp, "upload-*")
	if err != nil {
		return 0, err
	}
	defer func() {
		_ = f.Close()
		_ = os.Remove(f.Name()) // gone already once it has been renamed
	}()

	h := sha256.New()
	if size, err = io.Copy(io.MultiWriter(f, h), r); err != nil {
		return 0, wrapNoSpace(err)
	}
	if hex.EncodeToString(h.Sum(nil)) != sha {
		return 0, ErrHashMismatch
	}
	if err = ctx.Err(); err != nil {
		return 0, err
	}
	if err = f.Sync(); err != nil {
		return 0, wrapNoSpace(err)
	}
	if err = f.Close(); err != nil {
		return 0, err
	}
	if st, statErr := os.Stat(dst); statErr == nil && st.Size() == size {
		return size, nil
	}
	if err = os.MkdirAll(filepath.Dir(dst), 0o700); err != nil {
		return 0, err
	}
	// On Windows, antivirus software may hold on to a freshly written file.
	for i := 0; ; i++ {
		if err = os.Rename(f.Name(), dst); err == nil {
			return size, nil
		}
		if i == 10 {
			return 0, err
		}
		time.Sleep(50 * time.Millisecond)
	}
}

// Open opens the stored content.
func (d *Disk) Open(_ context.Context, sha string) (io.ReadCloser, error) {
	p, err := d.path(sha)
	if err != nil {
		return nil, err
	}
	f, err := os.Open(p)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	return f, nil
}

// Has tells whether the content is stored.
func (d *Disk) Has(_ context.Context, sha string) (int64, bool, error) {
	p, err := d.path(sha)
	if err != nil {
		return 0, false, err
	}
	st, err := os.Stat(p)
	if errors.Is(err, fs.ErrNotExist) {
		return 0, false, nil
	}
	if err != nil {
		return 0, false, err
	}
	return st.Size(), true, nil
}

// Delete removes a piece of content.
func (d *Disk) Delete(_ context.Context, sha string) error {
	p, err := d.path(sha)
	if err != nil {
		return err
	}
	if err := os.Remove(p); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	return nil
}

func wrapNoSpace(err error) error {
	if isNoSpace(err) {
		return errors.Join(ErrNoSpace, err)
	}
	return err
}
