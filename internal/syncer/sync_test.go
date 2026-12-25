package syncer

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"math/rand"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/meta"
	"rust-box/internal/server"
	"rust-box/internal/storage"
	"rust-box/internal/testutil"
)

// cloud is a server that can be stopped, restarted and interfered with.
type cloud struct {
	t       *testing.T
	dir     string
	ts      *httptest.Server
	handler atomic.Value // http.Handler
	meta    *meta.Store
	close   func()
	// intercept, if not nil, may answer the request instead of the server.
	intercept func(next http.Handler, w http.ResponseWriter, r *http.Request)
}

func newCloud(t *testing.T) *cloud {
	c := &cloud{t: t, dir: testutil.Dir(t)}
	c.ts = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		h := c.handler.Load().(http.HandlerFunc)
		if c.intercept != nil {
			c.intercept(h, w, r)
			return
		}
		h(w, r)
	}))
	c.start("rustbox.db")
	t.Cleanup(func() { c.ts.Close(); c.close() })
	return c
}

func (c *cloud) start(db string) {
	c.t.Helper()
	m, err := meta.Open(context.Background(), filepath.Join(c.dir, db))
	if err != nil {
		c.t.Fatal(err)
	}
	b, err := storage.NewDisk(filepath.Join(c.dir, "blobs"))
	if err != nil {
		c.t.Fatal(err)
	}
	s := server.New(m, b, slog.New(slog.DiscardHandler))
	c.handler.Store(http.HandlerFunc(s.Handler().ServeHTTP))
	c.meta = m
	c.close = func() { m.Close() }
}

// stop simulates a server that is down: it cuts the connection without answering.
func (c *cloud) stop() {
	c.close()
	c.close = func() {}
	c.handler.Store(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { panic(http.ErrAbortHandler) }))
}

type pc struct {
	*Syncer
	t    *testing.T
	dir  string
	name string
	c    *cloud
}

func (c *cloud) pc(name string) *pc {
	p := &pc{t: c.t, dir: testutil.Dir(c.t), name: name, c: c}
	p.open()
	c.t.Cleanup(func() { p.Close() })
	return p
}

func testLog() *slog.Logger {
	if os.Getenv("RUSTBOX_TEST_LOG") != "" {
		return slog.Default()
	}
	return slog.New(slog.DiscardHandler)
}

// config links the device again every time: some tests change the database.
func (p *pc) config() Config {
	p.t.Helper()
	_, token, err := p.c.meta.AddDevice(context.Background(), p.name)
	if err != nil {
		p.t.Fatal(err)
	}
	return Config{Dir: p.dir, BaseURL: p.c.ts.URL, HTTP: p.c.ts.Client(), Token: token, Client: p.name, Quiet: -1, Log: testLog()}
}

// relink links the device again to a server that lost its list.
func (p *pc) relink() { p.t.Helper(); p.remote.token = p.config().Token }

func (p *pc) open() {
	p.t.Helper()
	s, err := New(context.Background(), p.config())
	if err != nil {
		p.t.Fatal(err)
	}
	p.Syncer = s
}

func (p *pc) reopen() {
	p.t.Helper()
	cfg := p.cfg
	cfg.Quiet = -1 // New already normalized it to zero, which means "the default"
	p.Close()
	s, err := New(context.Background(), cfg)
	if err != nil {
		p.t.Fatal(err)
	}
	p.Syncer = s
}

func (p *pc) sync() {
	p.t.Helper()
	for i := 0; i < 20; i++ {
		again, err := p.Cycle(context.Background())
		if err != nil {
			p.t.Fatalf("%s: %v", p.name, err)
		}
		if !again {
			return
		}
	}
	p.t.Fatalf("%s: doesn't converge", p.name)
}

func syncAll(pcs ...*pc) {
	for range 3 {
		for _, p := range pcs {
			p.t.Helper()
			p.sync()
		}
	}
}

func (p *pc) full(rel string) string { return filepath.Join(p.dir, filepath.FromSlash(rel)) }

