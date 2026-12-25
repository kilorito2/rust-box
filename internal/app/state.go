package app

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/url"
	"runtime"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/link"
	"rust-box/internal/syncer"
)

// State is everything the panel shows.
type State struct {
	Version string        `json:"version"`
	OS      string        `json:"os"`
	Role    Role          `json:"role"`
	Device  string        `json:"device"`
	Dir     string        `json:"dir"`
	Paused  bool          `json:"paused"`
	Sync    syncer.Status `json:"sync"`
	Server  *api.Status   `json:"server"` // nil if it couldn't be queried
	Host    *HostState    `json:"host"`   // nil if another device stores the files
	// FolderMissing asks to choose the synced folder again.
	FolderMissing bool       `json:"isFolderMissing"`
	KeepDays      int        `json:"keepDays"`
	Autostart     *bool      `json:"autostart"` // nil = not available
	CanPick       bool       `json:"canPickFolder"`
	Suggest       *Suggested `json:"suggest"` // only before setting up
}

// HostState is specific to the device that stores the files.
type HostState struct {
	DataDir    string `json:"dataDir"`
	Port       int    `json:"port"`
	LAN        bool   `json:"lan"`
	PublicHost string `json:"publicHost"`
	FreeBytes  int64  `json:"freeBytes"` // -1 = unknown
	Blocked    bool   `json:"isBlocked"` // the firewall keeps the other devices out
}

// Suggested holds the wizard's initial values.
type Suggested struct {
	Name    string `json:"name"`
	Dir     string `json:"dir"`
	DataDir string `json:"dataDir"`
}

// cachedSummary avoids querying the server on every panel refresh.
type cachedSummary struct {
	at time.Time
	st *api.Status
}

const summaryTTL = 3 * time.Second

// State builds a snapshot of the program. deep includes what has to be asked of the server.
func (a *App) State(ctx context.Context, deep bool) State {
	cfg, r, d := a.config(), a.running(), a.opt.Desktop
	st := State{Version: a.opt.Version, OS: runtime.GOOS, Role: cfg.Role, Device: cfg.Link.Name, Dir: cfg.Dir, Paused: cfg.Paused,
		KeepDays: cfg.KeepDays, CanPick: d.PickFolder != nil, Sync: syncer.Status{Phase: syncer.PhaseStarting, Problems: []syncer.Problem{}}}
	if d.Autostart != nil {
		if on, err := d.Autostart(); err == nil {
			st.Autostart = &on
		}
	}
	if cfg.Role == "" {
		st.Suggest = &Suggested{Name: DeviceName(), Dir: suggestDir(), DataDir: a.defaultDataDir()}
		return st
	}
	if cfg.Role == RoleHost {
		st.Host = &HostState{DataDir: cfg.DataDir, Port: cfg.Port, LAN: cfg.LAN, PublicHost: cfg.PublicHost, FreeBytes: -1}
		if d.FreeSpace != nil && deep {
			if n, err := d.FreeSpace(cfg.DataDir); err == nil {
				st.Host.FreeBytes = n
			}
		}
		st.Host.Blocked = deep && cfg.LAN && a.isBlocked()
	}
	if r == nil {
		return st
	}
	r.mu.Lock()
	s, err := r.sync, r.err
	r.mu.Unlock()
	switch {
	case s != nil:
		st.Sync = s.Status()
	case errors.Is(err, syncer.ErrUnlinked):
		st.Sync.Phase, st.Sync.Error = syncer.PhaseUnlinked, err.Error()
	case errors.Is(err, syncer.ErrFolderMissing):
		st.Sync.Phase, st.Sync.Error, st.FolderMissing = syncer.PhaseError, syncer.ErrFolderMissing.Error(), true
	case err != nil:
		st.Sync.Phase, st.Sync.Error = syncer.PhaseError, err.Error()
	}
	if deep {
		st.Server = a.serverStatus(ctx, r)
	}
	return st
}

func (a *App) isBlocked() bool {
	if a.opt.Desktop.Blocked == nil {
		return false
	}
	a.mu.Lock()
	c := a.blocked
	a.mu.Unlock()
	if time.Since(c.at) < summaryTTL {
		return c.on
	}
	on, err := a.opt.Desktop.Blocked()
	if err != nil {
		a.log.Debug("couldn't query the firewall", "err", err)
	}
	a.mu.Lock()
	a.blocked.at, a.blocked.on = time.Now(), on
	a.mu.Unlock()
	return on
}

func (a *App) serverStatus(ctx context.Context, r *running) *api.Status {
	a.mu.Lock()
	c := a.summary
	a.mu.Unlock()
	if time.Since(c.at) < summaryTTL {
		return c.st
	}
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	c = cachedSummary{st: &api.Status{}}
	if a.ask(ctx, http.MethodGet, api.PathStatus, nil, c.st) != nil {
		c.st = nil
	}
	c.at = time.Now()
	a.mu.Lock()
	if a.run == r {
		a.summary = c
	}
	a.mu.Unlock()
	return c.st
}

var errOffline = errors.New("can't reach the device that stores the files: check that it's on and connected")

// request makes a request to the server with this device's key.
func (a *App) request(ctx context.Context, method, route string, q url.Values) (*http.Response, error) {
	r := a.running()
	if r == nil || r.http == nil {
		return nil, errNotSet
	}
	req, err := http.NewRequestWithContext(ctx, method, link.BaseURL+route+"?"+q.Encode(), nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+a.config().Link.Token)
	res, err := r.http.Do(req)
	if err != nil {
		return nil, errOffline
	}
	if res.StatusCode != http.StatusOK {
		defer res.Body.Close()
		var eb api.ErrorBody
		if json.NewDecoder(io.LimitReader(res.Body, 1<<16)).Decode(&eb) != nil || eb.Error.Message == "" {
			return nil, errors.New("unexpected response from the server")
		}
		return nil, errors.New(eb.Error.Message)
	}
	return res, nil
}

func (a *App) ask(ctx context.Context, method, route string, q url.Values, out any) error {
	res, err := a.request(ctx, method, route, q)
	if err != nil {
		return err
	}
	defer res.Body.Close()
	return json.NewDecoder(io.LimitReader(res.Body, 64<<20)).Decode(out)
}

// Summary sums up the state in one phrase, for the tray icon. The phase is empty
// when paused or not set up.
func (a *App) Summary() (syncer.Phase, string) {
	st := a.State(context.Background(), false)
	switch {
	case st.Role == "":
		return "", "Not set up yet"
	case st.Paused:
		return "", "Paused"
	}
	text := map[syncer.Phase]string{syncer.PhaseOK: "Up to date", syncer.PhaseStarting: "Checking the folder", syncer.PhaseSyncing: "Syncing",
		syncer.PhaseOffline: "Offline", syncer.PhaseUnlinked: "Device unlinked", syncer.PhaseError: "There is a problem"}[st.Sync.Phase]
	if n := len(st.Sync.Problems); n > 0 && st.Sync.Phase == syncer.PhaseOK {
		text = "Some files aren't synced"
	}
	return st.Sync.Phase, text
}

// Paused tells whether syncing is paused.
func (a *App) Paused() bool { return a.config().Paused }

// OpenFolder opens the synced folder.
func (a *App) OpenFolder() error { return a.openFolder("sync", "") }
