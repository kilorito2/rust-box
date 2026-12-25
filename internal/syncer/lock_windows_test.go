package syncer

import (
	"syscall"
	"testing"
)

// lockExclusive opens the file without sharing it, as some programs do.
func lockExclusive(t *testing.T, path string) (unlock func()) {
	t.Helper()
	p, err := syscall.UTF16PtrFromString(path)
	if err != nil {
		t.Fatal(err)
	}
	h, err := syscall.CreateFile(p, syscall.GENERIC_READ, 0, nil, syscall.OPEN_EXISTING, 0, 0)
	if err != nil {
		t.Fatal(err)
	}
	return func() { _ = syscall.CloseHandle(h) }
}
