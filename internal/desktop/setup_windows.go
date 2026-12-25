package desktop

import (
	"image"
	"image/color"
	"math"
	"runtime"
	"sync"
	"sync/atomic"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"

	"rust-box/internal/logo"
)

// Page is what the setup window says at each step.
type Page struct {
	Title, Text string
	Option      string // text of the checkbox, which starts checked; without it, there is none
	Main, Other string // buttons; Other may be empty
}

// Setup is the program's own window to install, update, uninstall and report a
// problem. The logo tells how it's going: the cloud comes out of the box as the work
// advances, or goes into it when uninstalling.
type Setup struct {
	Version string
	Ask     Page
	Busy    Page                                            // only its title and text
	Work    func(option bool, progress func(float64)) error // nil: there is only something to read
	Done    Page
	Failed  string // title if Work fails; the text is the error
	Leaving bool   // uninstalling
	Bad     bool   // reports a problem
}

// Run shows the window until the person closes it. The answer is Yes if they pressed
// the last page's main button, No if they pressed Ask's other button and Cancel if they
// closed the window. done tells whether the work finished well.
func (s Setup) Run() (a Answer, done bool) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	setupMu.Lock()
	defer setupMu.Unlock()
	if highContrast() { // Windows' own dialogs already respect those colors
		return s.plain()
	}
	w := &setupWindow{Setup: s, look: logo.Rust, checked: true}
	if s.Leaving || s.Bad {
		w.level = 1
	}
	if s.Bad {
		w.look = logo.Look{Cloud: logo.RGB(0xf4f4f4), Left: logo.RGB(0xf04438), Right: logo.RGB(0xb42318)}
	}
	if !w.open() {
		return s.plain()
	}
	w.loop()
	return w.answer, w.done
}

// plain does the same with Windows' message boxes.
func (s Setup) plain() (a Answer, done bool) {
	text, style := s.Ask.Title+"\n\n"+s.Ask.Text, uint32(windows.MB_OKCANCEL|windows.MB_ICONQUESTION)
	switch {
	case s.Work == nil && s.Bad:
		style = windows.MB_OK | windows.MB_ICONERROR
	case s.Work == nil:
		style = windows.MB_OK | windows.MB_ICONINFORMATION
	case s.Ask.Other != "":
		text += "\n\nYes: " + s.Ask.Main + "\nNo: " + s.Ask.Other
		style = windows.MB_YESNOCANCEL | windows.MB_ICONQUESTION
	}
	switch box(displayName, text, style) {
	case 7: // IDNO
		return No, false
	case 2: // IDCANCEL
		return Cancel, false
	}
	if s.Work == nil {
		return Yes, false
	}
	if err := s.Work(true, func(float64) {}); err != nil {
		box(displayName, s.Failed+"\n\n"+sentence(err), windows.MB_OK|windows.MB_ICONERROR)
		return Cancel, false
	}
	box(displayName, s.Done.Title+"\n\n"+s.Done.Text, windows.MB_OK|windows.MB_ICONINFORMATION)
	return Yes, true
}

// sentence writes an error the way people read it.
func sentence(err error) string {
	r := []rune(err.Error())
	if len(r) == 0 {
		return ""
	}
	return string(append([]rune{toUpper(r[0])}, r[1:]...)) + "."
}

func toUpper(r rune) rune {
	if r >= 'a' && r <= 'z' {
		return r - 32
	}
	return r
}

type stage int

const (
	asking stage = iota
	busy
	finished
	failed
)

// Control identifiers. 1 and 2 are the ones Windows uses for Enter and Escape.
const (
	idMain   = 1
	idClose  = 2
	idOther  = 3
	idOption = 4
)

// Sizes, at 96 dots per inch.
const (
	setupWidth, setupHeight = 680, 400
	paneWidth               = 248 // the dark side with the logo
	logoSize                = 190
	margin                  = 38
	buttonHeight            = 40
)

type setupWindow struct {
	Setup
	hwnd                                             uintptr
	title, text, option, mainButton, other, closeBtn uintptr
	titleFont, textFont, boldFont                    uintptr
	pageBrush                                        uintptr
	c                                                palette
	dpi                                              int
	frame                                            bool // Windows doesn't draw the border: we do

	stage   stage
	answer  Answer
	done    bool
	closed  bool
	checked bool
	keys    bool // the keyboard was used: the focus is shown

	look     logo.Look
	level    float64 // how far out the cloud is: from 0, inside the box, to 1
	dipped   bool    // it already went in to start coming out with the work
	last     time.Time
	started  time.Time
	still    bool // the person asked Windows for no animations
	progress atomic.Uint64
	result   chan error
	outcome  *error
}

type palette struct{ page, field, line, edge, ink, soft, main, onMain, focus color.NRGBA }

func systemPalette() palette {
	k, err := registry.OpenKey(registry.CURRENT_USER, `Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`, registry.QUERY_VALUE)
	if err == nil {
		defer k.Close()
		if v, _, err := k.GetIntegerValue("AppsUseLightTheme"); err == nil && v == 0 {
			return darkPalette
		}
	}
	return lightPalette
}