// actual looks rel up ignoring case, as Windows does, and returns the name that
// already exists. That way the tests are valid on Linux too.
func (p *pc) actual(rel string) string {
	dir := p.dir
	for _, seg := range strings.Split(rel, "/") {
		entries, _ := os.ReadDir(dir)
		for _, e := range entries {
			if strings.EqualFold(e.Name(), seg) {
				seg = e.Name()
				break
			}
		}
		dir = filepath.Join(dir, seg)
	}
	return dir
}

func (p *pc) write(rel, content string) {
	p.t.Helper()
	if err := os.MkdirAll(filepath.Dir(p.full(rel)), 0o755); err != nil {
		p.t.Fatal(err)
	}
	if err := os.WriteFile(p.full(rel), []byte(content), 0o644); err != nil {
		p.t.Fatal(err)
	}
}

func (p *pc) rm(rel string) {
	p.t.Helper()
	if err := os.RemoveAll(p.full(rel)); err != nil {
		p.t.Fatal(err)
	}
}

func (p *pc) read(sub string, keepMeta bool) map[string]string {
	p.t.Helper()
	out := map[string]string{}
	base := p.full(sub)
	err := filepath.WalkDir(base, func(f string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(base, f)
		if d.IsDir() {
			if rel == api.MetaDir && !keepMeta {
				return fs.SkipDir
			}
			return nil
		}
		if strings.HasPrefix(d.Name(), "state.db") {
			return nil
		}
		b, err := os.ReadFile(f)
		out[filepath.ToSlash(rel)] = string(b)
		return err
	})
	if err != nil {
		p.t.Fatal(err)
	}
	return out
}

func (p *pc) tree() map[string]string { return p.read(".", false) }

func show(m map[string]string) string {
	var l []string
	for k, v := range m {
		l = append(l, k+"="+v)
	}
	sort.Strings(l)
	return strings.Join(l, "; ")
}

func (p *pc) expect(want string) {
	p.t.Helper()
	if got := show(p.tree()); got != want {
		p.t.Fatalf("%s:\n got  %q\n want %q", p.name, got, want)
	}
}

func (p *pc) expectTrash(content string) {
	p.t.Helper()
	for _, v := range p.read(trashDir, true) {
		if v == content {
			return
		}
	}
	p.t.Fatalf("%s: %q isn't in the trash", p.name, content)
}

// expectConflict checks that rel holds current and that there is a copy with other.
func (p *pc) expectConflict(rel, current, by, other string) {
	p.t.Helper()
	tree := p.tree()
	ext := filepath.Ext(rel)
	prefix := strings.TrimSuffix(rel, ext) + " (conflict " + by + " "
	for k, v := range tree {
		if strings.HasPrefix(k, prefix) && strings.HasSuffix(k, ")"+ext) && v == other && tree[rel] == current {
			return
		}
	}
	p.t.Fatalf("%s: both versions weren't kept: %s", p.name, show(tree))
}

func TestReplicatesBothWays(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("hello.txt", "1")
	a.write("docs/año/ñandú.txt", "2")
	a.write("vacío.txt", "")
	b.write("from-b.txt", "3")
	syncAll(a, b)
	want := "docs/año/ñandú.txt=2; from-b.txt=3; hello.txt=1; vacío.txt="
	a.expect(want)
	b.expect(want)

	b.write("hello.txt", "one")
	syncAll(b, a)
	if a.tree()["hello.txt"] != "one" {
		t.Fatal("the change didn't arrive")
	}
	a.expectTrash("1")

	a.rm("docs")
	syncAll(a, b)
	b.expect("from-b.txt=3; hello.txt=one; vacío.txt=")
	b.expectTrash("2")
	b.expectDirs("")
}

func TestNoLoops(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("x.txt", "1")
	syncAll(a, b)
	writes := int64(0)
	c.intercept = func(next http.Handler, w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == api.PathContent {
			atomic.AddInt64(&writes, 1)
		}
		next.ServeHTTP(w, r)
	}
	syncAll(a, b)
	a.reopen()
	syncAll(a, b)
	if atomic.LoadInt64(&writes) != 0 {
		t.Fatalf("%d transfers with nothing changed", writes)
	}
}

