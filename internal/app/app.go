package app

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/host"
	"rust-box/internal/link"
	"rust-box/internal/lock"
	"rust-box/internal/meta"
	"rust-box/internal/syncer"
)

const (
	retryEvery = 10 * time.Second
	cleanEvery = 12 * time.Hour
)

// Options are the startup options.
type Options struct {
	Home    string // configuration folder
	Panel   string // panel address; empty = a free port starting at DefaultPanelPort
	LANHost string // own address where other devices are accepted; empty = all
	Version string
	Log     *slog.Logger
	Desktop Desktop
}

// Desktop holds the functions that depend on the operating system. Any of them may
// be nil: the panel hides what isn't available.
type Desktop struct {
	Open         func(target string) error                               // opens a folder
	PickFolder   func(ctx context.Context, start string) (string, error) // "" if canceled
	FreeSpace    func(dir string) (int64, error)                         // free bytes
	Autostart    func() (bool, error)                                    // whether it starts with the system
	SetAutostart func(on bool) error
	Blocked      func() (bool, error) // whether the firewall is stopping the other devices
	Unblock      func() error         // asks the person for permission to fix it
}

// App is the running program.
type App struct {
	opt    Options
	log    *slog.Logger
	unlock func()
	quit   chan struct{}
	once   sync.Once

	setup sync.Mutex // one configuration operation at a time

	mu      sync.Mutex
	cfg     Config
	run     *running
	panel   *panel
	summary cachedSummary
	blocked struct {
		at time.Time
		on bool
	}
}

// running is what depends on the configuration: it is rebuilt when that changes.
type running struct {
	cancel context.CancelFunc
	done   sync.WaitGroup
	http   *http.Client // to talk to the server
	wake   chan struct{}

	mu   sync.Mutex
	host *host.Host
	sync *syncer.Syncer
	err  error // why it isn't working
}

// New prepares the program. It fails with lock.ErrHeld if it's already open.
func New(opt Options) (*App, error) {
	var err error
	if opt.Home, err = filepath.Abs(opt.Home); err != nil { // the configuration stores paths derived from this one
		return nil, err
	}
	if err := os.MkdirAll(opt.Home, 0o700); err != nil {
		return nil, err
	}
	unlock, err := lock.Acquire(filepath.Join(opt.Home, "program.lock"))
	if err != nil {
		return nil, err
	}
	a := &App{opt: opt, log: opt.Log, unlock: unlock, quit: make(chan struct{})}
	if a.cfg, err = loadConfig(a.configFile()); err != nil {
		unlock()
		return nil, err
	}
	if a.panel, err = newPanel(a); err != nil {
		unlock()
		return nil, err
	}
	a.start()
	return a, nil
}

func (a *App) configFile() string { return filepath.Join(a.opt.Home, "config.json") }

// Quit asks to finish; Done tells when. Close waits for everything to stop.
func (a *App) Quit()                 { a.once.Do(func() { close(a.quit) }) }
func (a *App) Done() <-chan struct{} { return a.quit }

// Close stops everything and releases the data.
func (a *App) Close() {
	a.Quit()
	a.setup.Lock()
	defer a.setup.Unlock()
	a.stop()
	a.panel.close()
	a.unlock()
}

// EnterURL is an address that opens the panel, valid only once.
func (a *App) EnterURL() string { return a.panel.enterURL() }

func (a *App) config() Config { a.mu.Lock(); defer a.mu.Unlock(); return a.cfg }

// update changes and saves the configuration. If it can't be saved, it doesn't change.
func (a *App) update(change func(*Config)) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	next := a.cfg
	change(&next)
	if err := saveConfig(a.configFile(), next); err != nil {
		return fmt.Errorf("couldn't save the settings: %w", err)
	}
	a.cfg = next
	return nil
}

// start launches whatever the configuration asks for. The caller holds a.setup, or
// is New.
func (a *App) start() {
	cfg := a.config()
	if cfg.Role == "" {
		return
	}
	ctx, cancel := context.WithCancel(context.Background())
	r := &running{cancel: cancel, wake: make(chan struct{}, 1)}
	hosts := cfg.Link.Hosts
	if cfg.Role == RoleHost {
		hosts = []string{localAddr(cfg.Port)}
	}
	d, err := link.NewDialer(hosts, cfg.Link.Fingerprint, func(hosts []string) {
		if cfg.Role == RoleMember {
			if err := a.update(func(c *Config) { c.Link.Hosts = hosts }); err != nil {
				a.log.Warn("the server's new address wasn't saved", "err", err)
			}
		}
	})
	if err != nil {
		r.err = err
	} else {
		r.http = d.Client()
		r.done.Add(1)
		go func() { defer r.done.Done(); a.superviseSync(ctx, r) }()
	}
	if cfg.Role == RoleHost {
		r.done.Add(1)
		go func() { defer r.done.Done(); a.superviseHost(ctx, r) }()
	}
	a.mu.Lock()
	a.run = r
	a.summary = cachedSummary{}
	a.mu.Unlock()
}

