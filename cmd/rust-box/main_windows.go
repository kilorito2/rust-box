package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"

	"golang.org/x/sys/windows/registry"

	"rust-box/internal/app"
	"rust-box/internal/desktop"
	"rust-box/internal/lock"
	"rust-box/internal/syncer"
)

const title = "Rust Box"

func tell(err error) {
	fmt.Fprintln(os.Stderr, err)
	desktop.Tell(title, strings.ToUpper(err.Error()[:1])+err.Error()[1:]+".", true)
}

func features(custom bool) app.Desktop {
	d := app.Desktop{Open: desktop.OpenFolder, PickFolder: desktop.PickFolder, FreeSpace: desktop.FreeSpace}
	exe, err := os.Executable()
	if err != nil {
		return d
	}
	d.Blocked = func() (bool, error) { return desktop.FirewallBlocks(exe) }
	d.Unblock = func() error { return desktop.AskFirewall(exe) }
	if !custom {
		s := desktop.Startup{Root: registry.CURRENT_USER, Exe: exe}
		d.Autostart, d.SetAutostart = s.Enabled, s.Set
	}
	return d
}

// install offers to install or update when a downloaded copy is opened. done means
// this process has nothing left to do.
func install(f flags) (done bool, err error) {
	self, err := os.Executable()
	if err != nil {
		return false, err
	}
	if f.allow {
		return true, desktop.AllowFirewall(self)
	}
	in, err := desktop.NewInstaller(version)
	if err != nil {
		return false, err
	}
	if f.uninstall {
		return true, uninstall(in, self, f.home)
	}
	if f.portable || strings.EqualFold(filepath.Clean(self), in.Exe()) {
		return false, nil
	}
	installed, same, err := in.Compare(self)
	if err != nil {
		return false, err
	}
	switch {
	case same:
		return true, launch(in)
	case installed:
		if !desktop.Confirm(title, "Update Rust Box to version "+version+"?\n\nYour settings and your files stay as they are.") {
			return true, nil
		}
	default:
		switch desktop.Ask(title, "Install Rust Box on this device?\n\nIt goes in the Start menu and opens on its own when the computer starts. You can change that or uninstall it at any time.\n\nChoose \"No\" to use it without installing.") {
		case desktop.No:
			return false, nil
		case desktop.Cancel:
			return true, nil
		}
	}
	if err := closeRunning(f.home); err != nil {
		return true, err
	}
	if err := in.Install(self); err != nil {
		return true, fmt.Errorf("couldn't install: %w", err)
	}
	return true, launch(in)
}

func launch(in desktop.Installer) error { return exec.Command(in.Exe()).Start() }

// closeRunning closes the open program and waits for it to release its data.
func closeRunning(home string) error {
	if err := os.MkdirAll(home, 0o700); err != nil {
		return err
	}
	for i := 0; i < 100; i++ {
		release, err := lock.Acquire(filepath.Join(home, "program.lock"))
		if err == nil {
			release()
			return nil
		}
		if i%20 == 0 {
			if r, err := app.FindRunning(home); err == nil {
				_ = r.Quit()
			}
		}
		time.Sleep(200 * time.Millisecond)
	}
	return fmt.Errorf("couldn't close the version that is open: close it from its icon and try again")
}

func uninstall(in desktop.Installer, self, home string) error {
	if !desktop.Confirm(title, "Uninstall Rust Box?\n\nYour synced files and your settings stay on this device.") {
		return nil
	}
	if err := closeRunning(home); err != nil {
		return err
	}
	if err := in.Uninstall(self); err != nil {
		return fmt.Errorf("couldn't uninstall completely: %w", err)
	}
	desktop.Tell(title, "Rust Box was uninstalled. The program's data is still in:\n"+home, false)
	return nil
}

func wait(a *app.App, hidden bool) {
	if hidden {
		<-a.Done()
		return
	}
	openPanel := func() { _ = desktop.Open(a.EnterURL()) }
	desktop.Tray{
		Look: func() (desktop.Mood, string, bool) {
			mood, text := a.Summary()
			return map[syncer.Phase]desktop.Mood{syncer.PhaseOK: desktop.MoodOK, syncer.PhaseSyncing: desktop.MoodBusy, syncer.PhaseStarting: desktop.MoodBusy,
				syncer.PhaseError: desktop.MoodError, syncer.PhaseUnlinked: desktop.MoodError, syncer.PhaseOffline: desktop.MoodOff, "": desktop.MoodOff}[mood], text, a.Paused()
		},
		OpenPanel: openPanel,
		OpenFolder: func() {
			if a.OpenFolder() != nil {
				openPanel()
			}
		},
		Pause: func(on bool) { _ = a.SetPaused(on) },
		Quit:  a.Quit,
		Done:  a.Done(),
	}.Run()
}