func TestConflicts(t *testing.T) {
	t.Run("both change it", func(t *testing.T) {
		c := newCloud(t)
		a, b := c.pc("pc1"), c.pc("pc2")
		a.write("n.txt", "base")
		syncAll(a, b)
		a.write("n.txt", "from A")
		b.write("n.txt", "from B")
		syncAll(a, b)
		a.expectConflict("n.txt", "from A", "pc2", "from B")
		b.expectConflict("n.txt", "from A", "pc2", "from B")
	})
	t.Run("both create the same name", func(t *testing.T) {
		c := newCloud(t)
		a, b := c.pc("pc1"), c.pc("pc2")
		a.write("n.txt", "from A")
		b.write("N.TXT", "from B")
		syncAll(a, b)
		if len(a.tree()) != 2 || len(b.tree()) != 2 {
			t.Fatalf("%s / %s", show(a.tree()), show(b.tree()))
		}
	})
	t.Run("same content is no conflict", func(t *testing.T) {
		c := newCloud(t)
		a, b := c.pc("pc1"), c.pc("pc2")
		a.write("n.txt", "same")
		b.write("n.txt", "same")
		syncAll(a, b)
		a.expect("n.txt=same")
		b.expect("n.txt=same")
	})
	t.Run("delete against change: the change wins", func(t *testing.T) {
		c := newCloud(t)
		a, b := c.pc("pc1"), c.pc("pc2")
		a.write("1.txt", "x")
		a.write("2.txt", "x")
		syncAll(a, b)
		a.rm("1.txt")
		b.write("1.txt", "new")
		a.write("2.txt", "new")
		b.rm("2.txt")
		syncAll(a, b)
		a.expect("1.txt=new; 2.txt=new")
		b.expect("1.txt=new; 2.txt=new")
	})
	t.Run("file against folder", func(t *testing.T) {
		for _, fileFirst := range []bool{true, false} {
			c := newCloud(t)
			a, b := c.pc("pc1"), c.pc("pc2")
			a.write("x", "file")
			b.write("x/y.txt", "inside")
			if fileFirst {
				syncAll(a, b)
			} else {
				syncAll(b, a)
			}
			got := show(a.tree())
			if got != show(b.tree()) || !strings.Contains(got, "file") || !strings.Contains(got, "inside") || !strings.Contains(got, "(conflict ") {
				t.Fatalf("%s / %s", got, show(b.tree()))
			}
		}
	})
}

func TestFileBecomesFolder(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("x", "1")
	syncAll(a, b)
	a.rm("x")
	a.write("x/y", "2")
	syncAll(a, b)
	b.expect("x/y=2")
	a.rm("x")
	a.write("x", "3")
	syncAll(a, b)
	b.expect("x=3")
}

func TestServerDownThenCatchesUp(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("stays.txt", "1")
	a.write("delete.txt", "1")
	syncAll(a, b)
	c.stop()
	a.write("stays.txt", "2")
	a.write("new.txt", "3")
	b.rm("delete.txt")
	for _, p := range []*pc{a, b} {
		if _, err := p.Cycle(context.Background()); err == nil {
			t.Fatal("it should have reported that the server is gone")
		}
	}
	a.expect("delete.txt=1; new.txt=3; stays.txt=2")
	a.reopen() // the client restarts too
	c.start("rustbox.db")
	syncAll(a, b)
	a.expect("new.txt=3; stays.txt=2")
	b.expect("new.txt=3; stays.txt=2")
}

func TestLostResponseIsNotAConflict(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("a.txt", "1")
	c.intercept = func(next http.Handler, w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodPut || r.Method == http.MethodDelete {
			next.ServeHTTP(httptest.NewRecorder(), r) // it's applied, but the response is lost
			panic(http.ErrAbortHandler)
		}
		next.ServeHTTP(w, r)
	}
	if _, err := a.Cycle(context.Background()); err == nil {
		t.Fatal("expected an error")
	}
	c.intercept = nil
	syncAll(a, b)
	a.expect("a.txt=1")
	b.expect("a.txt=1")
}

