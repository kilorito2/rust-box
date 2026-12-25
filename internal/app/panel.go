package app

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"embed"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log/slog"
	"mime"
	"net"
	"net/http"
	"net/url"
	"os"
	"path"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/host"
)

// DefaultPanelPort is the panel's preferred port.
const DefaultPanelPort = 47610

const (
	codeTTL   = 2 * time.Minute
	ticketTTL = time.Minute
	keyHeader = "X-Rustbox-Panel"
)

//go:embed web
var webFS embed.FS

// panel is the local page. It only listens on this device, and it also requires a
// key: other users or web pages can reach 127.0.0.1 too. The key travels in a
// custom header, so no foreign page can send it.
type panel struct {
	app  *App
	key  string
	addr string
	http *http.Server

	mu      sync.Mutex
	codes   map[string]time.Time // single-use entry codes → expiry
	tickets map[string]ticket    // authorized downloads
}

type ticket struct {
	path    string
	version int64
	until   time.Time
}

// instance tells a second process how to talk to the one already open.
type instance struct {
	Addr string `json:"addr"`
	Key  string `json:"key"`
}

func instanceFile(home string) string { return filepath.Join(home, "panel.json") }

func readInstance(home string) (in instance, err error) {
	b, err := os.ReadFile(instanceFile(home))
	if err != nil {
		return in, err
	}
	return in, json.Unmarshal(b, &in)
}

func newPanel(a *App) (*panel, error) {
	p := &panel{app: a, codes: map[string]time.Time{}, tickets: map[string]ticket{}}
	// The key is kept: an open tab still works after a restart.
	old, _ := readInstance(a.opt.Home)
	if p.key = old.Key; len(p.key) < 40 {
		p.key = rand.Text() + rand.Text()
	}
	ln, err := listenPanel(a.opt.Panel, old.Addr)
	if err != nil {
		return nil, fmt.Errorf("open the panel: %w", err)
	}
	p.addr = ln.Addr().String()
	b, err := json.Marshal(instance{Addr: p.addr, Key: p.key})
	if err == nil {
		err = writeFile(instanceFile(a.opt.Home), b)
	}
	if err != nil {
		_ = ln.Close()
		return nil, err
	}
	p.http = &http.Server{Handler: p.handler(), ReadHeaderTimeout: 10 * time.Second,
		ErrorLog: slog.NewLogLogger(a.log.Handler(), slog.LevelError)}
	go func() { _ = p.http.Serve(ln) }()
	return p, nil
}

func listenPanel(fixed, last string) (net.Listener, error) {
	if fixed != "" {
		h, _, err := net.SplitHostPort(fixed)
		if ip := net.ParseIP(h); err != nil || ip == nil || !ip.IsLoopback() {
			return nil, errors.New("the panel can only listen on 127.0.0.1")
		}
		return net.Listen("tcp", fixed)
	}
	try := []string{last}
	for port := DefaultPanelPort; port < DefaultPanelPort+30; port++ {
		try = append(try, localAddr(port))
	}
	var err error
	for _, addr := range try {
		if !strings.HasPrefix(addr, "127.0.0.1:") {
			continue
		}
		var ln net.Listener
		if ln, err = net.Listen("tcp", addr); err == nil {
			return ln, nil
		}
	}
	return nil, err
}

func (p *panel) close() {
	// Browsers leave connections open without using them: there is no point in waiting
	// long, and an update is waiting for this.
	ctx, cancel := context.WithTimeout(context.Background(), 300*time.Millisecond)
	defer cancel()
	if p.http.Shutdown(ctx) != nil {
		_ = p.http.Close()
	}
}

// enterURL carries a code that expires right away: even if it stays visible in the
// browser's command line, it is no longer any use.
func (p *panel) enterURL() string {
	code := rand.Text()
	p.mu.Lock()
	defer p.mu.Unlock()
	for c, t := range p.codes {
		if time.Now().After(t) {
			delete(p.codes, c)
		}
	}
	p.codes[code] = time.Now().Add(codeTTL)
	return "http://" + p.addr + "/#c=" + code
}

// call is a panel request: it gets the JSON body and returns the response.
type call func(r *http.Request, body func(any) error) (any, error)

