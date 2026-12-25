//go:build !windows

package main

import (
	"fmt"
	"os"

	"rust-box/internal/app"
	"rust-box/internal/desktop"
)

func tell(err error) { fmt.Fprintln(os.Stderr, err) }

func features(bool) app.Desktop {
	return app.Desktop{Open: desktop.Open, FreeSpace: desktop.FreeSpace}
}

func install(f flags) (done bool, err error) {
	if f.uninstall {
		return true, fmt.Errorf("there is nothing to uninstall on this system: just delete the program file")
	}
	return false, nil
}

func wait(a *app.App, _ bool) { <-a.Done() }
