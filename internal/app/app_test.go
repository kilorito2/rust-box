package app

import (
	"bytes"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/syncer"
	"rust-box/internal/testutil"
)

// machine is a whole device driven the way a person would: through the panel.
type machine struct {
	t    *testing.T
	app  *App
	home string
	dir  string
	key  string
}

func newMachine(t *testing.T) *machine {
	t.Helper()
	root := testutil.Dir(t)
	m := &machine{t: t, home: filepath.Join(root, "home"), dir: filepath.Join(root, "Cloud")}
	m.start()
	t.Cleanup(func() { m.app.Close() })
	return m
}

func (m *machine) start() {
	m.t.Helper()
	a, err := New(Options{Home: m.home, Panel: "127.0.0.1:0", LANHost: "127.0.0.1", Version: "test", Log: slog.New(slog.DiscardHandler)})
	if err != nil {
		m.t.Fatal(err)
	}
	m.app = a
	_, code, _ := strings.Cut(a.EnterURL(), "#c=")
	var out struct{ Key string }
	if c := m.do("POST", "/api/enter", map[string]string{"code": code}, &out); c != 200 {
		m.t.Fatalf("enter: %d", c)
	}
	m.key = out.Key
	if c := m.do("POST", "/api/enter", map[string]string{"code": code}, nil); c != 401 {
		m.t.Fatalf("the entry code worked twice: %d", c)
	}
}

func (m *machine) restart() { m.t.Helper(); m.app.Close(); m.start() }

func (m *machine) do(method, route string, body, out any) int {
	m.t.Helper()
	b, _ := json.Marshal(body)
	req, err := http.NewRequest(method, "http://"+m.app.panel.addr+route, bytes.NewReader(b))
	if err != nil {
		m.t.Fatal(err)
	}
	req.Header.Set(keyHeader, m.key)
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		m.t.Fatal(err)
	}
	defer res.Body.Close()
	data, _ := io.ReadAll(res.Body)
	if out != nil {
		if err := json.Unmarshal(data, out); err != nil {
			m.t.Fatalf("%s: %s", route, data)
		}
	}
	return res.StatusCode
}

// post fails the test if the request doesn't succeed.
func (m *machine) post(route string, body, out any) {
	m.t.Helper()
	var raw json.RawMessage
	if c := m.do("POST", route, body, &raw); c != 200 {
		m.t.Fatalf("%s: %d %s", route, c, raw)
	}
	if out != nil {
		if err := json.Unmarshal(raw, out); err != nil {
			m.t.Fatal(err)
		}
	}
}

func (m *machine) refuse(route string, body any, want string) {
	m.t.Helper()
	var out struct{ Error string }
	if c := m.do("POST", route, body, &out); c != 422 || !strings.Contains(out.Error, want) {
		m.t.Fatalf("%s: %d %q; expected a rejection with %q", route, c, out.Error, want)
	}
}

func (m *machine) state() (s State) { m.t.Helper(); m.do("GET", "/api/state", nil, &s); return s }

func (m *machine) wait(what string, ok func() bool) {
	m.t.Helper()
	for end := time.Now().Add(20 * time.Second); time.Now().Before(end); time.Sleep(50 * time.Millisecond) {
		if ok() {
			return
		}
	}
	m.t.Fatalf("didn't happen in time: %s (%+v)", what, m.state().Sync)
}

func (m *machine) ready() {
	m.t.Helper()
	m.wait("gets up to date", func() bool { return m.state().Sync.Phase == syncer.PhaseOK })
}

// server waits for the server's summary, which is cached, to satisfy ok.
func (m *machine) server(what string, ok func(*api.Status) bool) {
	m.t.Helper()
	m.wait(what, func() bool { s := m.state().Server; return s != nil && ok(s) })
}

func files(n int64) func(*api.Status) bool {
	return func(s *api.Status) bool { return s.FileCount == n }
}

func (m *machine) write(rel, text string) {
	m.t.Helper()
	p := filepath.Join(m.dir, rel)
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		m.t.Fatal(err)
	}
	if err := os.WriteFile(p, []byte(text), 0o644); err != nil {
		m.t.Fatal(err)
	}
}

