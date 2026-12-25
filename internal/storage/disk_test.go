package storage

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"rust-box/internal/testutil"
)

func sum(s string) string { h := sha256.Sum256([]byte(s)); return hex.EncodeToString(h[:]) }

func TestDisk(t *testing.T) {
	dir, ctx := testutil.Dir(t), context.Background()
	d, err := NewDisk(dir)
	if err != nil {
		t.Fatal(err)
	}
	for range 2 { // idempotent
		if n, err := d.Put(ctx, sum("hello"), strings.NewReader("hello")); err != nil || n != 5 {
			t.Fatalf("Put: %d %v", n, err)
		}
	}
	rc, err := d.Open(ctx, sum("hello"))
	if err != nil {
		t.Fatal(err)
	}
	got, _ := io.ReadAll(rc)
	rc.Close()
	if string(got) != "hello" {
		t.Fatalf("content %q", got)
	}

	if _, err := d.Put(ctx, sum("another"), strings.NewReader("corrupt")); !errors.Is(err, ErrHashMismatch) {
		t.Fatalf("expected ErrHashMismatch, got %v", err)
	}
	if _, err := d.Open(ctx, sum("another")); !errors.Is(err, ErrNotFound) {
		t.Fatalf("should not have been published: %v", err)
	}
	if _, err := d.Open(ctx, "../../secret"); err == nil {
		t.Fatal("accepted a hash that is a path")
	}
	left, _ := os.ReadDir(filepath.Join(dir, "tmp"))
	if len(left) != 0 {
		t.Fatalf("temporary files left: %v", left)
	}

	if n, ok, err := d.Has(ctx, sum("hello")); !ok || n != 5 || err != nil {
		t.Fatalf("Has: %d %v %v", n, ok, err)
	}
	for range 2 {
		if err := d.Delete(ctx, sum("hello")); err != nil {
			t.Fatal(err)
		}
	}
	if _, ok, _ := d.Has(ctx, sum("hello")); ok {
		t.Fatal("it wasn't removed")
	}
}