// The same colors as the panel.
var (
	darkPalette = palette{page: logo.RGB(0x161616), field: logo.RGB(0x1c1c1c), line: logo.RGB(0x2f2f2f), edge: logo.RGB(0x6f6f6f), ink: logo.RGB(0xf4f4f4),
		soft: logo.RGB(0xa3a3a3), main: logo.RGB(0xf4f4f4), onMain: logo.RGB(0x141414), focus: logo.RGB(0x8ab8ff)}
	lightPalette = palette{page: logo.RGB(0xf8f8f9), field: logo.RGB(0xffffff), line: logo.RGB(0xd9d9de), edge: logo.RGB(0x85858d), ink: logo.RGB(0x18181b),
		soft: logo.RGB(0x5e5e67), main: logo.RGB(0x18181b), onMain: logo.RGB(0xffffff), focus: logo.RGB(0x2563c9)}
)

var (
	gdi32  = windows.NewLazySystemDLL("gdi32.dll")
	dwmapi = windows.NewLazySystemDLL("dwmapi.dll")

	procRegisterClass   = user32.NewProc("RegisterClassExW")
	procDefWindow       = user32.NewProc("DefWindowProcW")
	procGetMessage      = user32.NewProc("GetMessageW")
	procIsDialogMessage = user32.NewProc("IsDialogMessageW")
	procTranslate       = user32.NewProc("TranslateMessage")
	procDispatch        = user32.NewProc("DispatchMessageW")
	procSendMessage     = user32.NewProc("SendMessageW")
	procSetText         = user32.NewProc("SetWindowTextW")
	procShowWindow      = user32.NewProc("ShowWindow")
	procSetPos          = user32.NewProc("SetWindowPos")
	procSetFocus        = user32.NewProc("SetFocus")
	procGetFocus        = user32.NewProc("GetFocus")
	procSetTimer        = user32.NewProc("SetTimer")
	procKillTimer       = user32.NewProc("KillTimer")
	procInvalidate      = user32.NewProc("InvalidateRect")
	procBeginPaint      = user32.NewProc("BeginPaint")
	procEndPaint        = user32.NewProc("EndPaint")
	procDrawText        = user32.NewProc("DrawTextW")
	procGetDC           = user32.NewProc("GetDC")
	procReleaseDC       = user32.NewProc("ReleaseDC")
	procDPI             = user32.NewProc("GetDpiForWindow")
	procParameters      = user32.NewProc("SystemParametersInfoW")
	procLoadCursor      = user32.NewProc("LoadCursorW")
	procLoadIcon        = user32.NewProc("LoadIconW")
	procSetClassLong    = user32.NewProc("SetClassLongPtrW")
	procMonitor         = user32.NewProc("MonitorFromWindow")
	procMonitorInfo     = user32.NewProc("GetMonitorInfoW")
	procGetText         = user32.NewProc("GetWindowTextW")
	procGetLong         = user32.NewProc("GetWindowLongPtrW")
	procClientRect      = user32.NewProc("GetClientRect")

	procCreateFont   = gdi32.NewProc("CreateFontW")
	procCreateBrush  = gdi32.NewProc("CreateSolidBrush")
	procDeleteObject = gdi32.NewProc("DeleteObject")
	procSelect       = gdi32.NewProc("SelectObject")
	procTextFace     = gdi32.NewProc("GetTextFaceW")
	procTextColor    = gdi32.NewProc("SetTextColor")
	procBackColor    = gdi32.NewProc("SetBkColor")
	procBackMode     = gdi32.NewProc("SetBkMode")
	procBlit         = gdi32.NewProc("SetDIBitsToDevice")

	procDwmAttribute = dwmapi.NewProc("DwmSetWindowAttribute")
)

type rect struct{ left, top, right, bottom int32 }

type message struct {
	hwnd           uintptr
	id             uint32
	wParam, lParam uintptr
	time           uint32
	x, y           int32
}

type windowClass struct {
	size, style            uint32
	proc                   uintptr
	classExtra, wndExtra   int32
	instance, icon, cursor uintptr
	background             uintptr
	menu, name             *uint16
	smallIcon              uintptr
}

type paintInfo struct {
	dc       uintptr
	erase    int32
	area     rect
	restore  int32
	update   int32
	reserved [32]byte
}

// buttonDraw is NMCUSTOMDRAW: Windows asks how to draw a button.
type buttonDraw struct {
	from  uintptr
	_     uintptr
	code  int32
	_     [2]uint32 // the stage: everything is drawn in the first one
	dc    uintptr
	area  rect
	_     uintptr
	state uint32
	_     uintptr
}

type bitmapHeader struct {
	size                    uint32
	width, height           int32
	planes, bits            uint16
	compression, imageSize  uint32
	xPerMeter, yPerMeter    int32
	colorsUsed, colorsVital uint32
}

type monitorInfo struct {
	size           uint32
	screen, usable rect
	flags          uint32
}

