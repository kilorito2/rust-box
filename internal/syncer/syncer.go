// Package syncer keeps a local folder identical to the server's.
package syncer

import (
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log/slog"
	"net/http"
	"path"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"rust-box/internal/api"
)

// Config holds the client options. Zero durations use a sensible value.
type Config struct {
	Dir     string       // folder to sync
	HTTP    *http.Client // knows how to reach the server (see package link)
	BaseURL string
	Token   string
	Client  string // name of this device
	// MustExist avoids creating the folder if it's missing: one that was already
	// synced and isn't there may be an unplugged disk.
	MustExist bool

	Poll      time.Duration // how often to check the server
	Rescan    time.Duration // how often to walk the folder even without notifications
	Quiet     time.Duration // wait since the last change before uploading a file
	TrashDays int           // days to keep the local trash; 0 = forever
	Log       *slog.Logger
}

const (
	defaultPoll   = 2 * time.Second
	defaultRescan = 30 * time.Second
	defaultQuiet  = 500 * time.Millisecond
	maxBackoff    = 15 * time.Second
	transfers     = 4         // files transferred at the same time
	linkAbove     = 1 << 20   // from this size up, always ask whether the server already has it
	maxAhead      = transfers // finished results that may wait to be recorded
)

// Errors the interface explains differently.
var (
	// ErrFolderMissing means the synced folder isn't there.
	ErrFolderMissing = errors.New("the synced folder can't be found")
	// ErrUnlinked means the server no longer recognizes this device.
	ErrUnlinked = errors.New("this device was unlinked")
)

// errReplan cuts the cycle short: a folder changed its name and the paths already
// planned may be wrong.
var errReplan = errors.New("has to be compared again")

// Syncer syncs a folder. Except for Status and Kick, it can't be used from several
// goroutines.
type Syncer struct {
	cfg    Config
	log    *slog.Logger
	folder *folder
	state  *state
	remote *remote

	entries map[string]api.Entry // last view of the server, by key
	known   map[string]bool      // hashes the server ever had
	cursor  int64
	hashes  map[string]cached // hashes of files not synced yet
	dirs    map[string]string // folders that exist here: key → real name
	trashed map[string]string // hash → where it ended up in the local trash

	scanTook time.Duration // how long the last walk took
	kick     chan struct{}
	status   statusBoard
}

type cached struct {
	found
	hash string
}

// New opens the folder and its state. It fails if another client is using it.
func New(ctx context.Context, cfg Config) (*Syncer, error) {
	if !api.ValidClientName(cfg.Client) {
		return nil, fmt.Errorf("invalid device name: %q (letters, numbers, space, dot and dashes; up to 40)", cfg.Client)
	}
	if cfg.Token == "" || cfg.HTTP == nil {
		return nil, errors.New("the connection to the server is missing")
	}
	def := func(d *time.Duration, v time.Duration) {
		if *d == 0 {
			*d = v
		}
		*d = max(*d, 0)
	}
	def(&cfg.Poll, defaultPoll)
	def(&cfg.Rescan, defaultRescan)
	def(&cfg.Quiet, defaultQuiet)
	if cfg.Log == nil {
		cfg.Log = slog.Default()
	}
	f, err := openFolder(cfg.Dir, cfg.Client, cfg.MustExist)
	if err != nil {
		return nil, err
	}
	st, err := openState(ctx, filepath.Join(cfg.Dir, api.MetaDir, "state.db"))
	if err != nil {
		_ = f.root.Close()
		return nil, err
	}
	f.cleanTemp()
	return &Syncer{cfg: cfg, log: cfg.Log, folder: f, state: st, kick: make(chan struct{}, 1),
		remote:  &remote{base: strings.TrimRight(cfg.BaseURL, "/"), token: cfg.Token, http: cfg.HTTP},
		entries: map[string]api.Entry{}, known: map[string]bool{}, hashes: map[string]cached{}, dirs: map[string]string{}, trashed: map[string]string{}}, nil
}

// Close releases the folder.
func (s *Syncer) Close() error { return errors.Join(s.state.close(), s.folder.root.Close()) }

