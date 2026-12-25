// Command rust-box is the program people use: a panel in the browser, a tray icon
// and syncing in the background.
package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/signal"
	"syscall"

	"rust-box/internal/app"
	"rust-box/internal/desktop"
	"rust-box/internal/lock"
)

// version is filled in by the build with -ldflags "-X main.version=…".
var version = "dev"

type flags struct {
	home, panel, lan    string
	background, noTray  bool
	portable, uninstall bool
	allow               bool
	showVersion         bool
}

func main() {
	var f flags
	flag.StringVar(&f.home, "home", "", "configuration folder (default: the user's)")
	flag.StringVar(&f.panel, "panel", "", "panel address, for example 127.0.0.1:8080")
	flag.BoolVar(&f.background, "background", false, "start without opening the panel")
	flag.BoolVar(&f.noTray, "no-tray", false, "don't show the icon next to the clock")
	flag.StringVar(&f.lan, "lan", "", "own address where other devices are accepted (default: all)")
	flag.BoolVar(&f.portable, "portable", false, "run the program from where it is, without installing")
	flag.BoolVar(&f.uninstall, "uninstall", false, "remove the program from this device")
	flag.BoolVar(&f.allow, "allow-network", false, "allow connections in Windows Firewall (as administrator)")
	flag.BoolVar(&f.showVersion, "version", false, "show the version")
	flag.Parse()
	if f.showVersion {
		fmt.Println(version)
		return
	}
	if err := run(f); err != nil {
		tell(err)
		os.Exit(1)
	}
}

func run(f flags) error {
	custom := f.home != "" // a test or a separate setup: no installing
	if !custom {
		home, err := app.DefaultHome()
		if err != nil {
			return err
		}
		f.home = home
		if done, err := install(f); done || err != nil {
			return err
		}
	}

	logFile, err := app.OpenLog(f.home)
	if err != nil {
		return fmt.Errorf("can't write to %s: %w", f.home, err)
	}
	var out io.Writer = logFile
	if custom {
		out = io.MultiWriter(logFile, os.Stderr)
	}
	log := slog.New(slog.NewTextHandler(out, nil))
	log.Info("starting", "version", version)

	a, err := app.New(app.Options{Home: f.home, Panel: f.panel, LANHost: f.lan, Version: version, Log: log, Desktop: features(custom)})
	if errors.Is(err, lock.ErrHeld) {
		return showRunning(f)
	}
	if err != nil {
		log.Error("can't start", "err", err)
		return err
	}
	defer a.Close()

	sig := make(chan os.Signal, 1)
	signal.Notify(sig, os.Interrupt, syscall.SIGTERM)
	go func() { <-sig; a.Quit() }()
	if !f.background {
		if err := desktop.Open(a.EnterURL()); err != nil {
			log.Warn("the browser didn't open", "err", err)
			fmt.Println("Open this address in your browser:", a.EnterURL())
		}
	}
	wait(a, f.noTray)
	log.Info("closing")
	return nil
}

// showRunning brings the program that was already open to the front.
func showRunning(f flags) error {
	if f.background {
		return nil
	}
	r, err := app.FindRunning(f.home)
	if err != nil {
		return errors.New("the program is already open but isn't responding: close it from Task Manager and try again")
	}
	url, err := r.EnterURL()
	if err != nil {
		return err
	}
	return desktop.Open(url)
}
