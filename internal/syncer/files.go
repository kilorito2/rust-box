package syncer

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf16"

	"rust-box/internal/api"
)

const (
	tmpDir   = api.MetaDir + "/tmp"
	trashDir = api.MetaDir + "/trash"
)

// folder does every operation on the synced folder. os.Root guarantees that none
// of them leaves it, not even through a link.
type folder struct {
	root   *os.Root
	client string
	now    func() time.Time
}

func openFolder(dir, client string, mustExist bool) (*folder, error) {
	if mustExist {
		if _, err := os.Stat(filepath.Join(dir, api.MetaDir, "state.db")); err != nil {
			return nil, errors.Join(ErrFolderMissing, err)
		}
	} else if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	root, err := os.OpenRoot(dir)
	if err != nil {
		return nil, err
	}
	f := &folder{root: root, client: client, now: time.Now}
	for _, d := range []string{tmpDir, trashDir} {
		if err := root.MkdirAll(d, 0o700); err != nil {
			_ = root.Close()
			return nil, err
		}
	}
	hide(filepath.Join(dir, api.MetaDir))
	return f, nil
}

// cleanTemp discards half-finished downloads. Only called with the state locked.
func (f *folder) cleanTemp() {
	entries, err := fs.ReadDir(f.root.FS(), tmpDir)
	if err != nil {
		return
	}
	for _, e := range entries {
		_ = f.root.Remove(tmpDir + "/" + e.Name())
	}
}

func (f *folder) exists(p string) (bool, error) {
	_, err := f.root.Lstat(p)
	if errors.Is(err, fs.ErrNotExist) || isNotDir(err) {
		return false, nil
	}
	return err == nil, err
}

// twin tells whether a and b are two different things that exist at once. On
// Windows, two names that differ only in case are always the same one.
func (f *folder) twin(a, b string) (bool, error) {
	y, err := f.root.Lstat(b)
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	x, err := f.root.Lstat(a)
	return err == nil && !os.SameFile(x, y), err
}

// hash reads the file and confirms it didn't change while being read.
func (f *folder) hash(p string) (string, found, error) {
	file, err := f.root.Open(p)
	if err != nil {
		return "", found{}, err
	}
	defer file.Close()
	before, err := file.Stat()
	if err != nil {
		return "", found{}, err
	}
	h := sha256.New()
	n, err := io.Copy(h, file)
	if err != nil {
		return "", found{}, err
	}
	after, err := file.Stat()
	if err != nil {
		return "", found{}, err
	}
	if n != before.Size() || after.Size() != before.Size() || !after.ModTime().Equal(before.ModTime()) {
		return "", found{}, errChanging
	}
	return hex.EncodeToString(h.Sum(nil)), found{Path: p, Size: n, MTime: before.ModTime().UnixNano()}, nil
}

var errChanging = errors.New("the file is being modified")

// rename retries for a moment: antivirus and indexers hold on to freshly written files.
func (f *folder) rename(from, to string) (err error) {
	for i := 0; i < 6; i++ {
		if err = f.root.Rename(from, to); err == nil || errors.Is(err, fs.ErrNotExist) {
			return err
		}
		time.Sleep(time.Duration(i+1) * 20 * time.Millisecond)
	}
	return err
}

// place publishes a temporary file at its destination without overwriting anything that showed up there.
func (f *folder) place(tmp, dst string) error {
	err := f.root.Link(tmp, dst) // atomic: fails if the destination exists
	if err == nil {
		_ = f.root.Remove(tmp) // if it's left over, it gets cleaned up at startup
		return nil
	}
	if errors.Is(err, fs.ErrExist) {
		return err
	}
	// FAT and exFAT have no hard links.
	if ok, statErr := f.exists(dst); statErr != nil {
		return statErr
	} else if ok {
		return fs.ErrExist
	}
	return f.rename(tmp, dst)
}

// toTrash moves a file to the local trash, keeping its path.
func (f *folder) toTrash(p string) (string, error) {
	dst := fmt.Sprintf("%s/%s-%s/%s", trashDir, f.now().Format(trashStamp), rand.Text()[:6], p)
	if err := f.root.MkdirAll(path.Dir(dst), 0o700); err != nil {
		return "", err
	}
	return dst, f.rename(p, dst)
}

// conflictName builds "name (conflict <client> <date>).ext".
func conflictName(p, client string, at time.Time, n int) string {
	dir, name := path.Split(p)
	ext := path.Ext(name)
	stem := strings.TrimSuffix(name, ext)
	if stem == "" { // ".env" has no extension
		stem, ext = name, ""
	}
	suffix := fmt.Sprintf(" (conflict %s %s)", client, at.Format(trashStamp))
	if n > 1 {
		suffix = fmt.Sprintf(" (conflict %s %s %d)", client, at.Format(trashStamp), n)
	}
	units := func(s string) int { return len(utf16.Encode([]rune(s))) }
	if units(ext) > 40 { // a very long "extension" is part of the name
		stem, ext = name, ""
	}
	r := []rune(stem)
	for len(r) > 1 && units(string(r))+units(suffix)+units(ext) > 255 {
		r = r[:len(r)-1]
	}
	return dir + string(r) + suffix + ext
}