func TestForeignOrRestoredServerNeverDeletes(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("a.txt", "1")
	a.write("b.txt", "1")
	syncAll(a, b)
	c.close()
	c.start("other.db") // new, empty database
	if _, err := a.Cycle(context.Background()); !errors.Is(err, ErrUnlinked) {
		t.Fatalf("expected ErrUnlinked: %v", err)
	}
	a.relink()
	b.relink()
	syncAll(a, b)
	a.expect("a.txt=1; b.txt=1")
	b.expect("a.txt=1; b.txt=1")

	// Server restored from an old copy, with the same identity.
	c.close()
	old, err := os.ReadFile(filepath.Join(c.dir, "other.db"))
	if err != nil {
		t.Fatal(err)
	}
	c.start("other.db")
	a.write("a.txt", "2")
	a.write("c.txt", "new")
	syncAll(a, b)
	c.close()
	if err := os.WriteFile(filepath.Join(c.dir, "other.db"), old, 0o644); err != nil {
		t.Fatal(err)
	}
	c.start("other.db")
	syncAll(a, b) // the keys were already in the copy
	for _, p := range []*pc{a, b} {
		tree := show(p.tree())
		if !strings.Contains(tree, "=2") || !strings.Contains(tree, "c.txt=new") {
			t.Fatalf("%s lost data: %s", p.name, tree)
		}
	}
}

func TestCorruptDownloadNeverReachesFolder(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("a.txt", "good")
	syncAll(a, b)
	a.write("a.txt", "better")
	a.sync()
	served := 0
	c.intercept = func(next http.Handler, w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != api.PathContent {
			next.ServeHTTP(w, r)
			return
		}
		served++
		rec := httptest.NewRecorder()
		next.ServeHTTP(rec, r)
		for k, v := range rec.Header() {
			w.Header()[k] = v
		}
		_, _ = w.Write([]byte("BETTER"))
	}
	b.sync()
	b.expect("a.txt=good")
	if served == 0 || len(b.Status().Problems) != 1 {
		t.Fatalf("the problem wasn't visible: %+v", b.Status())
	}
	c.intercept = nil
	b.sync()
	b.expect("a.txt=better")
	if left, _ := os.ReadDir(b.full(tmpDir)); len(left) != 0 {
		t.Fatalf("temporary files left: %v", left)
	}
}

func TestMaliciousServerCannotEscape(t *testing.T) {
	outside := testutil.Dir(t)
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	link := b.full("link")
	var err error
	if runtime.GOOS == "windows" { // a junction needs no administrator rights
		err = exec.Command("cmd", "/c", "mklink", "/J", link, outside).Run()
	} else {
		err = os.Symlink(outside, link)
	}
	if err != nil {
		t.Fatal(err)
	}
	a.write("link/stolen.txt", "x")
	syncAll(a, b)
	if l, _ := os.ReadDir(outside); len(l) != 0 {
		t.Fatalf("wrote outside the folder: %v", l)
	}
	if _, err := os.Lstat(link); err != nil {
		t.Fatal("touched the user's link")
	}

	c.intercept = func(next http.Handler, w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != api.PathChanges {
			next.ServeHTTP(w, r)
			return
		}
		fmt.Fprintf(w, `{"serverId":"evil","latestSeq":2,"changes":[
			{"path":"../outside.txt","sha256":%[1]q,"version":1,"seq":1},{"path":".rustbox/state.db","sha256":%[1]q,"version":1,"seq":2}]}`, strings.Repeat("a", 64))
	}
	d := c.pc("pc3")
	d.sync()
	d.expect("")
}