const (
	wmSetFont      = 0x30
	wmPaint        = 0x0f
	wmClose        = 0x10
	wmEraseBack    = 0x14
	wmHitTest      = 0x84
	wmNotify       = 0x4e
	wmKeyDown      = 0x100
	wmCommand      = 0x111
	wmTimer        = 0x113
	wmColorStatic  = 0x138
	wmDPIChanged   = 0x2e0
	bmGetCheck     = 0xf0
	bmSetCheck     = 0xf1
	bmClick        = 0xf5
	customDraw     = -12
	dtCenterMiddle = 0x1 | 0x4 | 0x20 | 0x800      // centered, on a single line, "&" is just a letter
	dtMiddle       = 0x4 | 0x20 | 0x800            // on a single line
	dtMeasure      = 0x400 | 0x10 | 0x2000 | 0x800 // several lines, breaking long paths
	animationTimer = 1
)

var (
	setupMu     sync.Mutex
	setup       *setupWindow            // the open window; there is only one at a time
	setupHidden bool                    // in tests: outside the screen
	setupThread = func() {}             // in tests: what the program's manifest would do
	setupOpened = func(*setupWindow) {} // and for tests to reach the window
)

var setupClass = sync.OnceValue(func() *uint16 {
	name := windows.StringToUTF16Ptr("RustBoxSetup")
	var module windows.Handle
	_ = windows.GetModuleHandleEx(0, nil, &module)
	cursor, _, _ := procLoadCursor.Call(0, 32512) // arrow
	icon, _, _ := procLoadIcon.Call(uintptr(module), uintptr(unsafe.Pointer(windows.StringToUTF16Ptr("APP"))))
	c := windowClass{proc: windows.NewCallback(func(hwnd, msg, wParam, lParam uintptr) uintptr {
		if w := setup; w != nil && (w.hwnd == hwnd || w.hwnd == 0) {
			if r, ok := w.handle(uint32(msg), wParam, lParam); ok {
				return r
			}
		}
		r, _, _ := procDefWindow.Call(hwnd, msg, wParam, lParam)
		return r
	}), instance: uintptr(module), icon: icon, cursor: cursor, name: name}
	c.size = uint32(unsafe.Sizeof(c))
	_, _, _ = procRegisterClass.Call(uintptr(unsafe.Pointer(&c)))
	return name
})

func highContrast() bool {
	v := struct {
		size, flags uint32
		scheme      *uint16
	}{}
	v.size = uint32(unsafe.Sizeof(v))
	ok, _, _ := procParameters.Call(0x42, uintptr(v.size), uintptr(unsafe.Pointer(&v)), 0)
	return ok != 0 && v.flags&1 != 0
}

func noAnimations() bool {
	on := int32(1)
	ok, _, _ := procParameters.Call(0x1042, 0, uintptr(unsafe.Pointer(&on)), 0)
	return ok != 0 && on == 0
}

func (w *setupWindow) open() bool {
	setupThread()
	setup, w.c, w.still = w, systemPalette(), noAnimations()
	w.result = make(chan error, 1)
	const style, exStyle = 0x80000000 | 0x80000 | 0x20000 | 0x2000000, 0x40000 | 0x10000 // popup, system menu, minimize, clip children; on the taskbar, with controls
	class, title := setupClass(), windows.StringToUTF16Ptr(displayName)
	w.hwnd, _, _ = procCreateWindow.Call(exStyle, uintptr(unsafe.Pointer(class)), uintptr(unsafe.Pointer(title)), style, 0, 0, setupWidth, setupHeight, 0, 0, 0, 0)
	if w.hwnd == 0 {
		setup = nil
		return false
	}
	w.pageBrush, _, _ = procCreateBrush.Call(colorRef(w.c.page))
	const child, visible, tab, group = 0x40000000, 0x10000000, 0x10000, 0x20000
	w.title = w.control("STATIC", child|visible|0x2080, 0) // breaks long words, "&" is just a letter
	w.text = w.control("STATIC", child|visible|0x2080, 0)
	w.option = w.control("BUTTON", child|tab|group|3, idOption)
	w.mainButton = w.control("BUTTON", child|tab|group|1, idMain)
	w.other = w.control("BUTTON", child|tab|group, idOther)
	w.closeBtn = w.control("BUTTON", child|visible|tab|group, idClose)
	setText(w.closeBtn, "Close")
	send(w.option, bmSetCheck, 1, 0)

	// Rounded corners and shadow from Windows 11; before that, a line and the usual one.
	round, line := uint32(2), uint32(colorRef(w.c.line))
	if r, _, _ := procDwmAttribute.Call(w.hwnd, 33, uintptr(unsafe.Pointer(&round)), 4); r != 0 {
		w.frame = true
		const classStyle, dropShadow = -26, 0x20000
		index := classStyle
		_, _, _ = procSetClassLong.Call(w.hwnd, uintptr(index), dropShadow)
	} else {
		_, _, _ = procDwmAttribute.Call(w.hwnd, 34, uintptr(unsafe.Pointer(&line)), 4)
	}
	w.scale()
	w.show(w.Ask)
	w.center()
	_, _, _ = procShowWindow.Call(w.hwnd, windows.SW_SHOWNORMAL)
	if !setupHidden {
		_, _, _ = procSetForeground.Call(w.hwnd)
	}
	_, _, _ = procSetFocus.Call(w.mainButton)
	w.animate()
	setupOpened(w)
	return true
}