// pull brings the server's changes. changed tells whether there were any.
func (s *Syncer) pull(ctx context.Context) (changed bool, err error) {
	for {
		page, err := s.remote.changes(ctx, s.cursor)
		if hasCode(err, api.CodeUnauthorized) {
			return false, ErrUnlinked
		}
		if err != nil {
			return false, err
		}
		if page.ServerID == "" {
			return false, errors.New("the server didn't identify itself")
		}
		other, err := s.state.useServer(ctx, page.ServerID)
		if err != nil {
			return false, err
		}
		changed = changed || other || len(page.Changes) > 0
		// Another server, or the same one restored from an old copy: start from scratch.
		if s.cursor > 0 && (other || page.LatestSeq < s.cursor) {
			s.log.Warn("the server's history changed, comparing everything again")
			s.cursor, s.entries, s.known = 0, map[string]api.Entry{}, map[string]bool{}
			continue
		}
		for _, e := range page.Changes {
			if e.Seq <= s.cursor {
				return false, errors.New("the server sent changes out of order")
			}
			s.cursor = e.Seq
			// The server isn't trusted: an invalid path never reaches the disk.
			if err := api.ValidatePath(e.Path); err != nil || (!e.IsDir && !api.ValidSHA256(e.SHA256)) {
				s.log.Warn("ignoring an invalid entry from the server", "path", e.Path)
				continue
			}
			if !ignored(e.Path) {
				s.learn(e)
			}
		}
		if !page.HasMore {
			return changed, nil
		}
		if len(page.Changes) == 0 {
			return false, errors.New("the server sent an empty page")
		}
	}
}

func (s *Syncer) learn(e api.Entry) {
	s.entries[api.Key(e.Path)] = e
	if !e.IsDir {
		s.known[e.SHA256] = true
	}
}

type task struct {
	key    string
	action Action
	path   string // local name if it exists, otherwise the remote one
	local  *cached
	remote *api.Entry
}

// transfer tells whether the task moves content over the network.
func (t task) transfer() bool {
	switch t.action {
	case Upload:
		return !t.local.IsDir
	case Download, Conflict:
		return !t.remote.IsDir
	}
	return false
}

// Cycle does a full sync. again means there is work left that should be resumed
// right away. An error means the server isn't available or the folder couldn't be
// read; problems with a single file stay in Status and are retried in the next
// cycle.
func (s *Syncer) Cycle(ctx context.Context) (again bool, err error) {
	if _, err := s.pull(ctx); err != nil {
		return false, err
	}
	return s.reconcile(ctx)
}

func (s *Syncer) reconcile(ctx context.Context) (again bool, err error) {
	tasks, again, err := s.plan(ctx)
	if err != nil {
		return false, err
	}
	s.status.start(tasks)
	defer s.status.finish()
	var down, up []task
	for _, t := range tasks {
		if t.transfer() {
			if t.action == Upload {
				up = append(up, t)
			} else {
				down = append(down, t)
			}
			continue
		}
		if err := ctx.Err(); err != nil {
			return false, err
		}
		redo, err := s.run(ctx, t)
		if stop, err := s.settle(t, &again, redo, err); stop {
			return again, err
		}
	}
	// Downloads first: they may set aside a file that then uploads under another name.
	for _, moves := range [][]task{down, up} {
		if stop, err := s.transfer(ctx, moves, &again); stop {
			return again, err
		}
	}
	return again, nil
}

// settle records how a task ended. stop means the cycle must be cut short.
func (s *Syncer) settle(t task, again *bool, redo bool, err error) (stop bool, fatal error) {
	switch {
	case err == nil:
		*again = *again || redo
		s.status.done(t)
	case errors.Is(err, errReplan):
		*again = true
		return true, nil
	case errors.Is(err, context.Canceled) || unavailable(err):
		return true, err
	case hasCode(err, api.CodeUnauthorized):
		return true, ErrUnlinked
	case hasCode(err, api.CodeVersionConflict, api.CodeNotFound):
		*again = true // another device got there first: compare again
	default:
		s.problem(t.key, t.path, err)
	}
	return false, nil
}

