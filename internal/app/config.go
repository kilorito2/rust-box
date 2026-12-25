// Package app is the whole program: it stores the configuration, runs the server and
// the syncing, and serves the local panel.
package app

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"

	"rust-box/internal/api"
	"rust-box/internal/link"
)

// Role is what this device does.
type Role string

// Possible roles. Empty = not set up yet.
const (
	RoleHost   Role = "host"   // stores everyone's files and also syncs
	RoleMember Role = "member" // syncs with another device
)

// Config is what is kept between runs.
type Config struct {
	Role     Role        `json:"role"`
	Dir      string      `json:"dir"`   // synced folder
	Fresh    bool        `json:"fresh"` // the folder has never been opened yet
	Paused   bool        `json:"paused"`
	KeepDays int         `json:"keepDays"` // how long deletions and versions are kept; 0 = forever
	Link     link.Paired `json:"link"`

	// Only when it stores the files.
	DataDir    string `json:"dataDir,omitempty"`
	Port       int    `json:"port,omitempty"`
	LAN        bool   `json:"lan,omitempty"`        // accepts other devices
	PublicHost string `json:"publicHost,omitempty"` // extra address for the codes
}

func loadConfig(file string) (c Config, err error) {
	b, err := os.ReadFile(file)
	if errors.Is(err, fs.ErrNotExist) {
		return c, nil
	}
	if err != nil {
		return c, err
	}
	if err := json.Unmarshal(b, &c); err != nil {
		return c, fmt.Errorf("the configuration %s is damaged: %w", file, err)
	}
	return c, nil
}

// saveConfig replaces the file in one go: a power cut doesn't leave it half written.
func saveConfig(file string, c Config) error {
	b, err := json.MarshalIndent(c, "", "  ")
	if err != nil {
		return err
	}
	return writeFile(file, b)
}

func writeFile(file string, b []byte) error {
	f, err := os.OpenFile(file+".tmp", os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	_, err = f.Write(b)
	err = errors.Join(err, f.Sync(), f.Close())
	if err != nil {
		return err
	}
	return os.Rename(file+".tmp", file)
}

// DefaultHome is where the configuration is stored.
func DefaultHome() (string, error) {
	base, err := os.UserConfigDir()
	if runtime.GOOS == "windows" {
		base, err = os.UserCacheDir() // LocalAppData: the data belongs to this device
	}
	if err != nil {
		return "", err
	}
	return filepath.Join(base, "RustBox"), nil
}

var notName = regexp.MustCompile(`[^\p{L}\p{N}_-]+`)

// DeviceName suggests a name for this device.
func DeviceName() string {
	host, _ := os.Hostname()
	r := []rune(strings.Trim(notName.ReplaceAllString(host, "-"), "-_"))
	if n := strings.TrimRight(string(r[:min(len(r), 40)]), "-"); api.ValidClientName(n) {
		return n
	}
	return "My device"
}

// checkFolder validates a folder chosen by the person and returns it cleaned.
// avoid lists folders that can't contain it or be inside it.
func checkFolder(dir string, avoid ...string) (string, error) {
	dir = strings.Trim(strings.TrimSpace(dir), `"`)
	if dir == "" || !filepath.IsAbs(dir) {
		return "", errors.New(`type the full path of the folder, for example C:\Users\anna\Rust Box`)
	}
	dir = filepath.Clean(dir)
	if filepath.Dir(dir) == dir {
		return "", errors.New("choose a folder, not a whole disk")
	}
	home, _ := os.UserHomeDir()
	for _, sys := range []string{home, os.Getenv("SystemRoot"), os.Getenv("ProgramFiles"), os.Getenv("LOCALAPPDATA"), os.Getenv("APPDATA")} {
		if sys != "" && inside(sys, dir) {
			return "", fmt.Errorf("%s holds files from the system or from other programs: choose or create a smaller folder", dir)
		}
	}
	if win := os.Getenv("SystemRoot"); win != "" && inside(dir, win) {
		return "", fmt.Errorf("%s is a Windows folder: choose another one", dir)
	}
	for _, a := range avoid {
		if a != "" && (inside(a, dir) || inside(dir, a)) {
			return "", fmt.Errorf("%s can't be inside %s, or the other way around", dir, a)
		}
	}
	if st, err := os.Stat(dir); err == nil && !st.IsDir() {
		return "", fmt.Errorf("%s is a file, not a folder", dir)
	}
	return dir, nil
}

// inside tells whether p is dir or is within it.
func inside(p, dir string) bool {
	if runtime.GOOS == "windows" {
		p, dir = strings.ToLower(p), strings.ToLower(dir)
	}
	rel, err := filepath.Rel(dir, p)
	return err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator))
}

func suggestDir() string {
	home, err := os.UserHomeDir()
	if err != nil {
		return ""
	}
	return filepath.Join(home, "Rust Box")
}