func (p *panel) handler() http.Handler {
	a := p.app
	web, err := fs.Sub(webFS, "web")
	if err != nil {
		panic(err) // impossible: the folder is embedded in the binary
	}
	type obj = map[string]any
	forward := func(route string, keys ...string) call {
		return func(r *http.Request, _ func(any) error) (any, error) {
			q := url.Values{}
			for _, k := range keys {
				if v := r.URL.Query().Get(k); v != "" {
					q.Set(k, v)
				}
			}
			var out json.RawMessage
			return &out, a.ask(r.Context(), http.MethodGet, route, q, &out)
		}
	}
	mux := http.NewServeMux()
	for route, c := range map[string]call{
		"GET /api/state":    func(r *http.Request, _ func(any) error) (any, error) { return a.State(r.Context(), true), nil },
		"GET /api/files":    forward(api.PathFiles, "folder", "q"),
		"GET /api/versions": forward(api.PathVersions, "path"),
		"GET /api/trash":    forward(api.PathTrash),
		"GET /api/history":  forward(api.PathHistory, "days", "offset"),
		"POST /api/setup": func(r *http.Request, body func(any) error) (any, error) {
			var in struct {
				Role                     Role
				Dir, DataDir, Name, Code string
				KeepDays                 int
			}
			if err := body(&in); err != nil {
				return nil, err
			}
			if in.Role == RoleHost {
				return nil, a.SetupHost(r.Context(), in.Dir, in.DataDir, in.Name, in.KeepDays)
			}
			return nil, a.SetupMember(r.Context(), in.Dir, in.Code, in.Name)
		},
		"POST /api/pick-folder": func(r *http.Request, body func(any) error) (any, error) {
			var in struct{ Start string }
			if err := body(&in); err != nil {
				return nil, err
			}
			if a.opt.Desktop.PickFolder == nil {
				return nil, errors.New("type the path by hand")
			}
			dir, err := a.opt.Desktop.PickFolder(r.Context(), in.Start)
			return obj{"path": dir}, err
		},
		"POST /api/restore": func(r *http.Request, body func(any) error) (any, error) {
			var in struct {
				Path    string
				Version int64
			}
			if err := body(&in); err != nil {
				return nil, err
			}
			var e api.Entry
			err := a.ask(r.Context(), http.MethodPost, api.PathRestore, url.Values{"path": {in.Path}, "version": {strconv.FormatInt(in.Version, 10)}}, &e)
			a.SyncNow()
			return e, err
		},
		"POST /api/download": func(r *http.Request, body func(any) error) (any, error) {
			var in struct {
				Path    string
				Version int64
			}
			if err := body(&in); err != nil {
				return nil, err
			}
			return obj{"url": p.ticket(in.Path, in.Version)}, nil
		},
		"POST /api/trash/empty": func(r *http.Request, body func(any) error) (any, error) {
			var in struct {
				Path string
				All  bool
			}
			if err := body(&in); err != nil {
				return nil, err
			}
			if in.Path == "" && !in.All { // a forgotten field must not empty everything
				return nil, errors.New("the file is missing")
			}
			freed, err := a.EmptyTrash(r.Context(), in.Path)
			return obj{"freedBytes": freed}, err
		},
		"POST /api/invite": func(r *http.Request, _ func(any) error) (any, error) {
			code, err := a.Invite(r.Context())
			return obj{"code": code, "minutes": int(host.InviteTTL.Minutes())}, err
		},
		"POST /api/devices/remove": func(r *http.Request, body func(any) error) (any, error) {
			var in struct{ ID int64 }
			if err := body(&in); err != nil {
				return nil, err
			}
			return nil, a.RemoveDevice(r.Context(), in.ID)
		},
		"POST /api/settings": func(_ *http.Request, body func(any) error) (any, error) {
			var in Settings
			if err := body(&in); err != nil {
				return nil, err
			}
			return nil, a.Apply(in)
		},
		"POST /api/pause": func(_ *http.Request, body func(any) error) (any, error) {
			var in struct{ Paused bool }
			if err := body(&in); err != nil {
				return nil, err
			}
			return nil, a.SetPaused(in.Paused)
		},
		"POST /api/folder": func(_ *http.Request, body func(any) error) (any, error) {
			var in struct{ Dir string }
			if err := body(&in); err != nil {
				return nil, err
			}
			return nil, a.RecreateFolder(in.Dir)
		},
		"POST /api/unblock": func(*http.Request, func(any) error) (any, error) {
			if a.opt.Desktop.Unblock == nil {
				return nil, errors.New("not available on this system")
			}
			return nil, a.opt.Desktop.Unblock()
		},
		"POST /api/open": func(_ *http.Request, body func(any) error) (any, error) {
			var in struct{ What, Path string }
			if err := body(&in); err != nil {
				return nil, err
			}
			return nil, a.openFolder(in.What, in.Path)
		},
		"POST /api/sync":       func(*http.Request, func(any) error) (any, error) { a.SyncNow(); return nil, nil },
		"POST /api/disconnect": func(*http.Request, func(any) error) (any, error) { return nil, a.Disconnect() },
		"POST /api/quit":       func(*http.Request, func(any) error) (any, error) { a.Quit(); return nil, nil },
		// Used by a second process to show the panel of the one already open.
		"POST /api/code": func(*http.Request, func(any) error) (any, error) { return obj{"url": p.enterURL()}, nil },
	} {
		mux.HandleFunc(route, p.serve(c))
	}
	mux.HandleFunc("POST /api/enter", p.enter)
	mux.HandleFunc("GET /download/{ticket}/{name}", p.download)
	mux.Handle("GET /", http.FileServerFS(web))
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		h := w.Header()
		h.Set("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")
		h.Set("X-Content-Type-Options", "nosniff")
		h.Set("Referrer-Policy", "no-referrer")
		h.Set("Cache-Control", "no-store")
		// A site can point its own name at 127.0.0.1: only the real address is
		// served.
		if r.Host != p.addr {
			http.Error(w, "wrong address", http.StatusMisdirectedRequest)
			return
		}
		mux.ServeHTTP(w, r)
	})
}