// problem puts a file that couldn't be synced in plain sight.
func (s *Syncer) problem(key, path string, err error) {
	reason := err.Error()
	var ae *apiError
	switch {
	case errors.As(err, &ae):
		reason = ae.Message
	case inUse(err):
		reason = "it's open in another program"
	case diskFull(err):
		reason = "this disk is full"
	case errors.Is(err, fs.ErrPermission):
		reason = "the system doesn't allow reading or changing it"
	}
	if s.status.problem(key, path, reason) {
		s.log.Warn("couldn't sync, will retry", "path", path, "err", err)
	}
}

func (s *Syncer) plan(ctx context.Context) (tasks []task, again bool, err error) {
	// If the folder vanished (unplugged disk) those aren't deletions.
	if _, err := s.folder.root.Lstat(api.MetaDir + "/state.db"); err != nil {
		return nil, false, errors.Join(ErrFolderMissing, err)
	}
	began := time.Now()
	snap, err := scan(s.folder.root.FS())
	if err != nil {
		return nil, false, fmt.Errorf("read the folder: %w", err)
	}
	s.scanTook = time.Since(began)
	s.status.newRound()
	for k, b := range snap.blocked {
		if e, ok := s.entries[k]; ok && !e.Deleted && b.Reason == "" {
			b.Reason = "on this device, Windows uses that name for something else"
		}
		if b.Reason != "" {
			s.problem(k, b.Path, errors.New(b.Reason))
		}
	}
	s.dirs = map[string]string{}
	keys := make(map[string]bool, len(snap.files))
	for k, f := range snap.files {
		keys[k] = true
		if f.IsDir {
			s.dirs[k] = f.Path
		}
	}
	for k := range s.state.files {
		keys[k] = true
	}
	for k := range s.entries {
		keys[k] = true
	}
	for k := range s.hashes {
		if _, ok := snap.files[k]; !ok {
			delete(s.hashes, k)
		}
	}

	now := s.folder.now()
	for key := range keys {
		if ctx.Err() != nil {
			return nil, false, ctx.Err()
		}
		if snap.isBlocked(key) {
			continue
		}
		t := task{key: key}
		var local *Local
		var base *Base
		var rem *Remote
		rec, known := s.state.files[key]
		if known {
			base, t.path = &rec.Base, rec.Path
		}
		if e, ok := s.entries[key]; ok {
			rem, t.remote, t.path = &Remote{Version: e.Version, Hash: hashOf(e), Deleted: e.Deleted}, &e, e.Path
		}
		if f, ok := snap.files[key]; ok {
			t.path = f.Path
			c, err := s.identify(key, f, now)
			if errors.Is(err, errChanging) {
				again = true
				continue
			}
			if errors.Is(err, fs.ErrNotExist) {
				again = true // it was deleted during the walk
				continue
			}
			if err != nil {
				s.problem(key, f.Path, err)
				continue
			}
			t.local, local = &c, &Local{Hash: c.hash}
		}
		t.action = Decide(local, base, rem)
		if t.action == None && known && local != nil {
			switch {
			case path.Base(t.local.Path) != path.Base(rec.Path) && path.Base(t.local.Path) != path.Base(t.remote.Path):
				t.action = Upload // only the case of the name changed
			case t.local.Path != rec.Path || t.local.MTime != rec.MTime:
				if err := s.synced(ctx, key, t.local.found, rec.Base); err != nil {
					return nil, false, err
				}
			}
		}
		if t.action != None {
			tasks = append(tasks, t)
		}
	}
	sort.Slice(tasks, func(i, j int) bool {
		a, b := tasks[i], tasks[j]
		if a.action != b.action {
			return a.action < b.action
		}
		if a.action == DeleteRemote || a.action == TrashLocal {
			return a.key > b.key // what's inside before the folder
		}
		return a.key < b.key
	})
	return tasks, again, nil
}

func hashOf(e api.Entry) string {
	if e.IsDir {
		return dirHash
	}
	return e.SHA256
}

