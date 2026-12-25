package desktop

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"

	"rust-box/internal/testutil"
)

// privateRegistry opens a test registry stored in a file: tests don't touch the
// user's.
func privateRegistry(t *testing.T, dir string) registry.Key {
	t.Helper()
	var k windows.Handle
	file := windows.StringToUTF16Ptr(filepath.Join(dir, "registry.dat"))
	r, _, _ := windows.NewLazySystemDLL("advapi32.dll").NewProc("RegLoadAppKeyW").Call(
		uintptr(unsafe.Pointer(file)), uintptr(unsafe.Pointer(&k)), windows.KEY_ALL_ACCESS, 0, 0)
	if r != 0 {
		t.Fatalf("test registry: %v", windows.Errno(r))
	}
	t.Cleanup(func() { _ = registry.Key(k).Close() })
	return registry.Key(k)
}

func TestInstallUpdateUninstall(t *testing.T) {
	dir := testutil.Dir(t)
	in := Installer{Dir: filepath.Join(dir, "Programs", "RustBox"), Shortcut: filepath.Join(dir, "Rust Box.lnk"), Root: privateRegistry(t, dir), Temp: dir, Version: "1.0"}
	exe := filepath.Join(dir, "download.exe")
	write := func(s string) {
		t.Helper()
		if err := os.WriteFile(exe, []byte(s), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	check := func(wantInstalled, wantSame bool) {
		t.Helper()
		if installed, same, err := in.Compare(exe); err != nil || installed != wantInstalled || same != wantSame {
			t.Fatalf("installed=%v same=%v %v", installed, same, err)
		}
	}
	autostart := func(want bool) {
		t.Helper()
		if on, err := in.Startup().Enabled(); err != nil || on != want {
			t.Fatalf("automatic start: %v %v", on, err)
		}
	}
	write("one")
	check(false, false)
	autostart(false)
	if err := in.Install(exe, true); err != nil {
		t.Fatal(err)
	}
	check(true, true)
	autostart(true)
	if st, err := os.Stat(in.Shortcut); err != nil || st.Size() == 0 {
		t.Fatalf("shortcut: %v", err)
	}
	k, err := registry.OpenKey(in.Root, uninstallKey, registry.QUERY_VALUE)
	if err != nil {
		t.Fatal(err)
	}
	if v, _, _ := k.GetStringValue("UninstallString"); v != `"`+in.Exe()+`" -uninstall` {
		t.Fatalf("uninstaller: %q", v)
	}
	k.Close()

	// Updating respects that the automatic start was turned off.
	if err := in.Startup().Set(false); err != nil {
		t.Fatal(err)
	}
	write("two")
	check(true, false)
	if err := in.Install(exe, true); err != nil {
		t.Fatal(err)
	}
	check(true, true)
	autostart(false)

	mine := filepath.Join(in.Dir, "something of theirs.txt")
	if err := os.WriteFile(mine, nil, 0o644); err != nil {
		t.Fatal(err)
	}
	if err := in.Uninstall(exe); err != nil {
		t.Fatal(err)
	}
	check(false, false)
	if _, err := os.Stat(in.Shortcut); err == nil {
		t.Fatal("the shortcut was left behind")
	}
	if _, err := os.Stat(mine); err != nil {
		t.Fatal("deleted a file that wasn't its own")
	}
	if err := in.Uninstall(exe); err != nil {
		t.Fatalf("uninstall twice: %v", err)
	}
}

func TestFreeSpace(t *testing.T) {
	if n, err := FreeSpace(testutil.Dir(t)); err != nil || n <= 0 {
		t.Fatalf("%d %v", n, err)
	}
}

// TestHold tests nothing: it's the open program used by the next test.
func TestHold(t *testing.T) {
	if os.Getenv("RUSTBOX_OPEN") == "" {
		t.Skip("only as a helper process")
	}
	time.Sleep(6 * time.Second)
}

// The final message keeps the program open for as long as the person takes to close
// it: the folder has to go away anyway, and what was left in the temporary one is
// deleted by the next installation.
func TestUninstallWhileOpen(t *testing.T) {
	dir := testutil.Dir(t)
	in := Installer{Dir: filepath.Join(dir, "With spaces and ñ", "RustBox"), Shortcut: filepath.Join(dir, "Rust Box.lnk"), Root: privateRegistry(t, dir), Temp: dir}
	exe := filepath.Join(dir, "download.exe")
	if err := os.WriteFile(exe, []byte("x"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := in.Install(exe, true); err != nil {
		t.Fatal(err)
	}
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(self)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(in.Exe(), data, 0o755); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(in.Exe(), "-test.run=^TestHold$")
	cmd.Env = append(os.Environ(), "RUSTBOX_OPEN=1")
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	time.Sleep(500 * time.Millisecond)
	if err := in.Uninstall(in.Exe()); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(in.Dir); !os.IsNotExist(err) {
		t.Error("the program folder wasn't deleted")
	}
	left := func(want int) {
		t.Helper()
		if l, _ := filepath.Glob(in.leftover("*")); len(l) != want {
			t.Fatalf("leftovers: %v", l)
		}
	}
	left(1)
	if err := in.Install(exe, true); err != nil { // with the previous one still open
		t.Fatal(err)
	}
	left(1)
	_ = cmd.Wait()
	if err := in.Install(exe, true); err != nil {
		t.Fatal(err)
	}
	left(0)

	// With the temporary folder on another disk it can't be moved there.
	in.Temp = filepath.Join(dir, "does not exist")
	if err := in.Uninstall(in.Exe()); err != nil {
		t.Fatal(err)
	}
	if ok, _, err := in.Compare(exe); ok || err != nil {
		t.Fatalf("still installed: %v", err)
	}
}