func (w *setupWindow) loop() {
	defer func() {
		_, _, _ = procDestroyWindow.Call(w.hwnd)
		setup = nil
		for _, o := range []uintptr{w.titleFont, w.textFont, w.boldFont, w.pageBrush} {
			_, _, _ = procDeleteObject.Call(o)
		}
	}()
	for m := (message{}); !w.closed; {
		if r, _, _ := procGetMessage.Call(uintptr(unsafe.Pointer(&m)), 0, 0, 0); int32(r) <= 0 {
			return
		}
		if m.id == wmKeyDown && m.wParam == windows.VK_TAB && !w.keys {
			w.keys = true
			for _, b := range []uintptr{w.option, w.mainButton, w.other, w.closeBtn} {
				_, _, _ = procInvalidate.Call(b, 0, 0)
			}
		}
		if m.id == wmKeyDown && m.wParam == windows.VK_RETURN {
			if f, _, _ := procGetFocus.Call(); f == w.other || f == w.closeBtn {
				send(f, bmClick, 0, 0)
			} else {
				send(w.mainButton, bmClick, 0, 0)
			}
			continue
		}
		if r, _, _ := procIsDialogMessage.Call(w.hwnd, uintptr(unsafe.Pointer(&m))); r != 0 {
			continue
		}
		_, _, _ = procTranslate.Call(uintptr(unsafe.Pointer(&m)))
		_, _, _ = procDispatch.Call(uintptr(unsafe.Pointer(&m)))
	}
}

func (w *setupWindow) handle(msg uint32, wParam, lParam uintptr) (result uintptr, ok bool) {
	switch msg {
	case wmPaint:
		w.paint()
		return 0, true
	case wmEraseBack:
		return 1, true
	case wmHitTest:
		return 2, true // the window is moved from anywhere in it
	case wmColorStatic:
		ink := w.c.ink
		if lParam == w.text {
			ink = w.c.soft
		}
		_, _, _ = procTextColor.Call(wParam, colorRef(ink))
		_, _, _ = procBackColor.Call(wParam, colorRef(w.c.page))
		return w.pageBrush, true
	case wmNotify:
		d := *(**buttonDraw)(unsafe.Pointer(&lParam))
		if d.code == customDraw && w.hwnd != 0 {
			w.paintButton(d)
			return 4, true // from the first stage on, Windows has nothing left to draw
		}
	case wmTimer:
		w.tick()
		return 0, true
	case wmDPIChanged:
		w.scale()
		w.layout()
		return 0, true
	case wmClose:
		w.press(idClose)
		return 0, true
	case wmCommand:
		if wParam>>16 == 0 { // pressed
			w.press(int(wParam & 0xffff))
		}
		return 0, true
	}
	return 0, false
}

func (w *setupWindow) press(id int) {
	if w.stage == busy {
		return // it takes seconds, and halfway through there is nothing useful to keep
	}
	switch id {
	case idClose:
		w.closed = true
	case idOption:
		w.checked = send(w.option, bmGetCheck, 0, 0) == 1
	case idOther:
		if w.stage == asking {
			w.answer = No
		}
		w.closed = true
	case idMain:
		if w.stage == finished || w.Work == nil {
			w.answer, w.closed = Yes, true
			return
		}
		w.start()
	}
}

func (w *setupWindow) start() {
	w.stage, w.dipped, w.started, w.outcome = busy, false, time.Now(), nil
	w.look = logo.Rust
	w.progress.Store(0)
	w.show(w.Busy)
	go func(option bool) {
		w.result <- w.Work(option, func(p float64) { w.progress.Store(math.Float64bits(p)) })
	}(w.checked)
	w.animate()
}

func (w *setupWindow) animate() {
	w.last = time.Now()
	_, _, _ = procSetTimer.Call(w.hwnd, animationTimer, 15, 0)
}

