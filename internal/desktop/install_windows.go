package desktop

import (
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
)

const (
	uninstallKey = `Software\Microsoft\Windows\CurrentVersion\Uninstall\` + appName
	displayName  = "Rust Box"
	exeName      = "RustBox.exe"
)

// Installer copies the program to the user's programs folder and registers it in
// Windows. It doesn't need administrator rights.
type Installer struct {
	Dir      string       // %LOCALAPPDATA%\Programs\RustBox
	Shortcut string       // Start menu shortcut
	Root     registry.Key // registry.CURRENT_USER, except in tests
	Temp     string       // temporary folder, where the program ends up when it uninstalls itself
	Version  string
	Progress func(float64) // how much of the program was copied, from 0 to 1; may be nil
}

// NewInstaller uses the user's normal folders.
func NewInstaller(version string) (Installer, error) {
	programs, err1 := windows.KnownFolderPath(windows.FOLDERID_UserProgramFiles, windows.KF_FLAG_DONT_VERIFY)
	menu, err2 := windows.KnownFolderPath(windows.FOLDERID_Programs, 0)
	return Installer{Dir: filepath.Join(programs, appName), Shortcut: filepath.Join(menu, displayName+".lnk"),
		Root: registry.CURRENT_USER, Temp: os.TempDir(), Version: version}, errors.Join(err1, err2)
}

// Exe is the path of the installed program.
func (i Installer) Exe() string { return filepath.Join(i.Dir, exeName) }

// Startup is the automatic start of the installed program.
func (i Installer) Startup() Startup { return Startup{Root: i.Root, Exe: i.Exe()} }

// Compare tells whether a program is installed and whether it's identical to exe.
func (i Installer) Compare(exe string) (installed, same bool, err error) {
	if _, err := os.Stat(i.Exe()); errors.Is(err, fs.ErrNotExist) {
		return false, false, nil
	}
	a, err1 := fileHash(i.Exe())
	b, err2 := fileHash(exe)
	return true, a == b, errors.Join(err1, err2)
}

func fileHash(p string) (sum [sha256.Size]byte, err error) {
	f, err := os.Open(p)
	if err != nil {
		return sum, err
	}
	defer f.Close()
	h := sha256.New()
	_, err = io.Copy(h, f)
	return [sha256.Size]byte(h.Sum(nil)), err
}

// Install installs exe, or updates the one there is. The installed program has to
// be closed. autostart only counts the first time: when updating, it respects what
// the person chose.
func (i Installer) Install(exe string, autostart bool) error {
	installed, _, err := i.Compare(exe)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(i.Dir, 0o755); err != nil {
		return err
	}
	i.removeLeftovers()
	if err := i.replace(exe); err != nil {
		return fmt.Errorf("copy the program: %w", err)
	}
	if err := writeShortcut(i.Shortcut, i.Exe(), "Your files, the same on all your devices"); err != nil {
		return err
	}
	if !installed && autostart {
		if err := i.Startup().Set(true); err != nil {
			return fmt.Errorf("turn on the automatic start: %w", err)
		}
	}
	return i.register()
}

// replace swaps the executable without ever leaving one half written.
func (i Installer) replace(exe string) error {
	src, err := os.Open(exe)
	if err != nil {
		return err
	}
	defer src.Close()
	next := i.Exe() + ".new"
	dst, err := os.Create(next)
	if err != nil {
		return err
	}
	_, err = io.Copy(io.MultiWriter(dst, i.meter(src)), src)
	if err = errors.Join(err, dst.Sync(), dst.Close()); err != nil {
		_ = os.Remove(next)
		return err
	}
	// The previous program may take a moment to release its file.
	for n := 0; ; n++ {
		if err = os.Rename(next, i.Exe()); err == nil || n == 50 {
			if err != nil {
				_ = os.Remove(next)
			}
			return err
		}
		time.Sleep(100 * time.Millisecond)
	}
}

// meter reports how much of src was written to it.
func (i Installer) meter(src *os.File) io.Writer {
	st, err := src.Stat()
	if i.Progress == nil || err != nil || st.Size() == 0 {
		return io.Discard
	}
	return &meter{total: st.Size(), report: i.Progress}
}

type meter struct {
	done, total int64
	report      func(float64)
}

func (m *meter) Write(b []byte) (int, error) {
	m.done += int64(len(b))
	m.report(float64(m.done) / float64(m.total))
	return len(b), nil
}

// register adds the program to "Installed apps".
func (i Installer) register() error {
	k, _, err := registry.CreateKey(i.Root, uninstallKey, registry.SET_VALUE)
	if err != nil {
		return err
	}
	defer k.Close()
	size := uint32(0)
	if st, err := os.Stat(i.Exe()); err == nil {
		size = uint32(st.Size() / 1024)
	}
	return errors.Join(
		k.SetStringValue("DisplayName", displayName),
		k.SetStringValue("DisplayVersion", i.Version),
		k.SetStringValue("Publisher", displayName),
		k.SetStringValue("DisplayIcon", i.Exe()),
		k.SetStringValue("InstallLocation", i.Dir),
		k.SetStringValue("UninstallString", `"`+i.Exe()+`" -uninstall`),
		k.SetDWordValue("EstimatedSize", size),
		k.SetDWordValue("NoModify", 1),
		k.SetDWordValue("NoRepair", 1))
}

// Uninstall removes the program. It doesn't touch the synced files or the
// configuration. If the installed program itself runs it, its file moves to the
// temporary folder.
func (i Installer) Uninstall(self string) error {
	err := i.Startup().Set(false)
	if e := registry.DeleteKey(i.Root, uninstallKey); e != nil && !errors.Is(e, fs.ErrNotExist) {
		err = errors.Join(err, e)
	}
	if e := os.Remove(i.Shortcut); e != nil && !errors.Is(e, fs.ErrNotExist) {
		err = errors.Join(err, e)
	}
	if !strings.EqualFold(self, i.Exe()) {
		if e := os.Remove(i.Exe()); e != nil && !errors.Is(e, fs.ErrNotExist) {
			err = errors.Join(err, e)
		}
		_ = os.Remove(i.Dir) // only if it ended up empty
		return err
	}
	// An executable can't be deleted while it runs, but it can be moved: the folder
	// goes away right now, and reinstalling immediately is safe. No other process is
	// left behind deleting it later, because that is what viruses do.
	i.removeLeftovers()
	if e := os.Rename(i.Exe(), i.leftover(strconv.Itoa(os.Getpid()))); e != nil {
		// The temporary folder may be on another disk.
		if e := os.Rename(i.Exe(), i.Exe()+".old"); e != nil {
			return errors.Join(err, e)
		}
	}
	_ = os.Remove(i.Dir) // only if it ended up empty
	return err
}

func (i Installer) leftover(id string) string {
	return filepath.Join(i.Temp, appName+"-uninstalled-"+id+".exe")
}

// removeLeftovers deletes what earlier uninstalls left behind. Anything still in
// use waits for the next time.
func (i Installer) removeLeftovers() {
	old, _ := filepath.Glob(i.leftover("*"))
	for _, p := range append(old, i.Exe()+".old") {
		_ = os.Remove(p)
	}
}
