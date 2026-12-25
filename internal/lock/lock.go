// Package lock keeps two processes from using the same data at once.
package lock

import (
	"errors"
	"os"
)

// ErrHeld means another process holds the lock.
var ErrHeld = errors.New("another program is already using this data")

// Acquire takes an exclusive lock on path. The system releases it on its own if
// the process dies.
func Acquire(path string) (release func(), err error) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	if err := lockFile(f); err != nil {
		_ = f.Close()
		return nil, err
	}
	return func() { _ = f.Close() }, nil
}