// tick moves the cloud a little and notices when the work is over.
func (w *setupWindow) tick() {
	now := time.Now()
	step := 1 - math.Exp(-now.Sub(w.last).Seconds()*7)
	w.last = now
	target := 1.0
	if w.stage == busy {
		if w.outcome == nil {
			select {
			case err := <-w.result:
				w.outcome = &err
			default:
			}
		}
		// Even if the copy is instantaneous, it has to be seen happening.
		target = min(math.Float64frombits(w.progress.Load()), now.Sub(w.started).Seconds()/1.5)
		if w.outcome != nil && *w.outcome == nil {
			target = min(1, now.Sub(w.started).Seconds()/1.5)
		}
		if w.Leaving {
			target = 1 - target
		} else if !w.dipped {
			target, w.dipped = 0, w.level < .04
		} else if !w.still { // while the previous version closes, it peeks out
			target = max(target, .16+.1*math.Sin(now.Sub(w.started).Seconds()*4))
		}
	} else if w.Leaving && w.stage == finished {
		target = 0
	}
	before := w.level
	w.level += (target - w.level) * step
	if w.still || math.Abs(target-w.level) < .004 {
		w.level = target
	}
	if w.level != before {
		area := w.logoArea()
		_, _, _ = procInvalidate.Call(w.hwnd, uintptr(unsafe.Pointer(&area)), 0)
	}
	switch {
	case w.outcome != nil && *w.outcome != nil:
		w.stage = failed
		w.look = logo.Look{Cloud: logo.RGB(0xf4f4f4), Left: logo.RGB(0xf04438), Right: logo.RGB(0xb42318)}
		w.show(Page{Title: w.Failed, Text: sentence(*w.outcome), Main: "Try again", Other: "Close"})
		w.outcome = nil
	case w.outcome != nil && w.level == target && (w.level == 1) != w.Leaving:
		w.stage, w.done, w.outcome = finished, true, nil
		w.show(w.Done)
	case w.stage != busy && w.level == target:
		_, _, _ = procKillTimer.Call(w.hwnd, animationTimer)
	}
}

// show changes the page.
func (w *setupWindow) show(p Page) {
	setText(w.title, p.Title)
	setText(w.text, p.Text)
	setText(w.hwnd, displayName+": "+p.Title)
	for _, x := range []struct {
		control uintptr
		text    string
	}{{w.option, p.Option}, {w.mainButton, p.Main}, {w.other, p.Other}} {
		how := uintptr(windows.SW_HIDE)
		if x.text != "" {
			setText(x.control, x.text)
			how = windows.SW_SHOWNA
		}
		_, _, _ = procShowWindow.Call(x.control, how)
	}
	how := uintptr(windows.SW_SHOWNA)
	if w.stage == busy {
		how = windows.SW_HIDE
	}
	_, _, _ = procShowWindow.Call(w.closeBtn, how)
	w.layout()
	if p.Main != "" {
		_, _, _ = procSetFocus.Call(w.mainButton)
	} else {
		_, _, _ = procSetFocus.Call(w.hwnd)
	}
	_, _, _ = procInvalidate.Call(w.hwnd, 0, 0)
}

func (w *setupWindow) px(n int) int { return (n*w.dpi + 48) / 96 }

// scale prepares the fonts for the screen the window is on.
func (w *setupWindow) scale() {
	dpi, _, _ := procDPI.Call(w.hwnd)
	w.dpi = max(int(dpi), 96)
	for _, f := range []struct {
		font         *uintptr
		size, weight int
		face         string
	}{{&w.titleFont, 32, 400, "Segoe UI Variable Display"}, {&w.textFont, 15, 400, "Segoe UI Variable Text"}, {&w.boldFont, 15, 600, "Segoe UI Variable Text"}} {
		_, _, _ = procDeleteObject.Call(*f.font)
		*f.font = w.font(f.size, f.weight, f.face)
	}
	send(w.title, wmSetFont, w.titleFont, 0)
	send(w.text, wmSetFont, w.textFont, 0)
	for _, b := range []uintptr{w.option, w.mainButton, w.other, w.closeBtn} {
		send(b, wmSetFont, w.boldFont, 0)
	}
}

// font creates a font, or the classic one if this Windows doesn't have it.
func (w *setupWindow) font(size, weight int, face string) uintptr {
	create := func(face string) uintptr {
		height, name := -w.px(size), windows.StringToUTF16Ptr(face)
		f, _, _ := procCreateFont.Call(uintptr(height), 0, 0, 0, uintptr(weight), 0, 0, 0, 1, 0, 0, 5, 0, uintptr(unsafe.Pointer(name)))
		return f
	}
	f := create(face)
	dc, _, _ := procGetDC.Call(w.hwnd)
	defer func() { _, _, _ = procReleaseDC.Call(w.hwnd, dc) }()
	old, _, _ := procSelect.Call(dc, f)
	var got [64]uint16
	_, _, _ = procTextFace.Call(dc, uintptr(len(got)), uintptr(unsafe.Pointer(&got[0])))
	_, _, _ = procSelect.Call(dc, old)
	if windows.UTF16ToString(got[:]) != face {
		_, _, _ = procDeleteObject.Call(f)
		f = create("Segoe UI")
	}
	return f
}

// measure returns how much a text takes up, at most width wide.
func (w *setupWindow) measure(text string, font uintptr, width int) (int, int) {
	dc, _, _ := procGetDC.Call(w.hwnd)
	defer func() { _, _, _ = procReleaseDC.Call(w.hwnd, dc) }()
	old, _, _ := procSelect.Call(dc, font)
	r, s := rect{right: int32(width)}, windows.StringToUTF16Ptr(text)
	const all = ^uintptr(0)
	_, _, _ = procDrawText.Call(dc, uintptr(unsafe.Pointer(s)), all, uintptr(unsafe.Pointer(&r)), dtMeasure)
	_, _, _ = procSelect.Call(dc, old)
	return int(r.right), int(r.bottom)
}