func TestSystemLinksAreSilent(t *testing.T) {
	if runtime.GOOS != "windows" {
		t.Skip("hidden links are specific to Windows")
	}
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	link := a.full("My Música") // like the ones Windows leaves in Documents
	for _, cmd := range [][]string{{"cmd", "/c", "mklink", "/J", link, testutil.Dir(t)}, {"attrib", "+h", "+s", "/l", link}} {
		if err := exec.Command(cmd[0], cmd[1:]...).Run(); err != nil {
			t.Fatal(cmd, err)
		}
	}
	a.write("a.txt", "a")
	syncAll(a, b)
	b.expect("a.txt=a")
	if p := a.Status().Problems; len(p) != 0 {
		t.Fatalf("warns about a Windows link: %+v", p)
	}
	b.write("My Música/song.txt", "x") // this one does have to be reported
	syncAll(b, a)
	if p := a.Status().Problems; len(p) == 0 {
		t.Fatal("doesn't report that there is something it can't download")
	}
	if _, err := os.Lstat(link); err != nil {
		t.Fatal("touched the Windows link")
	}
}

func TestSilentServerIsNoticed(t *testing.T) {
	c := newCloud(t)
	a := c.pc("pc1")
	c.intercept = func(_ http.Handler, _ http.ResponseWriter, r *http.Request) {
		select { // like an unplugged cable: neither answers nor closes
		case <-r.Context().Done():
		case <-time.After(jsonTimeout):
		}
	}
	start := time.Now()
	if _, err := a.pull(t.Context()); !unavailable(err) {
		t.Fatal(err)
	}
	if took := time.Since(start); took > pingTimeout+5*time.Second {
		t.Fatalf("took %v to notice", took)
	}
}

func TestIgnoresTemporaries(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	for _, n := range []string{"~$report.docx", "a.tmp", "b.crdownload", "Thumbs.db", ".~lock.x#", "folder.tmp/x.txt", "c.txt~"} {
		a.write(n, "no")
	}
	a.write("yés.txt", "yes")
	syncAll(a, b)
	b.expect("yés.txt=yes")
}

func TestLockedFileIsNotADeletion(t *testing.T) {
	if runtime.GOOS != "windows" {
		t.Skip("exclusive locking is specific to Windows")
	}
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("a.txt", "1")
	syncAll(a, b)
	a.write("a.txt", "22")
	unlock := lockExclusive(t, a.full("a.txt"))
	a.sync()
	b.write("a.txt", "333")
	syncAll(b)
	a.sync()
	unlock()
	syncAll(a, b)
	b.expectConflict("a.txt", "333", "pc1", "22")
}

func TestOnlyOneClientPerFolder(t *testing.T) {
	c := newCloud(t)
	a := c.pc("pc1")
	if s, err := New(context.Background(), a.config()); err == nil {
		s.Close()
		t.Fatal("two clients opened the same folder")
	}
}

func TestConflictName(t *testing.T) {
	at := time.Date(2026, 12, 24, 15, 4, 5, 0, time.UTC)
	for in, want := range map[string]string{
		"a/report.final.pdf": "a/report.final (conflict pc1 2026-12-24 15.04.05).pdf",
		".env":               ".env (conflict pc1 2026-12-24 15.04.05)",
		"README":             "README (conflict pc1 2026-12-24 15.04.05)",
	} {
		if got := conflictName(in, "pc1", at, 1); got != want {
			t.Errorf("%q: %q", in, got)
		}
	}
	long := conflictName(strings.Repeat("ñ", 251)+".txt", strings.Repeat("c", 40), at, 999)
	if err := api.ValidatePath(long); err != nil || !strings.HasSuffix(long, ").txt") {
		t.Errorf("long name: %v %q", err, long)
	}
}

func (p *pc) mkdir(rel string) {
	p.t.Helper()
	if err := os.MkdirAll(p.full(rel), 0o755); err != nil {
		p.t.Fatal(err)
	}
}

// dirs returns the folders as they look on the disk.
func (p *pc) dirList() string {
	p.t.Helper()
	snap, err := scan(p.folder.root.FS())
	if err != nil {
		p.t.Fatal(err)
	}
	var out []string
	for _, f := range snap.files {
		if f.IsDir {
			out = append(out, f.Path)
		}
	}
	sort.Strings(out)
	return strings.Join(out, " ")
}

func (p *pc) expectDirs(want string) {
	p.t.Helper()
	if got := p.dirList(); got != want {
		p.t.Fatalf("%s: folders %q, expected %q", p.name, got, want)
	}
}

