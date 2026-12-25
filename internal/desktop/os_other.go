//go:build !windows

package desktop

import (
	"os/exec"
	"syscall"
)

// Open opens a folder or a web address with the appropriate program.
func Open(target string) error {
	cmd := exec.Command("xdg-open", target)
	if err := cmd.Start(); err != nil {
		return err
	}
	go func() { _ = cmd.Wait() }()
	return nil
}

// FreeSpace returns the free bytes on dir's disk.
func FreeSpace(dir string) (int64, error) {
	var st syscall.Statfs_t
	err := syscall.Statfs(dir, &st)
	return int64(st.Bavail) * int64(st.Bsize), err
}
