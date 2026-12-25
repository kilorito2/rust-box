//go:build !windows

package syncer

import (
	"io/fs"
	"path/filepath"
	"strings"

	"github.com/fsnotify/fsnotify"

	"rust-box/internal/api"
)

// watcher reports changes at any level of the folder.
type watcher struct {
	events chan string // relative path; "" if notifications were lost
	dir    string
	fs     *fsnotify.Watcher
	done   chan struct{}
}

func newWatcher(dir string) (*watcher, error) {
	n, err := fsnotify.NewWatcher()
	if err != nil {
		return nil, err
	}
	w := &watcher{events: make(chan string, 256), dir: dir, fs: n, done: make(chan struct{})}
	go func() {
		defer close(w.done)
		for {
			select {
			case ev, ok := <-n.Events:
				if !ok {
					return
				}
				rel, err := filepath.Rel(dir, ev.Name)
				if err != nil {
					rel = ""
				}
				w.send(filepath.ToSlash(rel))
			case _, ok := <-n.Errors:
				if !ok {
					return
				}
				w.send("")
			}
		}
	}()
	return w, nil
}

// send doesn't block: with the queue full there's already a pending cycle that will see it.
func (w *watcher) send(p string) {
	select {
	case w.events <- p:
	default:
	}
}

// refresh watches new folders: inotify isn't recursive.
func (w *watcher) refresh(root fs.FS) {
	have := map[string]bool{}
	for _, p := range w.fs.WatchList() {
		have[p] = true
	}
	_ = fs.WalkDir(root, ".", func(p string, d fs.DirEntry, err error) error {
		if err != nil || !d.IsDir() {
			return nil
		}
		if strings.EqualFold(p, api.MetaDir) || (p != "." && ignored(p)) {
			return fs.SkipDir
		}
		if full := filepath.Join(w.dir, filepath.FromSlash(p)); !have[full] {
			_ = w.fs.Add(full) // if the inotify limit runs out, the rescan remains
		}
		return nil
	})
}

func (w *watcher) close() { _ = w.fs.Close(); <-w.done }