// layout places the controls. The window grows if the text doesn't fit.
func (w *setupWindow) layout() {
	x, width := w.px(paneWidth+margin), w.px(setupWidth-paneWidth-2*margin)
	y := w.px(62)
	_, h := w.measure(getText(w.title), w.titleFont, width)
	place(w.title, x, y, width, h)
	y += h + w.px(12)
	_, h = w.measure(getText(w.text), w.textFont, width)
	place(w.text, x, y, width, h)
	y += h + w.px(18)
	place(w.option, x, y, width, w.px(28))
	if visible(w.option) {
		y += w.px(28 + 18)
	}
	height := max(w.px(setupHeight), y+w.px(buttonHeight+margin))
	y = height - w.px(margin+buttonHeight)
	for _, b := range []uintptr{w.mainButton, w.other} {
		if !visible(b) {
			continue
		}
		bw, _ := w.measure(getText(b), w.boldFont, width)
		bw += w.px(40)
		place(b, x, y, bw, w.px(buttonHeight))
		x += bw + w.px(10)
	}
	place(w.closeBtn, w.px(setupWidth-46), w.px(10), w.px(36), w.px(36))
	const noMove, noZ, noActivate = 0x2, 0x4, 0x10
	_, _, _ = procSetPos.Call(w.hwnd, 0, 0, 0, uintptr(w.px(setupWidth)), uintptr(height), noMove|noZ|noActivate)
	_, _, _ = procInvalidate.Call(w.hwnd, 0, 0)
}

func (w *setupWindow) center() {
	x, y := -5000, -5000
	if !setupHidden {
		m, _, _ := procMonitor.Call(w.hwnd, 1) // the main one
		info := monitorInfo{}
		info.size = uint32(unsafe.Sizeof(info))
		_, _, _ = procMonitorInfo.Call(m, uintptr(unsafe.Pointer(&info)))
		u := info.usable
		x = int(u.left+u.right)/2 - w.px(setupWidth)/2
		y = int(u.top+u.bottom)/2 - w.px(setupHeight)/2
	}
	const noSize, noZ, noActivate = 0x1, 0x4, 0x10
	_, _, _ = procSetPos.Call(w.hwnd, 0, uintptr(x), uintptr(y), 0, 0, noSize|noZ|noActivate)
}

func (w *setupWindow) logoArea() rect {
	side, x := w.px(logoSize), w.px((paneWidth-logoSize)/2)
	y := w.px(74)
	return rect{int32(x), int32(y), int32(x + side), int32(y + side)}
}

// pane is the color of the dark side at a given height, like the icon's background.
func (w *setupWindow) pane(y, height int) color.NRGBA {
	v := uint8(0x2b - float64(y)/float64(height)*(0x2b-0x12))
	return color.NRGBA{v, v, v, 255}
}

func (w *setupWindow) paint() {
	var p paintInfo
	dc, _, _ := procBeginPaint.Call(w.hwnd, uintptr(unsafe.Pointer(&p)))
	defer func() { _, _, _ = procEndPaint.Call(w.hwnd, uintptr(unsafe.Pointer(&p))) }()
	_, height := w.size()
	area := w.logoArea()
	side := int(area.right - area.left)
	img := logo.Draw(side, 3, func(x, y float64) color.NRGBA { return logo.Box(x, y, w.look, 32*(1-w.level)) })
	for y := range side {
		back := w.pane(int(area.top)+y, height)
		for x := range side {
			img.SetNRGBA(x, y, over(img.NRGBAAt(x, y), back))
		}
	}
	blit(dc, int(area.left), int(area.top), img)
	if p.area == area {
		return // only the cloud moved
	}

	wide := w.px(paneWidth)
	back := image.NewNRGBA(image.Rect(0, 0, wide, height))
	for y := range height {
		c := w.pane(y, height)
		for x := range wide {
			back.SetNRGBA(x, y, c)
		}
	}
	draw := func(r rect) { // the pane around the logo
		blit(dc, int(r.left), int(r.top), back.SubImage(image.Rect(int(r.left), int(r.top), int(r.right), int(r.bottom))).(*image.NRGBA))
	}
	draw(rect{0, 0, int32(wide), area.top})
	draw(rect{0, area.top, area.left, area.bottom})
	draw(rect{area.right, area.top, int32(wide), area.bottom})
	draw(rect{0, area.bottom, int32(wide), int32(height)})
	name := rect{0, area.bottom + int32(w.px(10)), int32(wide), area.bottom + int32(w.px(34))}
	drawText(dc, displayName, w.boldFont, darkPalette.ink, name, dtCenterMiddle)
	name.top, name.bottom = name.bottom, name.bottom+int32(w.px(22))
	drawText(dc, w.Version, w.textFont, darkPalette.soft, name, dtCenterMiddle)

	fill(dc, rect{int32(wide), 0, int32(w.px(setupWidth)), int32(height)}, w.c.page)
	if w.frame {
		r, b := int32(w.px(setupWidth)), int32(height)
		for _, l := range []rect{{0, 0, r, 1}, {0, b - 1, r, b}, {0, 0, 1, b}, {r - 1, 0, r, b}} {
			fill(dc, l, w.c.edge)
		}
	}
}