func (a *App) stop() {
	a.mu.Lock()
	r := a.run
	a.run = nil
	a.mu.Unlock()
	if r == nil {
		return
	}
	r.cancel()
	r.done.Wait()
	if r.http != nil {
		r.http.CloseIdleConnections()
	}
}

func (a *App) restart() { a.stop(); a.start() }

func (a *App) running() *running { a.mu.Lock(); defer a.mu.Unlock(); return a.run }

func localAddr(port int) string { return net.JoinHostPort("127.0.0.1", strconv.Itoa(port)) }

func (a *App) listenAddr(c Config) string {
	if c.LAN {
		return net.JoinHostPort(a.opt.LANHost, strconv.Itoa(c.Port))
	}
	return localAddr(c.Port)
}

// superviseHost keeps the server open and runs the periodic cleanup.
func (a *App) superviseHost(ctx context.Context, r *running) {
	for ctx.Err() == nil {
		cfg := a.config()
		var h *host.Host
		err := guard(func() (err error) {
			if h, err = host.Open(ctx, cfg.DataDir, a.log.With("part", "server")); err != nil {
				return err
			}
			if err = h.Listen(a.listenAddr(cfg)); err != nil {
				h.Close()
			}
			return err
		})
		if ctx.Err() != nil && err != nil {
			return
		}
		if err != nil {
			a.log.Error("the server doesn't start", "err", err)
			r.fail(fmt.Errorf("couldn't open the store at %s: %w", cfg.DataDir, err))
			sleep(ctx, retryEvery, nil)
			continue
		}
		r.mu.Lock()
		r.host, r.err = h, nil
		r.mu.Unlock()
		r.poke()
		for ctx.Err() == nil {
			if _, err := h.Clean(ctx, a.config().KeepDays); err != nil && ctx.Err() == nil {
				a.log.Error("the cleanup failed", "err", err)
			}
			sleep(ctx, cleanEvery, nil)
		}
		r.mu.Lock()
		r.host = nil
		r.mu.Unlock()
		h.Close()
	}
}

// superviseSync keeps syncing going and retries it if it falls over.
func (a *App) superviseSync(ctx context.Context, r *running) {
	for ctx.Err() == nil {
		cfg := a.config()
		if cfg.Paused {
			sleep(ctx, time.Hour, r.wake)
			continue
		}
		if cfg.Role == RoleHost && r.hostNow() == nil {
			sleep(ctx, time.Second, r.wake) // the server is still being opened
			continue
		}
		s, err := syncer.New(ctx, syncer.Config{Dir: cfg.Dir, MustExist: !cfg.Fresh, HTTP: r.http, BaseURL: link.BaseURL,
			Token: cfg.Link.Token, Client: cfg.Link.Name, TrashDays: cfg.KeepDays, Log: a.log.With("part", "sync")})
		if err == nil {
			if cfg.Fresh {
				if err := a.update(func(c *Config) { c.Fresh = false }); err != nil {
					a.log.Error("the configuration wasn't saved", "err", err)
				}
			}
			r.setSync(s, nil)
			// Pausing cuts the syncing without touching the server.
			runCtx, cancel := context.WithCancel(ctx)
			stop := make(chan struct{})
			go func() {
				defer cancel()
				for {
					select {
					case <-stop:
						return
					case <-ctx.Done():
						return
					case <-r.wake:
						if a.config().Paused {
							return
						}
						s.Kick()
					}
				}
			}()
			err = guard(func() error { return s.Run(runCtx) })
			close(stop)
			r.setSync(nil, err)
			if cerr := s.Close(); cerr != nil {
				a.log.Warn("close the folder", "err", cerr)
			}
		} else {
			r.setSync(nil, err)
		}
		if err != nil && ctx.Err() == nil {
			a.log.Error("syncing stopped", "err", err)
			sleep(ctx, retryEvery, r.wake)
		}
	}
}

