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

func tell(err error) {
	fmt.Fprintln(os.Stderr, err)
	desktop.Tell(version, "Rust Box couldn't open", err)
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
	if same {
		return true, launch(in)
	}
	s := desktop.Setup{
		Version: version,
		Ask: desktop.Page{Title: "Install Rust Box", Text: "One folder, identical on all your computers. It goes in the Start menu, and you can uninstall it whenever you want.",
			Option: "Open it when the computer starts", Main: "Install", Other: "Use without installing"},
		Busy: desktop.Page{Title: "Installing", Text: "This takes a few seconds."},
		Work: func(autostart bool, progress func(float64)) error {
			if err := closeRunning(f.home); err != nil {
				return err
			}
			in.Progress = func(p float64) { progress(p * .9) } // the rest is registering it
			return in.Install(self, autostart)
		},
		Done:   desktop.Page{Title: "Rust Box is ready", Text: "Next, choose the folder you want on all your computers.", Main: "Open Rust Box"},
		Failed: "It couldn't be installed",
	}
	if installed {
		s.Ask = desktop.Page{Title: "Update Rust Box", Text: "Version " + version + " replaces the one you have. Your settings and your files stay as they are.", Main: "Update", Other: "Not now"}
		s.Busy.Title = "Updating"
		s.Done.Title, s.Done.Text = "Rust Box is up to date", "It carries on syncing where it left off."
		s.Failed = "It couldn't be updated"
	}
	answer, finished := s.Run()
	switch {
	case finished && answer == desktop.Yes:
		return true, launch(in)
	case finished && installed: // it was closed to update it: syncing goes on
		return true, launch(in, "-background")
	}
	return installed || finished || answer != desktop.No, nil
}

func launch(in desktop.Installer, args ...string) error {
	return exec.Command(in.Exe(), args...).Start()
}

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
	desktop.Setup{
		Version: version,
		Ask:     desktop.Page{Title: "Uninstall Rust Box", Text: "This computer stops syncing. Your files stay in their folder, and your settings too in case you come back.", Main: "Uninstall", Other: "Cancel"},
		Busy:    desktop.Page{Title: "Uninstalling", Text: "This takes a few seconds."},
		Work: func(_ bool, progress func(float64)) error {
			if err := closeRunning(home); err != nil {
				return err
			}
			progress(.5)
			return in.Uninstall(self)
		},
		Done:    desktop.Page{Title: "Rust Box was uninstalled", Text: "The program's settings are still here, in case you want to delete them:\n" + home, Main: "Close"},
		Failed:  "It couldn't be uninstalled completely",
		Leaving: true,
	}.Run()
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