func (p *panel) serve(c call) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if subtle.ConstantTimeCompare([]byte(r.Header.Get(keyHeader)), []byte(p.key)) != 1 {
			reply(w, http.StatusUnauthorized, map[string]string{"error": "Open the panel from the program's icon."})
			return
		}
		out, err := c(r, func(v any) error {
			if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<20)).Decode(v); err != nil {
				return errors.New("invalid request")
			}
			return nil
		})
		if err != nil {
			reply(w, http.StatusUnprocessableEntity, map[string]string{"error": err.Error()})
			return
		}
		if out == nil {
			out = struct{}{}
		}
		reply(w, http.StatusOK, out)
	}
}

func reply(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(v) // if the browser hung up, there is nobody to tell
}

// enter trades a single-use code for the panel key.
func (p *panel) enter(w http.ResponseWriter, r *http.Request) {
	var in struct{ Code string }
	err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096)).Decode(&in)
	p.mu.Lock()
	until, ok := p.codes[in.Code]
	delete(p.codes, in.Code)
	p.mu.Unlock()
	if err != nil || !ok || time.Now().After(until) {
		reply(w, http.StatusUnauthorized, map[string]string{"error": "That link was already used. Open the panel from the program's icon."})
		return
	}
	reply(w, http.StatusOK, map[string]string{"key": p.key})
}

func (p *panel) ticket(file string, version int64) string {
	id := rand.Text()
	p.mu.Lock()
	defer p.mu.Unlock()
	for k, t := range p.tickets {
		if time.Now().After(t.until) {
			delete(p.tickets, k)
		}
	}
	p.tickets[id] = ticket{path: file, version: version, until: time.Now().Add(ticketTTL)}
	return "/download/" + id + "/" + url.PathEscape(path.Base(file))
}

// download sends a file to the browser. A link can't carry the key in a header,
// so it uses a single-use permit.
func (p *panel) download(w http.ResponseWriter, r *http.Request) {
	p.mu.Lock()
	t, ok := p.tickets[r.PathValue("ticket")]
	delete(p.tickets, r.PathValue("ticket"))
	p.mu.Unlock()
	if !ok || time.Now().After(t.until) {
		http.Error(w, "The download expired. Go back to the panel and ask for it again.", http.StatusGone)
		return
	}
	q := url.Values{"path": {t.path}}
	if t.version > 0 {
		q.Set("version", strconv.FormatInt(t.version, 10))
	}
	res, err := p.app.request(r.Context(), http.MethodGet, api.PathContent, q)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}
	defer res.Body.Close()
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", res.Header.Get("Content-Length"))
	w.Header().Set("Content-Disposition", mime.FormatMediaType("attachment", map[string]string{"filename": path.Base(t.path)}))
	_, _ = io.Copy(w, res.Body)
}

// openFolder opens one of the known folders; never an arbitrary path.
func (a *App) openFolder(what, file string) error {
	cfg := a.config()
	if a.opt.Desktop.Open == nil || cfg.Dir == "" {
		return errors.New("the folder can't be opened from here")
	}
	target := cfg.Dir
	switch what {
	case "sync":
	case "trash":
		target = filepath.Join(cfg.Dir, api.MetaDir, "trash")
	case "file": // the folder that contains a synced file
		if err := api.ValidatePath(file); err != nil {
			return err
		}
		target = filepath.Join(cfg.Dir, filepath.FromSlash(path.Dir(file)))
	case "logs":
		target = filepath.Join(a.opt.Home, logsDir)
	default:
		return errors.New("unknown folder")
	}
	if st, err := os.Stat(target); err != nil || !st.IsDir() {
		return errors.New("that folder isn't on this device")
	}
	return a.opt.Desktop.Open(target)
}

// Remote talks to a program that is already open.
type Remote struct{ in instance }

// FindRunning looks for an open program with that configuration.
func FindRunning(home string) (*Remote, error) {
	in, err := readInstance(home)
	if err != nil {
		return nil, err
	}
	r := &Remote{in: in}
	_, err = r.EnterURL()
	return r, err
}

func (r *Remote) post(route string, out any) error {
	req, err := http.NewRequest(http.MethodPost, "http://"+r.in.Addr+route, strings.NewReader("{}"))
	if err != nil {
		return err
	}
	req.Header.Set(keyHeader, r.in.Key)
	res, err := (&http.Client{Timeout: 5 * time.Second}).Do(req)
	if err != nil {
		return err
	}
	defer res.Body.Close()
	if res.StatusCode != http.StatusOK {
		return fmt.Errorf("the open program answered %d", res.StatusCode)
	}
	return json.NewDecoder(res.Body).Decode(out)
}

// EnterURL asks for an address that opens the panel.
func (r *Remote) EnterURL() (string, error) {
	var out struct{ URL string }
	err := r.post("/api/code", &out)
	return out.URL, err
}

// Quit asks it to close.
func (r *Remote) Quit() error { return r.post("/api/quit", &struct{}{}) }