func TestEmptyFolders(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.mkdir("émpty/inside")
	syncAll(a, b)
	b.expectDirs("émpty émpty/inside")
	b.rm("émpty/inside")
	syncAll(b, a)
	a.expectDirs("émpty")

	// Emptying a folder doesn't delete it; deleting it does, even with system litter inside.
	a.write("émpty/x.txt", "1")
	syncAll(a, b)
	a.rm("émpty/x.txt")
	syncAll(a, b)
	b.expectDirs("émpty")
	b.write("émpty/Thumbs.db", "isn't synced")
	a.rm("émpty")
	syncAll(a, b)
	a.expectDirs("")
	b.expectDirs("")

	// One deletes the folder and the other adds something: what was added stays.
	a.write("work/1.txt", "1")
	syncAll(a, b)
	a.rm("work")
	b.write("work/2.txt", "2")
	syncAll(a, b)
	a.expect("work/2.txt=2")
	b.expect("work/2.txt=2")
}

func TestCaseOnlyRename(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("Photos/summer.jpg", "1")
	a.write("Photos/sub/x.txt", "2")
	syncAll(a, b)
	rename := func(p *pc, from, to string) {
		t.Helper()
		if err := os.Rename(p.full(from), p.full(to)); err != nil {
			t.Fatal(err)
		}
	}
	rename(a, "Photos/summer.jpg", "Photos/SUMMER.jpg")
	syncAll(a, b)
	b.expect("Photos/SUMMER.jpg=1; Photos/sub/x.txt=2")
	rename(b, "Photos", "PHOTOS")
	syncAll(b, a)
	a.expect("PHOTOS/SUMMER.jpg=1; PHOTOS/sub/x.txt=2")
	a.write("PHOTOS/new.txt", "3")
	b.write("PHOTOS/sub/other.txt", "4")
	syncAll(a, b)
	want := "PHOTOS/SUMMER.jpg=1; PHOTOS/new.txt=3; PHOTOS/sub/other.txt=4; PHOTOS/sub/x.txt=2"
	a.expect(want)
	b.expect(want)
	quiet(t, c, a, b)
}

// quiet fails if, at rest, some device still wants to write to the server.
func quiet(t *testing.T, c *cloud, pcs ...*pc) {
	t.Helper()
	before, err := c.meta.Changes(context.Background(), 0, 1)
	if err != nil {
		t.Fatal(err)
	}
	syncAll(pcs...)
	after, err := c.meta.Changes(context.Background(), 0, 1)
	if err != nil || after.LatestSeq != before.LatestSeq {
		t.Fatalf("changes keep coming at rest: %d → %d (%v)", before.LatestSeq, after.LatestSeq, err)
	}
}

func TestKeepsModificationDate(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("photo.jpg", "1")
	when := time.Date(2009, 7, 3, 10, 20, 30, 0, time.UTC)
	if err := os.Chtimes(a.full("photo.jpg"), when, when); err != nil {
		t.Fatal(err)
	}
	syncAll(a, b)
	st, err := os.Stat(b.full("photo.jpg"))
	if err != nil || !st.ModTime().Equal(when) {
		t.Fatalf("date: %v %v", st.ModTime(), err)
	}
	// Changing only the date isn't a content change, and it isn't reread every time.
	now := time.Now().Add(-time.Hour)
	if err := os.Chtimes(a.full("photo.jpg"), now, now); err != nil {
		t.Fatal(err)
	}
	quiet(t, c, a, b)
	if a.state.files["photo.jpg"].MTime != now.UnixNano()/100*100 && a.state.files["photo.jpg"].MTime != now.UnixNano() {
		t.Fatal("the new date wasn't recorded")
	}
}

