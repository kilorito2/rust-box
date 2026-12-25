package desktop

import (
	"errors"
	"image"
	"image/color"
	"image/png"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// shown is the last window that opened. The test runs on another thread, so it only
// touches what doesn't change afterwards.
var shown atomic.Pointer[setupWindow]

// asProgram gives the test what the program gets from its manifest: today's controls
// and the real size of the screen.
func asProgram(t *testing.T) {
	t.Helper()
	kernel := windows.NewLazySystemDLL("kernel32.dll")
	system, err := windows.GetSystemDirectory()
	if err != nil {
		t.Fatal(err)
	}
	c := struct {
		size, flags            uint32
		source                 *uint16
		architecture, language uint16
		folder                 *uint16
		resource               uintptr
		application            *uint16
		module                 uintptr
	}{flags: 0x4 | 0x8, source: windows.StringToUTF16Ptr("shell32.dll"), folder: windows.StringToUTF16Ptr(system), resource: 124}
	c.size = uint32(unsafe.Sizeof(c))
	context, _, err := kernel.NewProc("CreateActCtxW").Call(uintptr(unsafe.Pointer(&c)))
	if context == ^uintptr(0) {
		t.Fatal(err)
	}
	setupHidden = true
	setupThread = func() {
		var cookie uintptr
		_, _, _ = kernel.NewProc("ActivateActCtx").Call(context, uintptr(unsafe.Pointer(&cookie)))
		perMonitor := -4
		_, _, _ = user32.NewProc("SetThreadDpiAwarenessContext").Call(uintptr(perMonitor))
	}
	setupOpened = shown.Store
	t.Cleanup(func() { setupHidden, setupThread, setupOpened = false, func() {}, func(*setupWindow) {} })
}

// photo saves what a window looks like in the folder RUSTBOX_PHOTOS points to.
func photo(t *testing.T, name string) {
	t.Helper()
	dir := os.Getenv("RUSTBOX_PHOTOS")
	if dir == "" {
		return
	}
	time.Sleep(1500 * time.Millisecond) // Windows takes a moment to compose a new window
	w := shown.Load()
	width, height := w.size()
	screen, _, _ := procGetDC.Call(0)
	dc, _, _ := gdi32.NewProc("CreateCompatibleDC").Call(screen)
	bitmap, _, _ := gdi32.NewProc("CreateCompatibleBitmap").Call(screen, uintptr(width), uintptr(height))
	_, _, _ = procSelect.Call(dc, bitmap)
	_, _, _ = user32.NewProc("PrintWindow").Call(w.hwnd, dc, 2)
	head := bitmapHeader{width: int32(width), height: int32(-height), planes: 1, bits: 32}
	head.size = uint32(unsafe.Sizeof(head))
	bits := make([]byte, 4*width*height)
	_, _, _ = gdi32.NewProc("GetDIBits").Call(dc, bitmap, 0, uintptr(height), uintptr(unsafe.Pointer(&bits[0])), uintptr(unsafe.Pointer(&head)), 0)
	img := image.NewNRGBA(image.Rect(0, 0, width, height))
	for i := 0; i < len(bits); i += 4 {
		img.SetNRGBA(i/4%width, i/4/width, color.NRGBA{bits[i+2], bits[i+1], bits[i], 255})
	}
	f, err := os.Create(filepath.Join(dir, name+".png"))
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	if err := png.Encode(f, img); err != nil {
		t.Fatal(err)
	}
}

// until waits for the window's title to be the one for a page.
func until(t *testing.T, title string) {
	t.Helper()
	for range 400 {
		if w := shown.Load(); w != nil && getText(w.title) == title {
			time.Sleep(60 * time.Millisecond)
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Errorf("the page %q didn't appear", title)
}

func key(hwnd uintptr, k uintptr) {
	_, _, _ = user32.NewProc("PostMessageW").Call(hwnd, wmKeyDown, k, 0)
}

type ending struct {
	answer Answer
	done   bool
}

func open(s Setup) chan ending {
	c := make(chan ending, 1)
	go func() {
		a, done := s.Run()
		c <- ending{a, done}
	}()
	return c
}

func ends(t *testing.T, c chan ending, want ending) {
	t.Helper()
	select {
	case got := <-c:
		if got != want {
			t.Errorf("ended with %+v, expected %+v", got, want)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("the window didn't close")
	}
}

func TestSetupWindow(t *testing.T) {
	asProgram(t)
	if highContrast() {
		t.Skip("in high contrast there is no window of our own")
	}
	var option atomic.Bool
	fail := atomic.Bool{}
	s := Setup{
		Version: "0.9.0",
		Ask: Page{Title: "Install Rust Box", Text: "One folder, identical on all your computers. It goes in the Start menu, and you can uninstall it whenever you want.",
			Option: "Open it when the computer starts", Main: "Install", Other: "Use without installing"},
		Busy: Page{Title: "Installing", Text: "This takes a few seconds."},
		Work: func(o bool, progress func(float64)) error {
			option.Store(o)
			progress(.5)
			if fail.Load() {
				return errors.New(`copy the program: open C:\Users\Someone\AppData\Local\Programs\RustBox\RustBox.exe.new: there isn't enough space on the disk`)
			}
			progress(1)
			return nil
		},
		Done:   Page{Title: "Rust Box is ready", Text: "Next, choose the folder you want on all your computers.", Main: "Open Rust Box"},
		Failed: "It couldn't be installed",
	}

	c := open(s)
	until(t, "Install Rust Box")
	photo(t, "ask")
	send(shown.Load().option, bmClick, 0, 0)
	key(shown.Load().hwnd, windows.VK_RETURN)
	until(t, "Installing")
	key(shown.Load().hwnd, windows.VK_ESCAPE) // halfway through it can't be closed
	until(t, "Rust Box is ready")
	photo(t, "done")
	key(shown.Load().hwnd, windows.VK_RETURN)
	ends(t, c, ending{Yes, true})
	if option.Load() {
		t.Error("ignored the unchecked option")
	}

	fail.Store(true)
	c = open(s)
	until(t, "Install Rust Box")
	send(shown.Load().mainButton, bmClick, 0, 0)
	until(t, "It couldn't be installed")
	photo(t, "failed")
	fail.Store(false)
	send(shown.Load().mainButton, bmClick, 0, 0)
	until(t, "Rust Box is ready")
	send(shown.Load().closeBtn, bmClick, 0, 0)
	ends(t, c, ending{Cancel, true})
	if !option.Load() {
		t.Error("the option doesn't start checked")
	}

	c = open(s)
	until(t, "Install Rust Box")
	send(shown.Load().other, bmClick, 0, 0)
	ends(t, c, ending{No, false})

	c = open(s)
	until(t, "Install Rust Box")
	key(shown.Load().hwnd, windows.VK_ESCAPE)
	ends(t, c, ending{Cancel, false})

	s.Leaving, s.Ask.Title, s.Done.Title = true, "Uninstall Rust Box", "Rust Box was uninstalled"
	c = open(s)
	until(t, "Uninstall Rust Box")
	send(shown.Load().mainButton, bmClick, 0, 0)
	until(t, "Rust Box was uninstalled")
	photo(t, "uninstalled")
	send(shown.Load().mainButton, bmClick, 0, 0)
	ends(t, c, ending{Yes, true})

	c = open(Setup{Version: "0.9.0", Ask: Page{Title: "Rust Box couldn't open", Text: sentence(errors.New("the configuration is damaged")), Main: "Close"}, Bad: true})
	until(t, "Rust Box couldn't open")
	photo(t, "problem")
	key(shown.Load().hwnd, windows.VK_RETURN)
	ends(t, c, ending{Yes, false})
}
