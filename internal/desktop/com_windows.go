package desktop

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sync"
	"syscall"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// Minimal COM calls: the folder picker and the shortcuts.

var (
	ole32              = windows.NewLazySystemDLL("ole32.dll")
	shell32            = windows.NewLazySystemDLL("shell32.dll")
	user32             = windows.NewLazySystemDLL("user32.dll")
	procCreateWindow   = user32.NewProc("CreateWindowExW")
	procMetrics        = user32.NewProc("GetSystemMetrics")
	procDestroyWindow  = user32.NewProc("DestroyWindow")
	procSetForeground  = user32.NewProc("SetForegroundWindow")
	procAttachInput    = user32.NewProc("AttachThreadInput")
	procAllowFront     = user32.NewProc("AllowSetForegroundWindow")
	procCoCreate       = ole32.NewProc("CoCreateInstance")
	procItemFromName   = shell32.NewProc("SHCreateItemFromParsingName")
	clsidFileOpen      = windows.GUID{Data1: 0xDC1C5A9C, Data2: 0xE88A, Data3: 0x4DDE, Data4: [8]byte{0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7}}
	iidFileOpen        = windows.GUID{Data1: 0xD57C7288, Data2: 0xD4AD, Data3: 0x4768, Data4: [8]byte{0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60}}
	iidShellItem       = windows.GUID{Data1: 0x43826D1E, Data2: 0xE718, Data3: 0x42EE, Data4: [8]byte{0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE}}
	clsidShellLink     = windows.GUID{Data1: 0x00021401, Data4: [8]byte{0xC0, 0, 0, 0, 0, 0, 0, 0x46}}
	iidShellLink       = windows.GUID{Data1: 0x000214F9, Data4: [8]byte{0xC0, 0, 0, 0, 0, 0, 0, 0x46}}
	iidPersistFile     = windows.GUID{Data1: 0x0000010B, Data4: [8]byte{0xC0, 0, 0, 0, 0, 0, 0, 0x46}}
	errCanceled        = syscall.Errno(0x800704C7) // HRESULT of ERROR_CANCELLED
	picking            sync.Mutex
	errAlreadyChoosing = errors.New("a window to choose a folder is already open: look for it on the taskbar")
)

// unknown is a pointer to a COM interface: its first field is the method table.
type unknown struct{ vtbl *[64]uintptr }

// call invokes a method. The directive keeps the pointers that arrive as uintptr
// alive and in place, just like in syscall.Proc.Call.
//
//go:uintptrescapes
func (u *unknown) call(method int, args ...uintptr) error {
	r, _, _ := syscall.SyscallN(u.vtbl[method], append([]uintptr{uintptr(unsafe.Pointer(u))}, args...)...)
	if int32(r) < 0 {
		return syscall.Errno(uint32(r))
	}
	return nil
}

func (u *unknown) release() { _, _, _ = syscall.SyscallN(u.vtbl[2], uintptr(unsafe.Pointer(u))) }

// withCOM runs fn on its own thread with COM initialized.
func withCOM(fn func() error) error {
	done := make(chan error, 1)
	go func() {
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		if err := windows.CoInitializeEx(0, windows.COINIT_APARTMENTTHREADED|windows.COINIT_DISABLE_OLE1DDE); err != nil {
			done <- err
			return
		}
		defer windows.CoUninitialize()
		done <- fn()
	}()
	return <-done
}

func create(class, iface *windows.GUID) (*unknown, error) {
	var u *unknown
	const inProcess = 1
	r, _, _ := procCoCreate.Call(uintptr(unsafe.Pointer(class)), 0, inProcess, uintptr(unsafe.Pointer(iface)), uintptr(unsafe.Pointer(&u)))
	if int32(r) < 0 {
		return nil, syscall.Errno(uint32(r))
	}
	return u, nil
}

// frontWindow creates an invisible window that always stays in front. Owning the
// dialog, it keeps it from getting lost behind the browser, without tying it to a
// window of another process.
func frontWindow() uintptr {
	const toolWindow, topmost, popup = 0x80, 0x8, 0x90000000 // popup and visible, zero size
	// The folder dialog opens where its owner is: towards the center of the screen.
	width, _, _ := procMetrics.Call(0)
	height, _, _ := procMetrics.Call(1)
	x, y := width/5, height/6
	class, title := windows.StringToUTF16Ptr("STATIC"), windows.StringToUTF16Ptr("Rust Box")
	h, _, _ := procCreateWindow.Call(toolWindow|topmost, uintptr(unsafe.Pointer(class)), uintptr(unsafe.Pointer(title)), popup, x, y, 0, 0, 0, 0, 0, 0)
	// The foreground belongs to the browser, where the person just clicked the
	// button. Windows only gives it up to whoever shares its input; without this,
	// the administrator prompt is left blinking on the taskbar.
	self, front := windows.GetCurrentThreadId(), uint32(0)
	if w := windows.GetForegroundWindow(); w != 0 {
		front, _ = windows.GetWindowThreadProcessId(w, nil)
	}
	if front != 0 && front != self {
		if ok, _, _ := procAttachInput.Call(uintptr(self), uintptr(front), 1); ok != 0 {
			defer func() { _, _, _ = procAttachInput.Call(uintptr(self), uintptr(front), 0) }()
		}
	}
	_, _, _ = procSetForeground.Call(h)
	return h
}