// TestMoveDoesNotTransfer moves a folder: whoever moved it doesn't upload it and
// the other one doesn't download it.
func TestMoveDoesNotTransfer(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	for i := range 6 {
		a.write(fmt.Sprintf("trip/%d.jpg", i), strings.Repeat(fmt.Sprint(i), 1000))
	}
	syncAll(a, b)
	moved := int64(0)
	c.intercept = func(next http.Handler, w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == api.PathContent && (r.Method == http.MethodGet || r.ContentLength > 0) {
			atomic.AddInt64(&moved, 1)
		}
		next.ServeHTTP(w, r)
	}
	if err := os.Rename(a.full("trip"), a.full("Trip 2026")); err != nil {
		t.Fatal(err)
	}
	syncAll(a, b)
	if n := len(b.tree()); n != 6 || !strings.HasPrefix(show(b.tree()), "Trip 2026/0.jpg=0000") {
		t.Fatalf("b: %s", show(b.tree()))
	}
	b.expectDirs("Trip 2026")
	if moved != 0 {
		t.Fatalf("%d files were transferred needlessly", moved)
	}
}

func TestFolderMissing(t *testing.T) {
	c := newCloud(t)
	a := c.pc("pc1")
	a.write("a.txt", "1")
	a.sync()
	cfg := a.config()
	cfg.Dir, cfg.MustExist = testutil.Dir(t), true
	if _, err := New(context.Background(), cfg); !errors.Is(err, ErrFolderMissing) {
		t.Fatalf("expected ErrFolderMissing: %v", err)
	}
}

func TestPurgeLocalTrash(t *testing.T) {
	c := newCloud(t)
	a := c.pc("pc1")
	now := time.Now()
	for i, days := range []int{40, 2} {
		a.write("x.txt", fmt.Sprint(i))
		a.folder.now = func() time.Time { return now.AddDate(0, 0, -days) }
		if _, err := a.folder.toTrash("x.txt"); err != nil {
			t.Fatal(err)
		}
	}
	a.mkdir(trashDir + "/something of mine")
	if err := a.folder.purgeTrash(now.AddDate(0, 0, -30)); err != nil {
		t.Fatal(err)
	}
	left := a.read(trashDir, true)
	if len(left) != 1 || !strings.HasSuffix(show(left), "x.txt=1") {
		t.Fatalf("left: %s", show(left))
	}
	if _, err := os.Stat(a.full(trashDir + "/something of mine")); err != nil {
		t.Fatal("deleted something the program didn't put there")
	}
}

// TestRandomNeverLosesContent does random operations on two devices. After every
// round, all content that was on the disk has to still be in the folder, in the
// trash or on the server; and at the end both have to match.
func TestRandomNeverLosesContent(t *testing.T) {
	for seed := int64(1); seed <= 12; seed++ {
		t.Run(fmt.Sprint(seed), func(t *testing.T) {
			t.Parallel()
			rnd := rand.New(rand.NewSource(seed))
			c := newCloud(t)
			pcs := []*pc{c.pc("pc1"), c.pc("pc2")}
			names := []string{"a.txt", "A.TXT", "b", "b/c.txt", "d/e/f.txt", "d/g.txt", "D/e"}
			for step := range 60 {
				p := pcs[rnd.Intn(2)]
				name := names[rnd.Intn(len(names))]
				full := p.actual(name)
				switch rnd.Intn(8) {
				case 5:
					_ = os.MkdirAll(full, 0o755) // may clash with a file
				case 6:
					to := names[rnd.Intn(len(names))]
					if dst := p.actual(to); dst != full {
						_ = os.Rename(full, dst)
					} else { // only the case changes
						_ = os.Rename(full, filepath.Join(filepath.Dir(full), filepath.Base(p.full(to))))
					}
				case 0, 1:
					_ = os.MkdirAll(filepath.Dir(full), 0o755)
					_ = os.WriteFile(full, []byte(fmt.Sprint("content ", step)), 0o644) // may clash with a folder
				case 2:
					_ = os.Remove(full)
				default:
					before := p.read(".", true)
					if _, err := p.Cycle(context.Background()); err != nil {
						t.Fatal(err)
					}
					after := map[string]bool{}
					for _, v := range p.read(".", true) {
						after[v] = true
					}
					for f, v := range before {
						h := sha256.Sum256([]byte(v))
						sha := hex.EncodeToString(h[:])
						if _, err := os.Stat(filepath.Join(c.dir, "blobs", sha[:2], sha)); err != nil && !after[v] {
							t.Fatalf("step %d: lost %s = %q", step, f, v)
						}
					}
				}
			}
			syncAll(pcs...)
			quiet(t, c, pcs...)
			if x, y := strings.ToLower(pcs[0].dirList()), strings.ToLower(pcs[1].dirList()); x != y {
				t.Fatalf("the folders don't converge:\n%s\n%s", x, y)
			}
			// The case may differ: on Windows it's the same file.
			x, y := strings.ToLower(show(pcs[0].tree())), strings.ToLower(show(pcs[1].tree()))
			if x != y {
				t.Fatalf("don't converge:\n%s\n%s", x, y)
			}
		})
	}
}

