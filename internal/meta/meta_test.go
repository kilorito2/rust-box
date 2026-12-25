package meta

import (
	"context"
	"database/sql"
	"errors"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/testutil"
)

var (
	ctx  = context.Background()
	hA   = strings.Repeat("a", 64)
	hB   = strings.Repeat("b", 64)
	hC   = strings.Repeat("c", 64)
	want = func(t *testing.T, err, target error) {
		t.Helper()
		if !errors.Is(err, target) {
			t.Fatalf("got %v, want %v", err, target)
		}
	}
)

func w(path string, base int64, sha, client string) Write {
	return Write{Path: path, Base: base, SHA256: sha, Size: 1, Client: client}
}

func dir(path string, base int64) Write {
	return Write{Path: path, Base: base, IsDir: true, Client: "pc"}
}

func paths(l []api.Entry) string {
	var out []string
	for _, e := range l {
		out = append(out, e.Path)
	}
	return strings.Join(out, " ")
}

func open(t *testing.T, dir string) *Store {
	t.Helper()
	s, err := Open(ctx, filepath.Join(dir, "with spaces and %20#.db"))
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestVersionsAndHistory(t *testing.T) {
	dir := testutil.Dir(t)
	s := open(t, dir)
	e, err := s.Put(ctx, w("Docs/A.txt", 0, hA, "pc1"))
	want(t, err, nil)
	if e.Version != 1 {
		t.Fatalf("version %d", e.Version)
	}
	again, err := s.Put(ctx, w("Docs/A.txt", 0, hA, "pc1")) // retry
	want(t, err, nil)
	if again.Seq != e.Seq {
		t.Fatal("the retry created another version")
	}
	_, err = s.Put(ctx, w("docs/a.TXT", 0, hB, "pc2")) // same path on Windows
	want(t, err, ErrVersionConflict)
	want(t, s.CheckPut(ctx, w("docs/a.txt", 0, hB, "pc2")), ErrVersionConflict)
	_, err = s.Put(ctx, w("Docs/A.txt", 1, hB, "pc2"))
	want(t, err, nil)
	_, err = s.Delete(ctx, "Docs/A.txt", 1, "pc1")
	want(t, err, ErrVersionConflict)
	d, err := s.Delete(ctx, "Docs/A.txt", 2, "pc1")
	want(t, err, nil)
	d2, err := s.Delete(ctx, "Docs/A.txt", 2, "pc1")
	want(t, err, nil)
	if !d.Deleted || d2.Seq != d.Seq {
		t.Fatal("deleting twice wasn't idempotent")
	}
	_, err = s.Delete(ctx, "nothing", 0, "pc1")
	want(t, err, ErrNotFound)
	id := s.ID()
	s.Close()

	s = open(t, dir) // restart
	defer s.Close()
	if s.ID() != id {
		t.Fatal("the identity changed")
	}
	old, err := s.GetVersion(ctx, "Docs/A.txt", 1)
	want(t, err, nil)
	if old.SHA256 != hA {
		t.Fatal("version 1 was lost")
	}
	e, err = s.Put(ctx, w("Docs/A.txt", 3, hC, "pc1")) // recreate over the tombstone
	want(t, err, nil)
	if e.Version != 4 {
		t.Fatalf("version %d", e.Version)
	}
}

func TestPathCollision(t *testing.T) {
	s := open(t, testutil.Dir(t))
	defer s.Close()
	_, err := s.Put(ctx, w("x", 0, hA, "a"))
	want(t, err, nil)
	_, err = s.Put(ctx, w("X/y/z", 0, hB, "a"))
	want(t, err, ErrPathCollision)
	_, err = s.Put(ctx, w("xx/z", 0, hB, "a"))
	want(t, err, nil)
	_, err = s.Put(ctx, w("XX", 1, hB, "a"))
	want(t, err, ErrPathCollision)
	_, err = s.Delete(ctx, "x", 1, "a")
	want(t, err, nil)
	_, err = s.Put(ctx, w("x/y", 0, hB, "a"))
	want(t, err, nil)
}

func TestChangesPaging(t *testing.T) {
	s := open(t, testutil.Dir(t))
	defer s.Close()
	for _, p := range []string{"a", "b", "c"} {
		_, err := s.Put(ctx, w(p, 0, hA, "pc"))
		want(t, err, nil)
	}
	_, err := s.Delete(ctx, "a", 1, "pc")
	want(t, err, nil)
	var got []string
	since := int64(0)
	for {
		c, err := s.Changes(ctx, since, 2)
		want(t, err, nil)
		for _, e := range c.Changes {
			got = append(got, e.Path)
			since = e.Seq
		}
		if !c.HasMore {
			break
		}
	}
	if strings.Join(got, "") != "bca" {
		t.Fatalf("changes: %v", got)
	}
}

func TestFolders(t *testing.T) {
	s := open(t, testutil.Dir(t))
	defer s.Close()
	put := func(x Write) api.Entry {
		t.Helper()
		e, err := s.Put(ctx, x)
		want(t, err, nil)
		return e
	}
	put(dir("Émpty", 0))
	put(w("Año/photos/1.jpg", 0, hA, "pc"))
	put(w("Año/readme.txt", 0, hB, "pc"))
	put(w("róot.txt", 0, hC, "pc"))
	for folder, wantList := range map[string]string{"": "Año Émpty róot.txt", "año": "Año/photos Año/readme.txt", "Año/photos": "Año/photos/1.jpg", "Émpty": "", "nothing": ""} {
		l, err := s.Children(ctx, folder, 10)
		want(t, err, nil)
		if paths(l.Files) != wantList {
			t.Fatalf("%q: %q", folder, paths(l.Files))
		}
	}
	l, err := s.Search(ctx, "PHOTOS", 1)
	want(t, err, nil)
	if paths(l.Files) != "Año/photos" || !l.More {
		t.Fatalf("search: %+v", l)
	}
	_, err = s.Delete(ctx, "Año", 1, "pc")
	want(t, err, ErrPathCollision) // it has things inside
	_, err = s.Delete(ctx, "Émpty", 1, "pc")
	want(t, err, nil)
	put(w("Émpty/x", 0, hA, "pc")) // the folder exists again
	d, err := s.Get(ctx, "Émpty")
	want(t, err, nil)
	if d.Deleted || d.Version != 3 {
		t.Fatalf("folder: %+v", d)
	}
	e := put(w("RÓOT.txt", 1, hC, "pc")) // same content, different name
	if e.Version != 2 || e.Path != "RÓOT.txt" {
		t.Fatalf("case change: %+v", e)
	}
}

func TestRetention(t *testing.T) {
	s := open(t, testutil.Dir(t))
	defer s.Close()
	clock := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	s.now = func() time.Time { return clock }
	put := func(x Write) {
		t.Helper()
		_, err := s.Put(ctx, x)
		want(t, err, nil)
	}
	garbage := func(wantList ...string) {
		t.Helper()
		all, err := s.Garbage(ctx, "", 10)
		want(t, err, nil)
		var got []string
		for _, sha := range all {
			if used, err := s.InUse(ctx, sha); err != nil {
				t.Fatal(err)
			} else if !used {
				got = append(got, sha)
			}
		}
		if strings.Join(got, " ") != strings.Join(wantList, " ") {
			t.Fatalf("left %v, expected %v", got, wantList)
		}
	}
	put(w("a", 0, hA, "pc"))
	put(w("b", 0, hB, "pc"))
	clock = clock.AddDate(0, 0, 10)
	put(w("a", 1, hC, "pc")) // replaces hA on day 10
	_, err := s.Delete(ctx, "b", 1, "pc")
	want(t, err, nil)

	_, err = s.PurgeOlder(ctx, clock) // day 10 hasn't expired yet
	want(t, err, nil)
	garbage()
	if l, _ := s.Trash(ctx, 10); paths(l.Files) != "b" {
		t.Fatalf("trash: %v", l)
	}
	_, err = s.PurgeOlder(ctx, clock.Add(time.Hour))
	want(t, err, nil)
	garbage(hA, hB)
	if l, _ := s.Trash(ctx, 10); len(l.Files) != 0 {
		t.Fatalf("trash: %v", l)
	}
	if e, err := s.Get(ctx, "a"); err != nil || e.SHA256 != hC {
		t.Fatal("a live file was touched")
	}
	if c, _ := s.Changes(ctx, 0, 10); paths(c.Changes) != "a b" {
		t.Fatalf("the tombstone was lost: %v", c)
	}
	_, err = s.GetVersion(ctx, "b", 2)
	want(t, err, ErrNotFound)
	put(w("b", 2, hB, "pc")) // the content is used again before the cleanup
	garbage(hA)
	want(t, s.Collected(ctx, hA), nil)
	garbage()
}

func TestEmptyTrash(t *testing.T) {
	s := open(t, testutil.Dir(t))
	defer s.Close()
	for _, x := range []Write{w("a", 0, hA, "pc"), w("b", 0, hB, "pc"), w("alive", 0, hC, "pc"), w("alive", 1, hA, "pc")} {
		_, err := s.Put(ctx, x)
		want(t, err, nil)
	}
	for _, p := range []string{"a", "b"} {
		_, err := s.Delete(ctx, p, 1, "pc")
		want(t, err, nil)
	}
	if l, _ := s.Trash(ctx, 10); paths(l.Files) != "b" { // the content of "a" is still in "alive"
		t.Fatalf("trash: %v", paths(l.Files))
	}
	_, err := s.EmptyTrash(ctx, "alive")
	want(t, err, nil)
	if v, _ := s.Versions(ctx, "alive", 10); len(v) != 2 {
		t.Fatal("the history of a live file was deleted")
	}
	_, err = s.EmptyTrash(ctx, "b")
	want(t, err, nil)
	if used, _ := s.InUse(ctx, hB); used {
		t.Fatal("b still takes up space")
	}
	_, err = s.EmptyTrash(ctx, "")
	want(t, err, nil)
	if used, _ := s.InUse(ctx, hA); !used {
		t.Fatal("content used by another file was marked")
	}
}

func TestDevices(t *testing.T) {
	s := open(t, testutil.Dir(t))
	defer s.Close()
	clock := time.Now()
	s.now = func() time.Time { return clock }
	want(t, s.AddInvite(ctx, "secret", time.Hour), nil)
	_, _, err := s.Redeem(ctx, "other", "pc1")
	want(t, err, ErrBadInvite)
	d, tok, err := s.Redeem(ctx, "secret", "Laptop")
	want(t, err, nil)
	_, _, err = s.Redeem(ctx, "secret", "pc2")
	want(t, err, ErrBadInvite) // single use
	want(t, s.AddInvite(ctx, "old", time.Hour), nil)
	clock = clock.Add(2 * time.Hour)
	_, _, err = s.Redeem(ctx, "old", "pc2")
	want(t, err, ErrBadInvite)

	d2, tok2, err := s.AddDevice(ctx, "LAPTOP")
	want(t, err, nil)
	if d2.Name != "LAPTOP 2" || tok == tok2 {
		t.Fatalf("second device: %+v", d2)
	}
	got, err := s.Authenticate(ctx, tok)
	want(t, err, nil)
	if got.ID != d.ID {
		t.Fatal("key of another device")
	}
	want(t, s.RemoveDevice(ctx, d.ID), nil)
	_, err = s.Authenticate(ctx, tok)
	want(t, err, ErrNotFound)
	want(t, s.RemoveDevice(ctx, d.ID), ErrNotFound)
	if l, _ := s.Devices(ctx); len(l) != 1 {
		t.Fatalf("devices: %v", l)
	}
	_, _, err = s.AddDevice(ctx, "../x")
	if err == nil {
		t.Fatal("accepted an invalid name")
	}
}

// TestUpgrade opens a database created with the schema of the first version.
func TestUpgrade(t *testing.T) {
	d := testutil.Dir(t)
	db, err := sql.Open("sqlite", filepath.Join(d, "with spaces and old.db"))
	want(t, err, nil)
	_, err = db.Exec(migrations[0] + `
		INSERT INTO settings VALUES ('server_id', 'ORIGINAL');
		INSERT INTO versions VALUES (1, 'a.txt', 'A.txt', 5, '` + hA + `', 1, 0, 'pc1', 1000);
		INSERT INTO files VALUES ('a.txt', 1, 0);`)
	want(t, err, nil)
	db.Close()
	s, err := Open(ctx, filepath.Join(d, "with spaces and old.db"))
	want(t, err, nil)
	e, err := s.Get(ctx, "a.txt")
	want(t, err, nil)
	if s.ID() != "ORIGINAL" || e.Path != "A.txt" || e.IsDir || e.Size != 5 {
		t.Fatalf("%s %+v", s.ID(), e)
	}
	_, err = s.db.Exec(`PRAGMA user_version=99`)
	want(t, err, nil)
	s.Close()
	_, err = Open(ctx, filepath.Join(d, "with spaces and old.db"))
	want(t, err, ErrNewerDatabase)
}
