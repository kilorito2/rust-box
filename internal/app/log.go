package app

import (
	"os"
	"path/filepath"
	"runtime/debug"
	"sync"
)

const maxLog = 5 << 20

const logsDir = "logs" // inside Home

// LogFile writes the log to Home/logs and splits it at 5 MB: it never takes more
// than two files.
type LogFile struct {
	mu   sync.Mutex
	path string
	f    *os.File
	size int64
}

// OpenLog opens this device's log.
func OpenLog(home string) (*LogFile, error) {
	dir := filepath.Join(home, logsDir)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	// A fatal Go error is written separately: with no console it would be lost.
	if f, err := os.OpenFile(filepath.Join(dir, "crashes.log"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600); err == nil {
		_ = debug.SetCrashOutput(f, debug.CrashOptions{})
		_ = f.Close()
	}
	l := &LogFile{path: filepath.Join(dir, "rust-box.log")}
	return l, l.open()
}

func (l *LogFile) open() error {
	f, err := os.OpenFile(l.path, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	st, err := f.Stat()
	if err != nil {
		_ = f.Close()
		return err
	}
	l.f, l.size = f, st.Size()
	return nil
}

func (l *LogFile) Write(b []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.size > maxLog {
		_ = l.f.Close()
		_ = os.Rename(l.path, l.path+".previous") // if it can't, it goes on in the same one
		if err := l.open(); err != nil {
			return 0, err
		}
	}
	n, err := l.f.Write(b)
	l.size += int64(n)
	return n, err
}