func (w *setupWindow) size() (int, int) {
	var r rect
	_, _, _ = procClientRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
	return int(r.right), int(r.bottom)
}

func (w *setupWindow) paintButton(d *buttonDraw) {
	const pressed, hot = 0x1, 0x40
	width, height := int(d.area.right-d.area.left), int(d.area.bottom-d.area.top)
	if width <= 0 || height <= 0 {
		return
	}
	focus, _, _ := procGetFocus.Call()
	ring := w.keys && focus == d.from
	over := d.state&hot != 0
	unit := float64(w.dpi) / 96
	c := canvas{image.NewNRGBA(image.Rect(0, 0, width, height)), w.c.page}
	c.clear()
	switch d.from {
	case w.option:
		side, top := 20*unit, (float64(height)-20*unit)/2
		if send(w.option, bmGetCheck, 0, 0) == 1 {
			c.box(unit, top, side, side, 5*unit, w.c.main, w.c.main, 0)
			c.line(5.5*unit, top+10.5*unit, 9.3*unit, top+14*unit, 2*unit, w.c.onMain)
			c.line(9.3*unit, top+14*unit, 16.3*unit, top+6.5*unit, 2*unit, w.c.onMain)
		} else {
			c.box(unit, top, side, side, 5*unit, w.c.field, w.c.edge, max(1, unit))
		}
		if ring {
			c.outline(0, 0, float64(width), float64(height), 6*unit, w.c.focus, 2*unit)
		}
		blit(d.dc, int(d.area.left), int(d.area.top), c.img)
		r := d.area
		r.left += int32(w.px(32))
		drawText(d.dc, getText(w.option), w.textFont, w.c.ink, r, dtMiddle)
		return
	case w.closeBtn:
		if over {
			c.box(0, 0, float64(width), float64(height), 8*unit, mix(w.c.page, w.c.ink, .1), w.c.page, 0)
		}
		ink := w.c.soft
		if over {
			ink = w.c.ink
		}
		a, b := float64(width)/2-5*unit, float64(width)/2+5*unit
		c.line(a, a, b, b, 1.4*unit, ink)
		c.line(a, b, b, a, 1.4*unit, ink)
		if ring {
			c.outline(0, 0, float64(width), float64(height), 8*unit, w.c.focus, 2*unit)
		}
		blit(d.dc, int(d.area.left), int(d.area.top), c.img)
		return
	}
	face, line, ink := w.c.field, w.c.line, w.c.ink
	if d.from == w.mainButton {
		face, line, ink = w.c.main, w.c.main, w.c.onMain
	}
	switch {
	case d.state&pressed != 0:
		face = mix(face, w.c.soft, .3)
	case over && d.from == w.mainButton:
		face = mix(face, w.c.soft, .14)
	case over:
		line = w.c.edge
	}
	// A gap separates the focus from the button, so it can be seen on any of them.
	inset := 0.0
	if ring {
		inset = 3 * unit
		c.outline(0, 0, float64(width), float64(height), 11*unit, w.c.focus, 2*unit)
	}
	c.box(inset, inset, float64(width)-2*inset, float64(height)-2*inset, 10*unit-inset, face, line, max(1, unit))
	blit(d.dc, int(d.area.left), int(d.area.top), c.img)
	drawText(d.dc, getText(d.from), w.boldFont, ink, d.area, dtCenterMiddle)
}

// canvas draws shapes with smooth edges, which plain GDI can't do.
type canvas struct {
	img  *image.NRGBA
	back color.NRGBA
}

func (c canvas) clear() {
	for i := range c.img.Pix {
		c.img.Pix[i] = [4]uint8{c.back.R, c.back.G, c.back.B, 255}[i%4]
	}
}

// each paints col wherever distance is negative: how far a point is from the shape.
func (c canvas) each(col color.NRGBA, distance func(x, y float64) float64) {
	b := c.img.Bounds()
	for y := range b.Dy() {
		for x := range b.Dx() {
			if a := min(1, max(0, .5-distance(float64(x)+.5, float64(y)+.5))); a > 0 {
				c.img.SetNRGBA(x, y, mix(c.img.NRGBAAt(x, y), col, a))
			}
		}
	}
}

func rounded(px, py, x, y, w, h, r float64) float64 {
	dx, dy := math.Abs(px-x-w/2)-w/2+r, math.Abs(py-y-h/2)-h/2+r
	return math.Hypot(max(dx, 0), max(dy, 0)) + min(max(dx, dy), 0) - r
}