func (m *machine) has(rel, text string) func() bool {
	return func() bool { b, err := os.ReadFile(filepath.Join(m.dir, rel)); return err == nil && string(b) == text }
}

func (m *machine) gone(rel string) func() bool {
	return func() bool { _, err := os.Stat(filepath.Join(m.dir, rel)); return err != nil }
}

func (m *machine) setupHost() {
	m.t.Helper()
	m.post("/api/setup", map[string]any{"role": "host", "dir": m.dir, "name": "Home PC"}, nil)
	m.ready()
}

func (m *machine) invite() string {
	m.t.Helper()
	if !m.state().Host.LAN {
		m.post("/api/settings", map[string]any{"lan": true}, nil)
	}
	var out struct{ Code string }
	m.wait("code", func() bool { return m.do("POST", "/api/invite", nil, &out) == 200 })
	return out.Code
}

func TestWholeProduct(t *testing.T) {
	a, b := newMachine(t), newMachine(t)
	if s := a.state(); s.Role != "" || s.Suggest == nil || s.Suggest.Name == "" {
		t.Fatalf("wizard: %+v", s)
	}
	a.refuse("/api/setup", map[string]any{"role": "host", "dir": "relative", "name": "x"}, "full path")
	a.refuse("/api/setup", map[string]any{"role": "host", "dir": filepath.Join(a.home, "x"), "name": "x"}, "can't be inside")
	a.refuse("/api/setup", map[string]any{"role": "host", "dir": a.dir, "name": "../x"}, "name can have")
	a.setupHost()
	a.refuse("/api/setup", map[string]any{"role": "host", "dir": a.dir, "name": "x"}, "already set up")
	a.refuse("/api/invite", nil, "allowed to connect")

	b.refuse("/api/setup", map[string]any{"role": "member", "dir": b.dir, "name": "Laptop", "code": "RUST1ABC"}, "code")
	code := a.invite()
	b.post("/api/setup", map[string]any{"role": "member", "dir": b.dir, "name": "Laptop", "code": code}, nil)
	b.ready()
	b.refuse("/api/invite", nil, "stores the files")

	a.write("docs/note.txt", "one")
	b.wait("reaches the laptop", b.has("docs/note.txt", "one"))
	b.write("docs/note.txt", "two")
	a.wait("comes back to the PC", a.has("docs/note.txt", "two"))
	b.ready()
	b.server("summary", func(s *api.Status) bool { return s.FileCount == 1 && len(s.Devices) == 2 })
	if b.state().Host != nil {
		t.Fatal("the laptop says it stores the files")
	}

	// Versions, download and restore, from the device that doesn't store the files.
	var list api.FileList
	b.do("GET", "/api/versions?path=docs/note.txt", nil, &list)
	if len(list.Files) != 2 {
		t.Fatalf("versions: %+v", list)
	}
	var dl struct{ URL string }
	b.post("/api/download", map[string]any{"path": "docs/note.txt", "version": 1}, &dl)
	res, err := http.Get("http://" + b.app.panel.addr + dl.URL)
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(res.Body)
	res.Body.Close()
	if string(body) != "one" || !strings.Contains(res.Header.Get("Content-Disposition"), "note.txt") {
		t.Fatalf("download: %q %v", body, res.Header)
	}
	if res, err = http.Get("http://" + b.app.panel.addr + dl.URL); err != nil || res.StatusCode != http.StatusGone {
		t.Fatal("the download link worked twice")
	}
	res.Body.Close()
	b.post("/api/restore", map[string]any{"path": "docs/note.txt", "version": 1}, nil)
	a.wait("restored version", a.has("docs/note.txt", "one"))
	b.wait("restored version", b.has("docs/note.txt", "one"))

	// Trash.
	if err := os.RemoveAll(filepath.Join(a.dir, "docs")); err != nil {
		t.Fatal(err)
	}
	b.wait("gets deleted", b.gone("docs"))
	b.do("GET", "/api/trash", nil, &list)
	if len(list.Files) != 1 {
		t.Fatalf("trash: %+v", list)
	}
	b.post("/api/restore", map[string]any{"path": "docs/note.txt", "version": list.Files[0].Version}, nil)
	a.wait("comes out of the trash", a.has("docs/note.txt", "one"))
	if err := os.Remove(filepath.Join(a.dir, "docs", "note.txt")); err != nil {
		t.Fatal(err)
	}
	b.wait("gets deleted again", b.gone("docs/note.txt"))
	b.refuse("/api/trash/empty", map[string]any{"all": true}, "stores the files")
	a.refuse("/api/trash/empty", map[string]any{}, "file is missing")
	var freed struct{ FreedBytes int64 }
	a.post("/api/trash/empty", map[string]any{"all": true}, &freed)
	if freed.FreedBytes != 6 { // "one" and "two"
		t.Fatalf("freed %d", freed.FreedBytes)
	}

	// Pause.
	b.post("/api/pause", map[string]any{"paused": true}, nil)
	b.wait("stops", func() bool { r := b.app.running(); r.mu.Lock(); defer r.mu.Unlock(); return r.sync == nil })
	a.write("during.txt", "x")
	a.ready()
	time.Sleep(300 * time.Millisecond)
	if !b.gone("during.txt")() {
		t.Fatal("synced while paused")
	}
	b.restart() // the pause and the configuration survive a restart
	if !b.state().Paused {
		t.Fatal("lost the pause")
	}
	b.post("/api/pause", map[string]any{"paused": false}, nil)
	b.wait("catches up", b.has("during.txt", "x"))

	// The main device goes off and comes back.
	a.app.Close()
	b.wait("reports being offline", func() bool { return b.state().Sync.Phase == syncer.PhaseOffline })
	b.write("offline.txt", "pending")
	a.start()
	a.wait("gets what was pending", a.has("offline.txt", "pending"))

	// Unlink.
	b.ready()
	a.server("lists the devices", func(s *api.Status) bool { return len(s.Devices) == 2 })
	for _, d := range a.state().Server.Devices {
		if d.Name == "Home PC" {
			a.refuse("/api/devices/remove", map[string]any{"id": d.ID}, "from itself")
		} else {
			a.post("/api/devices/remove", map[string]any{"id": d.ID}, nil)
		}
	}
	b.wait("finds out", func() bool { return b.state().Sync.Phase == syncer.PhaseUnlinked })
	b.post("/api/disconnect", nil, nil)
	if s := b.state(); s.Role != "" || !b.has("offline.txt", "pending")() {
		t.Fatalf("after disconnecting: %+v", s)
	}
	code = a.invite()
	b.post("/api/setup", map[string]any{"role": "member", "dir": b.dir, "name": "Laptop", "code": code}, nil)
	b.ready()
	if n := len(b.state().Sync.Problems); n != 0 {
		t.Fatalf("%d problems left", n)
	}
	time.Sleep(summaryTTL)
	a.server("linking again with files doesn't create copies", files(2))
}

