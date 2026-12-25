package desktop

import (
	"errors"
	"fmt"
	"io/fs"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
)

const (
	runKey  = `Software\Microsoft\Windows\CurrentVersion\Run`
	appName = "RustBox"
)

// Open opens a folder or a web address with the appropriate program.
func Open(target string) error {
	verb, file := windows.StringToUTF16Ptr("open"), windows.StringToUTF16Ptr(target)
	if err := windows.ShellExecute(0, verb, file, nil, nil, windows.SW_SHOWNORMAL); err != nil {
		return fmt.Errorf("couldn't open %s: %w", target, err)
	}
	return nil
}

// FreeSpace returns the free bytes on dir's disk.
func FreeSpace(dir string) (int64, error) {
	p, err := windows.UTF16PtrFromString(dir)
	if err != nil {
		return 0, err
	}
	var free uint64
	err = windows.GetDiskFreeSpaceEx(p, &free, nil, nil)
	return int64(free), err
}

// Ask asks a yes, no or cancel question.
func Ask(title, text string) Answer {
	switch box(title, text, windows.MB_YESNOCANCEL|windows.MB_ICONQUESTION) {
	case 6: // IDYES
		return Yes
	case 7: // IDNO
		return No
	}
	return Cancel
}

// Confirm asks a yes or no question.
func Confirm(title, text string) bool {
	return box(title, text, windows.MB_YESNO|windows.MB_ICONQUESTION) == 6
}

// Tell shows a message; bad marks it as an error.
func Tell(title, text string, bad bool) {
	icon := uint32(windows.MB_ICONINFORMATION)
	if bad {
		icon = windows.MB_ICONERROR
	}
	box(title, text, windows.MB_OK|icon)
}

func box(title, text string, style uint32) int32 {
	t, c := windows.StringToUTF16Ptr(text), windows.StringToUTF16Ptr(title)
	r, _ := windows.MessageBox(0, t, c, style|windows.MB_SETFOREGROUND|windows.MB_TOPMOST)
	return r
}

// Startup manages the automatic start at sign-in.
type Startup struct {
	Root registry.Key // registry.CURRENT_USER, except in tests
	Exe  string
}

func (s Startup) command() string { return `"` + s.Exe + `" -background` }

// Enabled tells whether it's turned on for this executable.
func (s Startup) Enabled() (bool, error) {
	k, err := registry.OpenKey(s.Root, runKey, registry.QUERY_VALUE)
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer k.Close()
	v, _, err := k.GetStringValue(appName)
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	return v == s.command(), err
}

// Set turns the automatic start on or off.
func (s Startup) Set(on bool) error {
	k, _, err := registry.CreateKey(s.Root, runKey, registry.SET_VALUE)
	if err != nil {
		return err
	}
	defer k.Close()
	if on {
		return k.SetStringValue(appName, s.command())
	}
	if err := k.DeleteValue(appName); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	return nil
}
