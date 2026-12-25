// Command client keeps a folder in sync without an interface. People use
// cmd/rust-box.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io/fs"
	"log/slog"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/app"
	"rust-box/internal/link"
	"rust-box/internal/syncer"
)

func main() {
	dir := flag.String("dir", "", "folder to sync (required)")
	code := flag.String("code", "", "link code, only needed the first time")
	name := flag.String("name", app.DeviceName(), "name of this device")
	poll := flag.Duration("poll", 2*time.Second, "how often to check the server")
	keep := flag.Int("keep", 0, "days to keep the local trash (0 = forever)")
	flag.Parse()
	log := slog.New(slog.NewTextHandler(os.Stderr, nil))
	if err := run(*dir, *code, *name, *poll, *keep, log); err != nil {
		log.Error("the client stopped", "err", err)
		os.Exit(1)
	}
}

func run(dir, code, name string, poll time.Duration, keep int, log *slog.Logger) error {
	if dir == "" {
		return errors.New("-dir is missing")
	}
	dir, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	p, err := connection(ctx, filepath.Join(dir, api.MetaDir, "connection.json"), code, name)
	if err != nil {
		return err
	}
	d, err := link.NewDialer(p.Hosts, p.Fingerprint, nil)
	if err != nil {
		return err
	}
	s, err := syncer.New(ctx, syncer.Config{Dir: dir, HTTP: d.Client(), BaseURL: link.BaseURL, Token: p.Token, Client: p.Name,
		Poll: poll, TrashDays: keep, Log: log.With("client", p.Name)})
	if err != nil {
		return err
	}
	defer s.Close()
	log.Info("syncing", "dir", dir, "client", p.Name)
	return s.Run(ctx)
}

// connection reads how to connect, or finds out with a code the first time.
func connection(ctx context.Context, file, code, name string) (p link.Paired, err error) {
	if code == "" {
		b, err := os.ReadFile(file)
		if errors.Is(err, fs.ErrNotExist) {
			return p, errors.New("this folder isn't linked yet: -code is required")
		}
		if err != nil {
			return p, err
		}
		return p, json.Unmarshal(b, &p)
	}
	if p, err = link.Pair(ctx, code, name); err != nil {
		return p, err
	}
	b, err := json.Marshal(p)
	if err != nil {
		return p, err
	}
	if err := os.MkdirAll(filepath.Dir(file), 0o700); err != nil {
		return p, err
	}
	if err := os.WriteFile(file, b, 0o600); err != nil {
		return p, fmt.Errorf("save the connection: %w", err)
	}
	return p, nil
}