// TestCaseTwins: where "a.txt" and "A.txt" can coexist (Linux), both are held
// back with a warning, neither is lost, and renaming one makes them sync.
func TestCaseTwins(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	a.write("a.txt", "one")
	if _, err := os.Stat(a.full("A.TXT")); err == nil {
		t.Skip("they are the same file here")
	}
	a.write("photos/1.jpg", "photo")
	syncAll(a, b)
	a.write("A.TXT", "two")
	a.write("Photos/2.jpg", "another")
	syncAll(a, b)
	if got := show(b.tree()); got != "a.txt=one; photos/1.jpg=photo" {
		t.Fatalf("b: %s", got)
	}
	if n := len(a.Status().Problems); n != 2 {
		t.Fatalf("expected 2 warnings: %+v", a.Status().Problems)
	}
	if n := len(a.tree()); n != 4 {
		t.Fatalf("a: %s", show(a.tree()))
	}
	for from, to := range map[string]string{"A.TXT": "a2.txt", "Photos": "Photos 2"} {
		if err := os.Rename(a.full(from), a.full(to)); err != nil {
			t.Fatal(err)
		}
	}
	syncAll(a, b)
	if x, y := show(a.tree()), show(b.tree()); x != y || len(b.tree()) != 4 || len(a.Status().Problems) != 0 {
		t.Fatalf("a: %s\nb: %s\n%+v", x, y, a.Status().Problems)
	}
	// A file shows up with the exact name another device gave this one.
	a.write("note.txt", "mine")
	if twin, err := a.folder.twin("note.txt", "NOTE.txt"); twin || err != nil {
		t.Fatal(twin, err)
	}
	a.write("NOTE.txt", "another")
	if twin, err := a.folder.twin("note.txt", "NOTE.txt"); !twin || err != nil {
		t.Fatal(twin, err)
	}
}

// TestRun exercises the real loop with fsnotify, two clients and an outage.
func TestRun(t *testing.T) {
	c := newCloud(t)
	a, b := c.pc("pc1"), c.pc("pc2")
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 2)
	for _, p := range []*pc{a, b} {
		p.cfg.Poll = 200 * time.Millisecond
		go func() { done <- p.Run(ctx) }()
	}
	defer func() { cancel(); <-done; <-done }()
	wait := func(what string, ok func() bool) {
		t.Helper()
		for end := time.Now().Add(15 * time.Second); time.Now().Before(end); time.Sleep(30 * time.Millisecond) {
			if ok() {
				return
			}
		}
		t.Fatalf("didn't happen in time: %s", what)
	}
	has := func(p *pc, rel, content string) func() bool {
		return func() bool { b, err := os.ReadFile(p.full(rel)); return err == nil && string(b) == content }
	}
	a.write("d/e/f.txt", "1")
	wait("added", has(b, "d/e/f.txt", "1"))
	time.Sleep(500 * time.Millisecond) // the new folders are being watched by now
	if err := os.Rename(b.full("d"), b.full("renamed")); err != nil {
		t.Fatalf("watching prevents renaming a folder: %v", err)
	}
	wait("renamed", has(a, "renamed/e/f.txt", "1"))
	wait("without the old folder", func() bool { _, err := os.Stat(a.full("d")); return err != nil })
	c.stop()
	b.write("g.txt", "2")
	time.Sleep(400 * time.Millisecond)
	c.start("rustbox.db")
	wait("caught up", has(a, "g.txt", "2"))
}