// identify returns a file's hash, without rereading it if size and time haven't changed.
func (s *Syncer) identify(key string, f found, now time.Time) (cached, error) {
	if f.IsDir {
		return cached{found: f, hash: dirHash}, nil
	}
	if rec, ok := s.state.files[key]; ok && rec.Hash != dirHash && rec.Size == f.Size && rec.MTime == f.MTime {
		return cached{found: f, hash: rec.Hash}, nil
	}
	if c, ok := s.hashes[key]; ok && c.Size == f.Size && c.MTime == f.MTime {
		c.Path = f.Path
		return c, nil
	}
	if f.settling(now, s.cfg.Quiet) {
		return cached{}, errChanging
	}
	hash, info, err := s.folder.hash(f.Path)
	if err != nil {
		return cached{}, err
	}
	c := cached{found: info, hash: hash}
	s.hashes[key] = c
	return c, nil
}

// run executes the tasks that don't transfer content.
func (s *Syncer) run(ctx context.Context, t task) (again bool, err error) {
	switch t.action {
	case Forget:
		return false, s.state.forget(ctx, t.key)
	case Adopt:
		return s.adopt(ctx, t)
	case DeleteRemote:
		return s.deleteRemote(ctx, t)
	case TrashLocal:
		return s.trashLocal(ctx, t)
	case Download, Conflict:
		return s.makeDir(ctx, t)
	case Upload:
		e, err := s.remote.put(ctx, t.local.Path, s.baseVersion(t), *t.local)
		if err != nil {
			return false, err
		}
		return false, s.uploaded(ctx, t, e)
	}
	return false, fmt.Errorf("unknown action: %v", t.action)
}

func (s *Syncer) synced(ctx context.Context, key string, f found, b Base) error {
	delete(s.hashes, key)
	return s.state.set(ctx, key, record{Base: b, Path: f.Path, Size: f.Size, MTime: f.MTime})
}

// adopt records that both ends already match. If another device changed the case of
// the name, it changes it here too.
func (s *Syncer) adopt(ctx context.Context, t task) (bool, error) {
	f := t.local.found
	name := path.Base(t.remote.Path)
	renamed := path.Base(f.Path) != name
	if renamed {
		to := join(path.Dir(f.Path), name)
		// Where case tells files apart, the name may be taken by another one that just
		// showed up, and renaming would overwrite it.
		if twin, err := s.folder.twin(f.Path, to); err != nil || twin {
			return twin, err
		}
		if err := s.folder.rename(f.Path, to); err != nil {
			return false, err
		}
		f.Path = to
	}
	if err := s.synced(ctx, t.key, f, Base{Version: t.remote.Version, Hash: hashOf(*t.remote)}); err != nil {
		return false, err
	}
	if renamed && f.IsDir {
		return true, errReplan
	}
	return false, nil
}

func (s *Syncer) deleteRemote(ctx context.Context, t task) (bool, error) {
	// Some editors delete and recreate when saving: confirm before spreading it.
	// Something of the other type with that name doesn't count: what was there is gone.
	info, err := s.folder.root.Lstat(t.path)
	switch {
	case err == nil && info.IsDir() == t.remote.IsDir:
		return true, nil
	case err != nil && !errors.Is(err, fs.ErrNotExist) && !isNotDir(err):
		return false, err
	}
	e, err := s.remote.delete(ctx, t.remote.Path, t.remote.Version)
	if hasCode(err, api.CodePathCollision) {
		return false, nil // another device put something inside: the folder comes back with it
	}
	if err != nil {
		return false, err
	}
	s.learn(e)
	s.log.Info("deleted here, sent to the server", "path", t.path)
	return false, s.state.forget(ctx, t.key)
}

func (s *Syncer) trashLocal(ctx context.Context, t task) (bool, error) {
	if t.local.IsDir {
		gone, err := s.folder.removeDir(t.local.Path)
		if err != nil {
			return false, err
		}
		if !gone && s.tracksInside(t.key) {
			return false, nil // something inside still has to go: retried later
		}
		// If something that's only here remains, forgetting the folder uploads it again with that.
		return !gone, s.state.forget(ctx, t.key)
	}
	kept, err := s.setAside(t.path, t.local.hash)
	if err != nil {
		return false, err
	}
	if kept != "" {
		s.log.Warn("edited while being deleted, keeping it", "path", t.path, "copy", kept)
	} else {
		s.log.Info("deleted on another device, sent to the local trash", "path", t.path)
	}
	return kept != "", s.state.forget(ctx, t.key)
}

