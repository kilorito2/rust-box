//go:build !windows

package syncer

import "testing"

func lockExclusive(*testing.T, string) func() { return func() {} }