// guard turns a programming failure into an error: the rest of the program goes on
// and syncing is retried.
func guard(fn func() error) (err error) {
	defer func() {
		if p := recover(); p != nil {
			err = fmt.Errorf("internal error: %v", p)
		}
	}()
	return fn()
}

func sleep(ctx context.Context, d time.Duration, wake <-chan struct{}) {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-ctx.Done():
	case <-t.C:
	case <-wake:
	}
}

func (r *running) fail(err error) { r.mu.Lock(); r.err = err; r.mu.Unlock() }

func (r *running) setSync(s *syncer.Syncer, err error) {
	r.mu.Lock()
	r.sync, r.err = s, err
	r.mu.Unlock()
}

func (r *running) hostNow() *host.Host { r.mu.Lock(); defer r.mu.Unlock(); return r.host }

func (r *running) poke() {
	select {
	case r.wake <- struct{}{}:
	default:
	}
}

var errAlreadySet = errors.New("this device is already set up")

// SetupHost sets this device up to store everyone's files.
func (a *App) SetupHost(ctx context.Context, dir, dataDir, name string, keepDays int) error {
	a.setup.Lock()
	defer a.setup.Unlock()
	if a.config().Role != "" {
		return errAlreadySet
	}
	if dataDir == "" {
		dataDir = a.defaultDataDir()
	}
	dir, err := checkFolder(dir, a.opt.Home, dataDir)
	if err != nil {
		return err
	}
	if dataDir != a.defaultDataDir() {
		if dataDir, err = checkFolder(dataDir, dir); err != nil {
			return err
		}
	}
	if !api.ValidClientName(name) {
		return errBadName
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return fmt.Errorf("couldn't create the folder: %w", err)
	}
	h, err := host.Open(ctx, dataDir, a.log)
	if err != nil {
		return fmt.Errorf("couldn't prepare the store: %w", err)
	}
	defer h.Close()
	port, err := freePort()
	if err != nil {
		return err
	}
	d, token, err := h.Meta.AddDevice(ctx, name)
	if err != nil {
		return err
	}
	h.Close()
	if err := a.update(func(c *Config) {
		*c = Config{Role: RoleHost, Dir: dir, Fresh: true, DataDir: dataDir, Port: port, KeepDays: keepDays,
			Link: link.Paired{Name: d.Name, Token: token, Fingerprint: h.Fingerprint()}}
	}); err != nil {
		return err
	}
	a.start()
	return nil
}

var errBadName = errors.New("the device name can have letters, numbers, spaces, dots and dashes, up to 40 characters")

func (a *App) defaultDataDir() string { return filepath.Join(a.opt.Home, "server") }

func freePort() (int, error) {
	for p := host.DefaultPort; p < host.DefaultPort+50; p++ {
		if p == DefaultPanelPort {
			continue
		}
		ln, err := net.Listen("tcp", localAddr(p))
		if err == nil {
			return p, ln.Close()
		}
	}
	return 0, errors.New("there are no free ports for the server")
}

// SetupMember links this device to another one that stores the files.
func (a *App) SetupMember(ctx context.Context, dir, code, name string) error {
	a.setup.Lock()
	defer a.setup.Unlock()
	if a.config().Role != "" {
		return errAlreadySet
	}
	dir, err := checkFolder(dir, a.opt.Home)
	if err != nil {
		return err
	}
	if !api.ValidClientName(name) {
		return errBadName
	}
	// The folder goes before the code, which only works once.
	_, missing := os.Stat(dir)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return fmt.Errorf("couldn't create the folder: %w", err)
	}
	p, err := link.Pair(ctx, code, name)
	if err != nil {
		if missing != nil {
			_ = os.Remove(dir) // don't leave the one just created lying around
		}
		a.log.Warn("couldn't link", "err", err, "detail", errors.Unwrap(err))
		return err
	}
	if err := a.update(func(c *Config) { *c = Config{Role: RoleMember, Dir: dir, Fresh: true, Link: p} }); err != nil {
		return err
	}
	a.start()
	return nil
}

// Disconnect forgets the configuration. The files and the server's data stay.
func (a *App) Disconnect() error {
	a.setup.Lock()
	defer a.setup.Unlock()
	a.stop()
	return a.update(func(c *Config) { *c = Config{} })
}