func (s *Syncer) tracksInside(key string) bool {
	for k := range s.state.files {
		if strings.HasPrefix(k, key+"/") {
			return true
		}
	}
	return false
}

// setAside sends a file to the local trash. If it no longer has the expected
// content, it was just edited: it becomes a conflict copy instead of going to the trash.
func (s *Syncer) setAside(p, wantHash string) (conflict string, err error) {
	trashed, err := s.folder.toTrash(p)
	if err != nil {
		return "", err
	}
	if hash, _, err := s.folder.hash(trashed); err == nil && hash == wantHash {
		s.trashed[hash] = trashed
		return "", nil
	}
	return s.folder.toConflict(trashed, p)
}

// localPath translates a server path to this device's: folders that already exist
// keep the case they have here.
func (s *Syncer) localPath(p string) string {
	dir, name := path.Split(p)
	if dir == "" {
		return name
	}
	dir = strings.TrimSuffix(dir, "/")
	if have, ok := s.dirs[api.Key(dir)]; ok {
		return have + "/" + name
	}
	return s.localPath(dir) + "/" + name
}

func join(dir, name string) string {
	if dir == "." {
		return name
	}
	return dir + "/" + name
}

// makeRoom sets aside whatever takes the place of a path coming from the server
// and gets its parent folder ready. aside is the name of the conflict copy, if one
// had to be made.
func (s *Syncer) makeRoom(t task) (dst, aside string, err error) {
	dst = s.localPath(t.remote.Path)
	switch {
	case t.local == nil:
		aside, err = s.folder.clearWay(dst)
	case t.local.IsDir:
		var gone bool
		if gone, err = s.folder.removeDir(t.local.Path); err == nil && !gone {
			aside, err = s.folder.toConflict(t.local.Path, t.local.Path)
		}
		delete(s.dirs, t.key)
	case t.action == Conflict:
		aside, err = s.folder.toConflict(t.local.Path, t.local.Path)
	default:
		aside, err = s.setAside(t.local.Path, t.local.hash)
	}
	if err != nil {
		return dst, aside, err
	}
	if aside != "" {
		s.log.Warn("conflict: keeping both versions", "path", dst, "copy", aside)
	}
	return dst, aside, s.mkdirs(path.Dir(dst))
}

func (s *Syncer) mkdirs(dir string) error {
	if dir == "." {
		return nil
	}
	if err := s.folder.root.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	for d := dir; d != "."; d = path.Dir(d) {
		if _, ok := s.dirs[api.Key(d)]; !ok {
			s.dirs[api.Key(d)] = d
		}
	}
	return nil
}

func (s *Syncer) makeDir(ctx context.Context, t task) (again bool, err error) {
	dst, aside, err := s.makeRoom(t)
	if err != nil {
		return aside != "", err
	}
	if err := s.mkdirs(dst); err != nil {
		return aside != "", err
	}
	return aside != "", s.synced(ctx, t.key, found{Path: dst, IsDir: true}, Base{Version: t.remote.Version, Hash: dirHash})
}

func (s *Syncer) baseVersion(t task) int64 {
	if t.remote == nil {
		return 0
	}
	return t.remote.Version
}

func (s *Syncer) uploaded(ctx context.Context, t task, e api.Entry) error {
	if hashOf(e) != t.local.hash || e.Version < 1 || api.Key(e.Path) != t.key {
		return errors.New("the server confirmed different content")
	}
	s.learn(e)
	s.log.Info("uploaded", "path", e.Path, "version", e.Version)
	return s.synced(ctx, t.key, t.local.found, Base{Version: e.Version, Hash: hashOf(e)})
}

// moved is the result of a transfer, not recorded yet.
type moved struct {
	t     task
	entry api.Entry // upload
	stage staged    // download
	err   error
}