// OpenFolder opens a folder in front of the browser it was requested from. With a
// plain Open, Explorer stays behind and it looks like nothing happened.
func OpenFolder(dir string) error {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	self := frontWindow()
	defer func() { _, _, _ = procDestroyWindow.Call(self) }()
	const anyProcess = 0xFFFFFFFF
	_, _, _ = procAllowFront.Call(anyProcess)
	if err := Open(dir); err != nil {
		return err
	}
	// The borrowed window only gives way once the other one has shown up.
	for i := 0; i < 20 && uintptr(windows.GetForegroundWindow()) == self; i++ {
		time.Sleep(100 * time.Millisecond)
	}
	return nil
}

// PickFolder shows the Windows dialog to choose a folder. It returns "" if
// canceled.
func PickFolder(_ context.Context, start string) (dir string, err error) {
	if !picking.TryLock() {
		return "", errAlreadyChoosing
	}
	defer picking.Unlock()
	err = withCOM(func() error {
		d, err := create(&clsidFileOpen, &iidFileOpen)
		if err != nil {
			return err
		}
		defer d.release()
		const pickFolders, onlyDisk = 0x20, 0x40
		if err := d.call(9, pickFolders|onlyDisk); err != nil { // SetOptions
			return err
		}
		title := windows.StringToUTF16Ptr("Choose a folder")
		_ = d.call(17, uintptr(unsafe.Pointer(title))) // SetTitle
		for p := start; filepath.IsAbs(p); p = filepath.Dir(p) {
			if st, err := os.Stat(p); err == nil && st.IsDir() {
				var item *unknown
				name := windows.StringToUTF16Ptr(p)
				if r, _, _ := procItemFromName.Call(uintptr(unsafe.Pointer(name)), 0, uintptr(unsafe.Pointer(&iidShellItem)), uintptr(unsafe.Pointer(&item))); int32(r) >= 0 {
					_ = d.call(12, uintptr(unsafe.Pointer(item))) // SetFolder
					item.release()
				}
				break
			}
			if filepath.Dir(p) == p {
				break
			}
		}
		owner := frontWindow()
		defer func() { _, _, _ = procDestroyWindow.Call(owner) }()
		if err := d.call(3, owner); errors.Is(err, errCanceled) { // Show
			return nil
		} else if err != nil {
			return err
		}
		var item *unknown
		if err := d.call(20, uintptr(unsafe.Pointer(&item))); err != nil { // GetResult
			return err
		}
		defer item.release()
		const fileSystemPath = 0x80058000
		var name *uint16
		if err := item.call(5, fileSystemPath, uintptr(unsafe.Pointer(&name))); err != nil { // GetDisplayName
			return err
		}
		dir = windows.UTF16PtrToString(name)
		windows.CoTaskMemFree(unsafe.Pointer(name))
		return nil
	})
	return dir, err
}

// writeShortcut creates a shortcut to target.
func writeShortcut(file, target, description string) error {
	err := withCOM(func() error {
		l, err := create(&clsidShellLink, &iidShellLink)
		if err != nil {
			return err
		}
		defer l.release()
		t, d, w, f := windows.StringToUTF16Ptr(target), windows.StringToUTF16Ptr(description), windows.StringToUTF16Ptr(filepath.Dir(target)), windows.StringToUTF16Ptr(file)
		if err := errors.Join(
			l.call(20, uintptr(unsafe.Pointer(t))),              // SetPath
			l.call(7, uintptr(unsafe.Pointer(d))),               // SetDescription
			l.call(9, uintptr(unsafe.Pointer(w)))); err != nil { // SetWorkingDirectory
			return err
		}
		var p *unknown
		if err := l.call(0, uintptr(unsafe.Pointer(&iidPersistFile)), uintptr(unsafe.Pointer(&p))); err != nil {
			return err
		}
		defer p.release()
		return p.call(6, uintptr(unsafe.Pointer(f)), 1) // Save
	})
	if err != nil {
		return fmt.Errorf("create the shortcut: %w", err)
	}
	return nil
}
