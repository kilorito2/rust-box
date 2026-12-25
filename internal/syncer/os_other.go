//go:build !windows

package syncer

import (
	"errors"
	"io/fs"
	"syscall"
)

// isNotDir recognizes "a/b" when "a" is a file.
func isNotDir(err error) bool { return errors.Is(err, syscall.ENOTDIR) }

func inUse(error) bool { return false }

func diskFull(err error) bool {
	return errors.Is(err, syscall.ENOSPC) || errors.Is(err, syscall.EDQUOT)
}

func hide(string) {} // the leading dot already hides it

func systemLink(fs.DirEntry) bool { return false }