func TestFolderDeletedIsNotAMassDeletion(t *testing.T) {
	a := newMachine(t)
	a.setupHost()
	a.write("important.txt", "x")
	a.server("uploads", files(1))
	a.app.Close()
	if err := os.RemoveAll(a.dir); err != nil {
		t.Fatal(err)
	}
	a.start()
	a.wait("reports it missing", func() bool { return a.state().FolderMissing })
	if _, err := os.Stat(a.dir); err == nil {
		t.Fatal("created the folder without asking")
	}
	a.server("the deletion doesn't spread", files(1))
	a.dir += " new"
	a.post("/api/folder", map[string]any{"dir": a.dir}, nil)
	a.wait("is downloaded again", a.has("important.txt", "x"))
}

func TestPanelIsPrivate(t *testing.T) {
	a := newMachine(t)
	key := a.key
	a.key = "another"
	for _, r := range []string{"/api/state", "/api/files", "/api/trash"} {
		if c := a.do("GET", r, nil, nil); c != 401 {
			t.Errorf("%s without a key: %d", r, c)
		}
	}
	for _, r := range []string{"/api/setup", "/api/quit", "/api/code", "/api/disconnect", "/api/open"} {
		if c := a.do("POST", r, nil, nil); c != 401 {
			t.Errorf("%s without a key: %d", r, c)
		}
	}
	a.key = key
	req, _ := http.NewRequest("GET", "http://"+a.app.panel.addr+"/api/state", nil)
	req.Host = "evil.example.net" // a site pointing its name at 127.0.0.1
	req.Header.Set(keyHeader, key)
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	res.Body.Close()
	if res.StatusCode != http.StatusMisdirectedRequest {
		t.Fatalf("answered to another name: %d", res.StatusCode)
	}
	if _, err := New(Options{Home: filepath.Join(testutil.Dir(t), "h"), Panel: "0.0.0.0:0", Log: slog.New(slog.DiscardHandler)}); err == nil {
		t.Fatal("the panel agreed to listen on the whole network")
	}
}