func (c canvas) box(x, y, w, h, r float64, face, line color.NRGBA, border float64) {
	c.each(line, func(px, py float64) float64 { return rounded(px, py, x, y, w, h, r) })
	c.each(face, func(px, py float64) float64 { return rounded(px, py, x, y, w, h, r) + border })
}

func (c canvas) outline(x, y, w, h, r float64, col color.NRGBA, thick float64) {
	c.each(col, func(px, py float64) float64 {
		d := rounded(px, py, x, y, w, h, r)
		return max(d, -d-thick)
	})
}

func (c canvas) line(x1, y1, x2, y2, thick float64, col color.NRGBA) {
	dx, dy := x2-x1, y2-y1
	c.each(col, func(px, py float64) float64 {
		t := min(1, max(0, ((px-x1)*dx+(py-y1)*dy)/(dx*dx+dy*dy)))
		return math.Hypot(px-x1-t*dx, py-y1-t*dy) - thick/2
	})
}

func mix(a, b color.NRGBA, k float64) color.NRGBA {
	m := func(x, y uint8) uint8 { return uint8(float64(x)*(1-k) + float64(y)*k + .5) }
	return color.NRGBA{m(a.R, b.R), m(a.G, b.G), m(a.B, b.B), 255}
}

func over(c, back color.NRGBA) color.NRGBA { return mix(back, c, float64(c.A)/255) }

func colorRef(c color.NRGBA) uintptr { return uintptr(c.R) | uintptr(c.G)<<8 | uintptr(c.B)<<16 }

// blit copies an opaque image to the window.
func blit(dc uintptr, x, y int, img *image.NRGBA) {
	b := img.Bounds()
	w, h := b.Dx(), b.Dy()
	if w <= 0 || h <= 0 {
		return
	}
	bits := make([]byte, 4*w*h) // Windows wants blue first
	for row := range h {
		src, dst := img.Pix[img.PixOffset(b.Min.X, b.Min.Y+row):], bits[4*w*row:4*w*(row+1)]
		for i := 0; i < len(dst); i += 4 {
			dst[i], dst[i+1], dst[i+2] = src[i+2], src[i+1], src[i]
		}
	}
	head := bitmapHeader{width: int32(w), height: int32(-h), planes: 1, bits: 32}
	head.size = uint32(unsafe.Sizeof(head))
	_, _, _ = procBlit.Call(dc, uintptr(x), uintptr(y), uintptr(w), uintptr(h), 0, 0, 0, uintptr(h),
		uintptr(unsafe.Pointer(&bits[0])), uintptr(unsafe.Pointer(&head)), 0)
}

func fill(dc uintptr, r rect, c color.NRGBA) {
	img := image.NewNRGBA(image.Rect(0, 0, int(r.right-r.left), int(r.bottom-r.top)))
	canvas{img, c}.clear()
	blit(dc, int(r.left), int(r.top), img)
}

func drawText(dc uintptr, text string, font uintptr, c color.NRGBA, r rect, how uintptr) {
	old, _, _ := procSelect.Call(dc, font)
	_, _, _ = procTextColor.Call(dc, colorRef(c))
	_, _, _ = procBackMode.Call(dc, 1) // transparent
	const all = ^uintptr(0)
	_, _, _ = procDrawText.Call(dc, uintptr(unsafe.Pointer(windows.StringToUTF16Ptr(text))), all, uintptr(unsafe.Pointer(&r)), how)
	_, _, _ = procSelect.Call(dc, old)
}

func (w *setupWindow) control(class string, style uintptr, id uintptr) uintptr {
	h, _, _ := procCreateWindow.Call(0, uintptr(unsafe.Pointer(windows.StringToUTF16Ptr(class))), 0, style, 0, 0, 0, 0, w.hwnd, id, 0, 0)
	return h
}

func send(hwnd uintptr, msg uint32, wParam, lParam uintptr) uintptr {
	r, _, _ := procSendMessage.Call(hwnd, uintptr(msg), wParam, lParam)
	return r
}

func setText(hwnd uintptr, s string) {
	_, _, _ = procSetText.Call(hwnd, uintptr(unsafe.Pointer(windows.StringToUTF16Ptr(s))))
}

func getText(hwnd uintptr) string {
	var b [2048]uint16
	_, _, _ = procGetText.Call(hwnd, uintptr(unsafe.Pointer(&b[0])), uintptr(len(b)))
	return windows.UTF16ToString(b[:])
}

func place(hwnd uintptr, x, y, w, h int) {
	const noZ, noActivate = 0x4, 0x10
	_, _, _ = procSetPos.Call(hwnd, 0, uintptr(x), uintptr(y), uintptr(w), uintptr(h), noZ|noActivate)
	_, _, _ = procInvalidate.Call(hwnd, 0, 0)
}

// visible tells whether a control was asked to be shown, even if the window isn't yet.
func visible(hwnd uintptr) bool {
	const style, shown = -16, 0x10000000
	index := style
	v, _, _ := procGetLong.Call(hwnd, uintptr(index))
	return v&shown != 0
}
