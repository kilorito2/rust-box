package syncer

import (
	"io/fs"
	"path"
	"strings"
	"time"

	"rust-box/internal/api"
)

// found is a file or folder seen on the disk.
type found struct {
	Path  string
	IsDir bool
	Size  int64
	MTime int64
}

// snapshot is the result of walking the folder. blocked gathers what exists but
// couldn't be read or can't be synced: it doesn't count as deleted.
type snapshot struct {
	files   map[string]found
	blocked map[string]obstacle // by key (file or folder)
}

// obstacle is something that isn't synced. Without a reason there's no need to report it.
type obstacle struct{ Path, Reason string }

func (s snapshot) isBlocked(key string) bool {
	if len(s.blocked) == 0 {
		return false
	}
	for k := key; k != "."; k = path.Dir(k) {
		if _, ok := s.blocked[k]; ok {
			return true
		}
	}
	return false
}

var ignoredNames = map[string]bool{"thumbs.db": true, "desktop.ini": true, ".ds_store": true}

// ignored discards temporary files from editors, Office and browsers.
func ignored(p string) bool {
	for _, seg := range strings.Split(strings.ToLower(p), "/") {
		if ignoredNames[seg] || strings.HasPrefix(seg, "~$") || strings.HasPrefix(seg, ".~") || strings.HasSuffix(seg, "~") {
			return true
		}
		switch path.Ext(seg) {
		case ".tmp", ".temp", ".part", ".partial", ".crdownload", ".download", ".swp", ".swx":
			return true
		}
	}
	return false
}

// scan walks the folder without following links.
func scan(root fs.FS) (snapshot, error) {
	out := snapshot{files: map[string]found{}, blocked: map[string]obstacle{}}
	err := fs.WalkDir(root, ".", func(p string, d fs.DirEntry, err error) error {
		if p == "." {
			return err // without access to the root nothing can be concluded
		}
		key := api.Key(p)
		if err != nil {
			out.blocked[key] = obstacle{p, err.Error()}
			if d != nil && d.IsDir() {
				return fs.SkipDir
			}
			return nil
		}
		if key == api.MetaDir {
			return fs.SkipDir
		}
		skip := func(reason string) error {
			if reason != "" {
				out.blocked[key] = obstacle{p, reason}
			}
			if d.IsDir() {
				return fs.SkipDir
			}
			return nil
		}
		if ignored(p) {
			return skip("")
		}
		if err := api.ValidatePath(p); err != nil {
			return skip(err.Error())
		}
		if other, dup := out.files[key]; dup {
			return skip("differs only in case from " + other.Path)
		}
		if d.IsDir() {
			out.files[key] = found{Path: p, IsDir: true}
			return nil
		}
		if systemLink(d) {
			// "My Pictures" and company, inside Documents: Windows puts them there.
			out.blocked[key] = obstacle{Path: p}
			return nil
		}
		if !d.Type().IsRegular() {
			return skip("it's a link or a special file, and those aren't synced")
		}
		info, err := fs.Stat(root, p)
		if err != nil {
			// It may have just been deleted; the next walk confirms it.
			return skip(err.Error())
		}
		out.files[key] = found{Path: p, Size: info.Size(), MTime: info.ModTime().UnixNano()}
		return nil
	})
	return out, err
}

// settling means the file was modified moments ago and may still be being
// written. A time in the future doesn't count, or it would never sync.
func (f found) settling(now time.Time, quiet time.Duration) bool {
	age := now.Sub(time.Unix(0, f.MTime))
	return age >= 0 && age < quiet
}