// RecreateFolder creates the synced folder again if it was deleted or moved.
func (a *App) RecreateFolder(dir string) error {
	a.setup.Lock()
	defer a.setup.Unlock()
	cfg := a.config()
	if cfg.Role == "" {
		return errNotSet
	}
	dir, err := checkFolder(dir, a.opt.Home, cfg.DataDir)
	if err != nil {
		return err
	}
	a.stop()
	err = a.update(func(c *Config) { c.Dir, c.Fresh = dir, true })
	a.start()
	return err
}

var errNotSet = errors.New("this device isn't set up yet")

// SetPaused stops or resumes syncing.
func (a *App) SetPaused(on bool) error {
	if err := a.update(func(c *Config) { c.Paused = on }); err != nil {
		return err
	}
	if r := a.running(); r != nil {
		r.poke()
	}
	return nil
}

// SyncNow brings the next cycle forward.
func (a *App) SyncNow() {
	if r := a.running(); r != nil {
		r.poke()
	}
}

// Settings are the settings changed from the panel; nil = no change.
type Settings struct {
	KeepDays   *int    `json:"keepDays"`
	LAN        *bool   `json:"lan"`
	PublicHost *string `json:"publicHost"`
	Autostart  *bool   `json:"autostart"`
}

// Apply changes the settings.
func (a *App) Apply(s Settings) error {
	a.setup.Lock()
	defer a.setup.Unlock()
	if s.KeepDays != nil && (*s.KeepDays < 0 || *s.KeepDays > 3650) {
		return errors.New("invalid number of days")
	}
	if s.PublicHost != nil && *s.PublicHost != "" && !api.ValidHost(*s.PublicHost) {
		return errors.New("the address has to be name:port, for example home.example.net:47600")
	}
	if s.Autostart != nil && a.opt.Desktop.SetAutostart != nil {
		if err := a.opt.Desktop.SetAutostart(*s.Autostart); err != nil {
			return fmt.Errorf("couldn't change the automatic start: %w", err)
		}
	}
	old := a.config()
	if err := a.update(func(c *Config) {
		if s.KeepDays != nil {
			c.KeepDays = *s.KeepDays
		}
		if s.LAN != nil {
			c.LAN = *s.LAN
		}
		if s.PublicHost != nil {
			c.PublicHost = *s.PublicHost
		}
	}); err != nil {
		return err
	}
	if now := a.config(); now.LAN != old.LAN || now.KeepDays != old.KeepDays {
		a.restart()
	}
	return nil
}

func (a *App) needHost() (*host.Host, error) {
	if r := a.running(); r != nil {
		if h := r.hostNow(); h != nil {
			return h, nil
		}
	}
	return nil, errors.New("that is done from the device that stores the files")
}

// Invite generates a code to link another device.
func (a *App) Invite(ctx context.Context) (string, error) {
	h, err := a.needHost()
	if err != nil {
		return "", err
	}
	cfg := a.config()
	if !cfg.LAN {
		return "", errors.New("other devices have to be allowed to connect first")
	}
	var ips, extra []string
	if a.opt.LANHost != "" {
		ips = []string{a.opt.LANHost}
	} else {
		for _, ip := range link.LocalIPs() {
			if len(ips) < 6 {
				ips = append(ips, ip.String())
			}
		}
	}
	if cfg.PublicHost != "" {
		extra = append(extra, cfg.PublicHost)
	}
	return h.Invite(ctx, ips, extra...)
}

// RemoveDevice unlinks a device.
func (a *App) RemoveDevice(ctx context.Context, id int64) error {
	h, err := a.needHost()
	if err != nil {
		return err
	}
	list, err := h.Server.Devices(ctx)
	if err != nil {
		return err
	}
	for _, d := range list {
		if d.ID == id && d.Name == a.config().Link.Name {
			return errors.New("this device can't be unlinked from itself")
		}
	}
	if err := h.Meta.RemoveDevice(ctx, id); errors.Is(err, meta.ErrNotFound) {
		return errors.New("that device was no longer linked")
	} else if err != nil {
		return err
	}
	return nil
}

// EmptyTrash permanently removes one deleted file, or all of them if path is "".
func (a *App) EmptyTrash(ctx context.Context, path string) (freed int64, err error) {
	h, err := a.needHost()
	if err != nil {
		return 0, err
	}
	if _, err := h.Meta.EmptyTrash(ctx, path); err != nil {
		return 0, err
	}
	return h.Clean(ctx, a.config().KeepDays)
}