func TestSecondInstance(t *testing.T) {
	a := newMachine(t)
	if _, err := New(Options{Home: a.home, Panel: "127.0.0.1:0", Log: slog.New(slog.DiscardHandler)}); err == nil {
		t.Fatal("it opened twice")
	}
	r, err := FindRunning(a.home)
	if err != nil {
		t.Fatal(err)
	}
	u, err := r.EnterURL()
	if p, perr := url.Parse(u); err != nil || perr != nil || p.Host != a.app.panel.addr {
		t.Fatalf("address: %q %v", u, err)
	}
	if err := r.Quit(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-a.app.Done():
	case <-time.After(2 * time.Second):
		t.Fatal("it didn't close")
	}
}

func TestDamagedConfigIsNotOverwritten(t *testing.T) {
	home := testutil.Dir(t)
	file := filepath.Join(home, "config.json")
	if err := os.WriteFile(file, []byte("{broken"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := New(Options{Home: home, Panel: "127.0.0.1:0", Log: slog.New(slog.DiscardHandler)}); err == nil {
		t.Fatal("ignored a damaged configuration")
	}
	if b, _ := os.ReadFile(file); string(b) != "{broken" {
		t.Fatal("overwrote the damaged configuration")
	}
}

func TestCheckFolder(t *testing.T) {
	home, err := os.UserHomeDir()
	if err != nil {
		t.Skip(err)
	}
	ok := filepath.Join(home, "Test cloud")
	if got, err := checkFolder(`"` + ok + `" `); err != nil || got != ok {
		t.Fatalf("%q %v", got, err)
	}
	for _, bad := range []string{"", "Cloud", home, filepath.Dir(home), filepath.VolumeName(home) + string(filepath.Separator)} {
		if _, err := checkFolder(bad); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
	if _, err := checkFolder(filepath.Join(ok, "data"), ok); err == nil {
		t.Error("accepted the data folder inside the synced one")
	}
}

// Changing settings while it is still starting must not break anything.
func TestSettingsWhileStarting(t *testing.T) {
	a := newMachine(t)
	a.post("/api/setup", map[string]any{"role": "host", "dir": a.dir, "name": "Home PC"}, nil)
	for i := range 40 {
		a.post("/api/settings", map[string]any{"lan": i%2 == 0}, nil)
		time.Sleep(time.Duration(i) * time.Millisecond)
	}
	a.write("x.txt", "x")
	a.server("keeps working", files(1))
}

func TestBadCodeLeavesNoFolder(t *testing.T) {
	a := newMachine(t)
	setup := map[string]any{"role": "member", "dir": a.dir, "name": "Laptop", "code": "hello"}
	a.refuse("/api/setup", setup, "code")
	if _, err := os.Stat(a.dir); !os.IsNotExist(err) {
		t.Fatalf("the empty folder was left behind: %v", err)
	}
	if err := os.MkdirAll(a.dir, 0o755); err != nil {
		t.Fatal(err)
	}
	a.refuse("/api/setup", setup, "code")
	if _, err := os.Stat(a.dir); err != nil {
		t.Fatalf("deleted a folder that was already there: %v", err)
	}
}