// toConflict renames from as a conflict copy of p and returns the name.
func (f *folder) toConflict(from, p string) (string, error) {
	for n := 1; n < 1000; n++ {
		dst := conflictName(p, f.client, f.now(), n)
		ok, err := f.exists(dst)
		if err != nil {
			return "", err
		}
		if !ok {
			if err := f.root.MkdirAll(path.Dir(dst), 0o755); err != nil {
				return "", err
			}
			return dst, f.rename(from, dst)
		}
	}
	return "", errors.New("too many conflict copies")
}

// clearWay sets aside whatever prevents creating p: a file where a folder is
// needed, or a folder where the file goes.
func (f *folder) clearWay(p string) (moved string, err error) {
	for i, c := range p {
		if c != '/' {
			continue
		}
		info, err := f.root.Lstat(p[:i])
		if errors.Is(err, fs.ErrNotExist) {
			return "", nil
		}
		if err != nil {
			return "", err
		}
		if info.Mode().IsRegular() {
			return f.toConflict(p[:i], p[:i])
		}
	}
	info, err := f.root.Lstat(p)
	if errors.Is(err, fs.ErrNotExist) {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	if info.IsDir() {
		if f.root.Remove(p) == nil { // it was empty
			return "", nil
		}
		return f.toConflict(p, p)
	}
	return "", nil
}

// removeDir removes an empty folder. If all that is left are files that aren't
// synced (Thumbs.db and the like), it goes to the trash whole. ok is false if it
// holds anything else.
func (f *folder) removeDir(p string) (ok bool, err error) {
	if err := f.root.Remove(p); err == nil || errors.Is(err, fs.ErrNotExist) {
		return true, nil
	}
	junk := true
	err = fs.WalkDir(f.root.FS(), p, func(q string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if q != p && !ignored(q) {
			junk = false
			return fs.SkipAll
		}
		return nil
	})
	if err != nil || !junk {
		return false, err
	}
	_, err = f.toTrash(p)
	return err == nil, err
}

// stage receives content into a temporary file, checks the hash and leaves it
// ready, with its original time.
func (f *folder) stage(fill func(io.Writer) (content, error)) (s staged, err error) {
	name := f.tempName()
	file, err := f.root.OpenFile(name, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o644)
	if err != nil {
		return s, err
	}
	defer func() {
		if err != nil {
			_ = file.Close()
			_ = f.root.Remove(name)
		}
	}()
	h := sha256.New()
	c, err := fill(io.MultiWriter(file, h))
	if err != nil {
		return s, err
	}
	if hex.EncodeToString(h.Sum(nil)) != c.Hash {
		return s, errors.New("the downloaded content arrived damaged")
	}
	if err = file.Sync(); err != nil {
		return s, err
	}
	if err = file.Close(); err != nil {
		return s, err
	}
	return f.finishStage(name, c)
}

// staged is a complete, verified file, ready to be published.
type staged struct {
	tmp  string
	base Base
	info found
}

func (f *folder) tempName() string { return tmpDir + "/download-" + rand.Text() }

func (f *folder) finishStage(name string, c content) (s staged, err error) {
	if c.MTime > 0 {
		t := time.UnixMilli(c.MTime)
		_ = f.root.Chtimes(name, t, t) // without the original time the file is just as good
	}
	st, err := f.root.Lstat(name)
	if err != nil {
		return s, err
	}
	return staged{tmp: name, base: c.Base, info: found{Size: st.Size(), MTime: st.ModTime().UnixNano()}}, nil
}

// reuse takes out of the trash content that is needed elsewhere: that way moving a
// large file on one device doesn't force the others to download it again.
func (f *folder) reuse(trashed string, c content) (s staged, ok bool) {
	hash, _, err := f.hash(trashed)
	if err != nil || hash != c.Hash {
		return s, false
	}
	name := f.tempName()
	if f.rename(trashed, name) != nil {
		return s, false
	}
	s, err = f.finishStage(name, c)
	return s, err == nil
}

const trashStamp = "2006-01-02 15.04.05"

// purgeTrash removes from the trash whatever went in before cutoff.
func (f *folder) purgeTrash(cutoff time.Time) error {
	entries, err := fs.ReadDir(f.root.FS(), trashDir)
	if err != nil {
		return err
	}
	var errs error
	for _, e := range entries {
		if len(e.Name()) < len(trashStamp) {
			continue
		}
		at, err := time.ParseInLocation(trashStamp, e.Name()[:len(trashStamp)], time.Local)
		if err == nil && at.Before(cutoff) {
			errs = errors.Join(errs, f.root.RemoveAll(trashDir+"/"+e.Name()))
		}
	}
	return errs
}