// transfer moves content over several connections at once. Only the network part
// is parallel: the folder and the state are always touched by this goroutine, as
// each transfer finishes.
func (s *Syncer) transfer(ctx context.Context, tasks []task, again *bool) (stop bool, fatal error) {
	if len(tasks) == 0 {
		return false, nil
	}
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	queue := make(chan func() moved)
	results := make(chan moved, maxAhead)
	for range min(transfers, len(tasks)) {
		go func() {
			for job := range queue {
				results <- job()
			}
		}()
	}
	next, running := 0, 0
	for next < len(tasks) && !stop || running > 0 {
		var send chan func() moved
		var job func() moved
		if next < len(tasks) && !stop {
			job, send = s.job(ctx, tasks[next]), queue
		}
		select {
		case send <- job:
			next++
			running++
		case m := <-results:
			running--
			if stop { // already cut short: only clean up the ones on their way
				if m.stage.tmp != "" {
					_ = s.folder.root.Remove(m.stage.tmp)
				}
				continue
			}
			redo, err := s.record(ctx, m)
			if stop, fatal = s.settle(m.t, again, redo, err); stop {
				cancel()
			}
		}
	}
	close(queue)
	return stop, fatal
}

// job prepares the network part of a task. Whatever it reads from the Syncer is
// read before moving to another goroutine.
func (s *Syncer) job(ctx context.Context, t task) func() moved {
	if t.action == Upload {
		base, try := s.baseVersion(t), s.known[t.local.hash] || t.local.Size >= linkAbove
		return func() moved {
			e, err := s.upload(ctx, t, base, try)
			return moved{t: t, entry: e, err: err}
		}
	}
	trashed := s.trashed[t.remote.SHA256]
	return func() moved {
		s.status.working(t.path)
		want := content{Base: Base{Version: t.remote.Version, Hash: t.remote.SHA256}, MTime: t.remote.MTime}
		if trashed != "" {
			if st, ok := s.folder.reuse(trashed, want); ok {
				return moved{t: t, stage: st}
			}
		}
		st, err := s.folder.stage(func(w io.Writer) (content, error) { return s.remote.download(ctx, t.remote.Path, w) })
		return moved{t: t, stage: st, err: err}
	}
}

func (s *Syncer) upload(ctx context.Context, t task, base int64, tryLink bool) (e api.Entry, err error) {
	s.status.working(t.path)
	if tryLink {
		if e, err = s.remote.put(ctx, t.local.Path, base, *t.local); !hasCode(err, api.CodeContentMissing) {
			return e, err
		}
	}
	f, err := s.folder.root.Open(t.local.Path)
	if err != nil {
		return e, err
	}
	defer f.Close()
	// If it changed after the hash was computed, the server rejects the content and
	// the next cycle recomputes it.
	return s.remote.upload(ctx, t.local.Path, base, *t.local, io.LimitReader(f, t.local.Size))
}

// record publishes and records the result of a transfer.
func (s *Syncer) record(ctx context.Context, m moved) (again bool, err error) {
	if m.t.action == Upload {
		if hasCode(m.err, api.CodeHashMismatch) || errors.Is(m.err, fs.ErrNotExist) {
			delete(s.hashes, m.t.key) // it changed while uploading
			return true, nil
		}
		if m.err != nil {
			return false, m.err
		}
		return false, s.uploaded(ctx, m.t, m.entry)
	}
	if m.err != nil {
		return false, m.err
	}
	return s.place(ctx, m.t, m.stage)
}

// place puts an already downloaded file where it belongs. On a conflict, the local
// one is kept under another name and uploads as a new file in the next cycle.
func (s *Syncer) place(ctx context.Context, t task, st staged) (again bool, err error) {
	defer s.folder.root.Remove(st.tmp) //nolint:errcheck // if it was published, it's gone
	dst, aside, err := s.makeRoom(t)
	if err != nil {
		return aside != "", err
	}
	if err := s.folder.place(st.tmp, dst); err != nil {
		if errors.Is(err, fs.ErrExist) {
			return true, nil // another file showed up in between: compare again
		}
		return aside != "", err
	}
	st.info.Path = dst
	s.log.Info("downloaded", "path", dst, "version", st.base.Version)
	return aside != "", s.synced(ctx, t.key, st.info, st.base)
}
