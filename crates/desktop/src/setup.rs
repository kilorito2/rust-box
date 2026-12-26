use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use anyhow::anyhow;
use rustbox_logo::{Look, PROBLEM, RUST, Rgba, rgb};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER,
    DT_EDITCONTROL, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, GetDC, GetMonitorInfoW, GetTextFaceW, HBRUSH, HDC,
    HFONT, InvalidateRect, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkColor,
    SetTextColor,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{CDIS_HOT, CDIS_SELECTED, CDRF_SKIPDEFAULT, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_RETURN, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_DROPSHADOW, CreateWindowExW, DestroyWindow, DispatchMessageW,
    GCL_STYLE, GWL_STYLE, GetClientRect, GetMessageW, GetWindowLongPtrW, GetWindowTextW, HMENU, HTCAPTION, IDC_ARROW, IDCANCEL, IDNO, IsDialogMessageW,
    KillTimer, LoadCursorW, LoadIconW, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_OKCANCEL, MB_YESNOCANCEL, MSG, PostMessageW,
    RegisterClassExW, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SW_HIDE, SW_SHOWNA, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetClassLongPtrW, SetForegroundWindow, SetTimer, SetWindowPos,
    SetWindowTextW, ShowWindow, SystemParametersInfoW, TranslateMessage, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND,
    WM_KEYDOWN, WM_NCHITTEST, WM_NOTIFY, WM_NULL, WM_PAINT, WM_SETFONT, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_CONTROLPARENT,
    WS_GROUP, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{HSTRING, PCWSTR, w};
use windows_registry::CURRENT_USER;

use crate::DISPLAY_NAME;
use crate::canvas::{Canvas, Round, color_ref, draw_text, fill, mix};
use crate::os::{message_box, sentence};
use crate::window::{Handler, attach, module, procedure};

/// The reply to a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Cancel,
    Yes,
    No,
}

/// What the setup window says at each step.
#[derive(Clone, Default)]
pub struct Page {
    pub title: String,
    pub text: String,
    /// Text of the checkbox, which starts checked; without it, there is none.
    pub option: String,
    pub main: String,
    /// The other button; it may be empty.
    pub other: String,
}

/// Receives whether the option was checked and what to call with the progress, from 0
/// to 1. It runs on its own thread.
pub type Work = Arc<dyn Fn(bool, &dyn Fn(f64)) -> anyhow::Result<()> + Send + Sync>;

/// The program's own window to install, update, uninstall and report a problem. The
/// logo tells how it's going: the cloud comes out of the box as the work advances, or
/// goes into it when uninstalling.
#[derive(Default)]
pub struct Setup {
    pub version: String,
    pub ask: Page,
    /// Only its title and text.
    pub busy: Page,
    /// `None`: there is only something to read.
    pub work: Option<Work>,
    pub done: Page,
    /// Title if the work fails; the text is the error.
    pub failed: String,
    /// Uninstalling.
    pub leaving: bool,
    /// Reports a problem.
    pub bad: bool,
    /// The person already said yes somewhere else: it starts by itself, and closes if it
    /// goes well.
    pub now: bool,
}

type Opened = Box<dyn Fn(&Window) + Send>;

/// What tests change.
#[derive(Default)]
struct Hooks {
    /// Outside the screen.
    hidden: bool,
    /// What the program's manifest would do.
    prepare: Option<Box<dyn Fn() + Send>>,
    /// Lets them reach the window.
    opened: Option<Opened>,
}

impl Setup {
    /// Shows the window until the person closes it. The answer is `Yes` if they pressed
    /// the last page's main button, `No` if they pressed the question's other button and
    /// `Cancel` if they closed the window. The second value tells whether the work
    /// finished well.
    pub fn run(self) -> (Answer, bool) {
        self.run_with(&Hooks::default())
    }

    fn run_with(self, hooks: &Hooks) -> (Answer, bool) {
        if high_contrast() {
            return self.plain(); // Windows' own dialogs already respect those colors
        }
        if let Some(prepare) = &hooks.prepare {
            prepare();
        }
        let Some(window) = Window::create(&self, hooks.hidden) else {
            return self.plain();
        };
        // SAFETY: from here on `window` stays in place, and dropping it detaches it first.
        unsafe { attach(window.hwnd, Some(&window)) };
        window.open();
        if let Some(opened) = &hooks.opened {
            opened(&window);
        }
        window.run();
        (window.answer.get(), window.done.get())
    }

    /// Does the same with Windows' message boxes.
    fn plain(&self) -> (Answer, bool) {
        let mut text = format!("{}\n\n{}", self.ask.title, self.ask.text);
        if let Some(work) = self.work.as_ref().filter(|_| self.now) {
            return self.work_plainly(work);
        }
        let style = match &self.work {
            None if self.bad => MB_OK | MB_ICONERROR,
            None => MB_OK | MB_ICONINFORMATION,
            Some(_) if !self.ask.other.is_empty() => {
                text += &format!("\n\nYes: {}\nNo: {}", self.ask.main, self.ask.other);
                MB_YESNOCANCEL | MB_ICONQUESTION
            }
            Some(_) => MB_OKCANCEL | MB_ICONQUESTION,
        };
        match message_box(DISPLAY_NAME, &text, style) {
            IDNO => return (Answer::No, false),
            IDCANCEL => return (Answer::Cancel, false),
            _ => {}
        }
        self.work.as_ref().map_or((Answer::Yes, false), |work| self.work_plainly(work))
    }

    fn work_plainly(&self, work: &Work) -> (Answer, bool) {
        if let Err(e) = work(true, &|_| {}) {
            message_box(DISPLAY_NAME, &format!("{}\n\n{}", self.failed, sentence(&e)), MB_OK | MB_ICONERROR);
            return (Answer::Cancel, false);
        }
        if self.now {
            return (Answer::Cancel, true);
        }
        message_box(DISPLAY_NAME, &format!("{}\n\n{}", self.done.title, self.done.text), MB_OK | MB_ICONINFORMATION);
        (Answer::Yes, true)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Asking,
    Busy,
    Finished,
    Failed,
}

// Control identifiers. 1 and 2 are the ones Windows uses for Enter and Escape.
const ID_MAIN: usize = 1;
const ID_CLOSE: usize = 2;
const ID_OTHER: usize = 3;
const ID_OPTION: usize = 4;

// Sizes, at 96 dots per inch.
const WIDTH: i32 = 680;
const HEIGHT: i32 = 400;
/// The dark side with the logo.
const PANE_WIDTH: i32 = 248;
const LOGO_SIZE: i32 = 190;
const MARGIN: i32 = 38;
const BUTTON_HEIGHT: i32 = 40;

const ANIMATION_TIMER: usize = 1;
/// Centered, on a single line, "&" is just a letter.
const CENTERED: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
const ONE_LINE: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
/// Several lines, breaking long paths.
const MEASURE: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_CALCRECT.0 | DT_WORDBREAK.0 | DT_EDITCONTROL.0 | DT_NOPREFIX.0);

struct Palette {
    page: Rgba,
    field: Rgba,
    line: Rgba,
    edge: Rgba,
    ink: Rgba,
    soft: Rgba,
    main: Rgba,
    on_main: Rgba,
    focus: Rgba,
}

// The same colors as the panel.
const DARK: Palette = Palette {
    page: rgb(0x161616),
    field: rgb(0x1c1c1c),
    line: rgb(0x2f2f2f),
    edge: rgb(0x6f6f6f),
    ink: rgb(0xf4f4f4),
    soft: rgb(0xa3a3a3),
    main: rgb(0xf4f4f4),
    on_main: rgb(0x141414),
    focus: rgb(0x8ab8ff),
};
const LIGHT: Palette = Palette {
    page: rgb(0xf8f8f9),
    field: rgb(0xffffff),
    line: rgb(0xd9d9de),
    edge: rgb(0x85858d),
    ink: rgb(0x18181b),
    soft: rgb(0x5e5e67),
    main: rgb(0x18181b),
    on_main: rgb(0xffffff),
    focus: rgb(0x2563c9),
};

fn system_palette() -> &'static Palette {
    let light = CURRENT_USER.open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").and_then(|k| k.get_u32("AppsUseLightTheme"));
    if light.is_ok_and(|v| v == 0) { &DARK } else { &LIGHT }
}

fn system_parameter<T>(which: SYSTEM_PARAMETERS_INFO_ACTION, size: u32, value: &mut T) -> bool {
    // SAFETY: the callers pass the type that goes with `which`, and it outlives the call.
    unsafe { SystemParametersInfoW(which, size, Some(std::ptr::from_mut(value).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok()
}

fn high_contrast() -> bool {
    let size = size_of::<HIGHCONTRASTW>() as u32;
    let mut v = HIGHCONTRASTW { cbSize: size, ..Default::default() };
    system_parameter(SPI_GETHIGHCONTRAST, size, &mut v) && v.dwFlags.contains(HCF_HIGHCONTRASTON)
}

fn no_animations() -> bool {
    let mut on = 1i32;
    system_parameter(SPI_GETCLIENTAREAANIMATION, 0, &mut on) && on == 0
}

#[derive(Clone, Copy, Default)]
struct Fonts {
    title: HFONT,
    text: HFONT,
    bold: HFONT,
}

struct Window<'a> {
    setup: &'a Setup,
    hidden: bool,
    hwnd: HWND,
    title: HWND,
    text: HWND,
    option: HWND,
    main: HWND,
    other: HWND,
    close: HWND,
    colors: &'static Palette,
    page_brush: HBRUSH,
    /// Windows doesn't draw the border: we do.
    frame: bool,
    /// The person asked Windows for no animations.
    still: bool,
    fonts: Cell<Fonts>,
    dpi: Cell<i32>,

    stage: Cell<Stage>,
    answer: Cell<Answer>,
    done: Cell<bool>,
    closed: Cell<bool>,
    checked: Cell<bool>,
    /// The keyboard was used: the focus is shown.
    keys: Cell<bool>,

    look: Cell<Look>,
    /// How far out the cloud is: from 0, inside the box, to 1.
    level: Cell<f64>,
    /// It already went in to start coming out with the work.
    dipped: Cell<bool>,
    last: Cell<Instant>,
    started: Cell<Instant>,
    /// The bits of an `f64`.
    progress: Arc<AtomicU64>,
    job: RefCell<Option<JoinHandle<anyhow::Result<()>>>>,
    outcome: RefCell<Option<anyhow::Result<()>>>,
}

impl Handler for Window<'_> {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_NCHITTEST => return Some(LRESULT(HTCAPTION as isize)), // the window is moved from anywhere in it
            WM_CTLCOLORSTATIC => {
                let ink = if lparam.0 == self.text.0 as isize { self.colors.soft } else { self.colors.ink };
                let dc = HDC(wparam.0 as _);
                // SAFETY: Windows gives the control's device context in this message.
                unsafe {
                    SetTextColor(dc, color_ref(ink));
                    SetBkColor(dc, color_ref(self.colors.page));
                }
                return Some(LRESULT(self.page_brush.0 as isize));
            }
            WM_NOTIFY => {
                // SAFETY: this message always brings an NMHDR, which starts an NMCUSTOMDRAW
                // if its code is NM_CUSTOMDRAW and it comes from a button.
                let draw = unsafe {
                    let head = &*(lparam.0 as *const NMHDR);
                    if head.code != NM_CUSTOMDRAW || !self.buttons().contains(&head.hwndFrom) {
                        return None;
                    }
                    &*(lparam.0 as *const NMCUSTOMDRAW)
                };
                self.paint_button(draw);
                return Some(LRESULT(CDRF_SKIPDEFAULT as isize)); // from the first stage on, Windows has nothing left to draw
            }
            WM_TIMER => self.tick(),
            WM_DPICHANGED => {
                self.scale();
                self.layout();
            }
            WM_CLOSE => self.press(ID_CLOSE),
            WM_COMMAND => {
                if wparam.0 >> 16 == 0 {
                    self.press(wparam.0 & 0xffff);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn broke(&self) {
        self.finish();
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        // SAFETY: HWND isn't Send, so this is the thread that created everything here, and
        // nothing uses it afterwards.
        unsafe {
            attach::<Window>(self.hwnd, None);
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteObject(self.page_brush.into());
        }
        self.delete_fonts();
    }
}

impl<'a> Window<'a> {
    /// Creates the window and its controls, still without showing them.
    fn create(setup: &'a Setup, hidden: bool) -> Option<Window<'a>> {
        let colors = system_palette();
        let class = w!("RustBoxSetup");
        let style = WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        // SAFETY: the class's name and procedure last as long as the program. If the class
        // was already registered, that call does nothing.
        let hwnd = unsafe {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure::<Window>),
                hInstance: module().unwrap_or_default(),
                hIcon: LoadIconW(module(), w!("APP")).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            });
            let ex = WS_EX_APPWINDOW | WS_EX_CONTROLPARENT; // on the taskbar, with controls
            CreateWindowExW(ex, class, &HSTRING::from(DISPLAY_NAME), style, 0, 0, WIDTH, HEIGHT, None, None, module(), None).ok()?
        };
        const TEXT: WINDOW_STYLE = WINDOW_STYLE(0x2080); // breaks long words, "&" is just a letter
        let button = |how: i32| WS_TABSTOP | WS_GROUP | WINDOW_STYLE(how as u32);
        let (now, cloud_out) = (Instant::now(), setup.leaving || setup.bad);
        Some(Window {
            setup,
            hidden,
            hwnd,
            title: control(hwnd, w!("STATIC"), WS_VISIBLE | TEXT, 0),
            text: control(hwnd, w!("STATIC"), WS_VISIBLE | TEXT, 0),
            option: control(hwnd, w!("BUTTON"), button(BS_AUTOCHECKBOX), ID_OPTION),
            main: control(hwnd, w!("BUTTON"), button(BS_DEFPUSHBUTTON), ID_MAIN),
            other: control(hwnd, w!("BUTTON"), button(BS_PUSHBUTTON), ID_OTHER),
            close: control(hwnd, w!("BUTTON"), WS_VISIBLE | button(BS_PUSHBUTTON), ID_CLOSE),
            colors,
            // SAFETY: a call without pointers.
            page_brush: unsafe { CreateSolidBrush(color_ref(colors.page)) },
            frame: !round_corners(hwnd, colors.line),
            still: no_animations(),
            fonts: Cell::default(),
            dpi: Cell::new(96),
            stage: Cell::new(Stage::Asking),
            answer: Cell::new(Answer::Cancel),
            done: Cell::new(false),
            closed: Cell::new(false),
            checked: Cell::new(true),
            keys: Cell::new(false),
            look: Cell::new(if setup.bad { PROBLEM } else { RUST }),
            level: Cell::new(if cloud_out { 1.0 } else { 0.0 }),
            dipped: Cell::new(false),
            last: Cell::new(now),
            started: Cell::new(now),
            progress: Arc::default(),
            job: RefCell::default(),
            outcome: RefCell::default(),
        })
    }

    fn buttons(&self) -> [HWND; 4] {
        [self.option, self.main, self.other, self.close]
    }

    /// Shows the first page.
    fn open(&self) {
        set_text(self.close, "Close");
        send(self.option, BM_SETCHECK, 1, 0);
        self.scale();
        self.show(&self.setup.ask);
        self.center();
        // SAFETY: calls on this thread's own windows.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
            if !self.hidden {
                let _ = SetForegroundWindow(self.hwnd);
            }
            let _ = SetFocus(Some(self.main));
        }
        match self.setup.work.clone().filter(|_| self.setup.now) {
            Some(work) => self.start(work),
            None => self.animate(),
        }
    }

    fn run(&self) {
        let mut m = MSG::default();
        // SAFETY: `m` outlives the calls, and the windows belong to this thread.
        while !self.closed.get() && unsafe { GetMessageW(&mut m, None, 0, 0) }.0 > 0 {
            if m.message == WM_KEYDOWN && m.wParam.0 == usize::from(VK_TAB.0) && !self.keys.replace(true) {
                self.buttons().into_iter().for_each(invalidate);
            }
            if m.message == WM_KEYDOWN && m.wParam.0 == usize::from(VK_RETURN.0) {
                // SAFETY: a call without pointers.
                let focus = unsafe { GetFocus() };
                send(if [self.other, self.close].contains(&focus) { focus } else { self.main }, BM_CLICK, 0, 0);
                continue;
            }
            // SAFETY: as above.
            unsafe {
                if !IsDialogMessageW(self.hwnd, &m).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        // The window only closes with the work halfway through if it broke.
        let job = self.job.take();
        if let Some(job) = job {
            self.done.set(matches!(job.join(), Ok(Ok(()))));
        }
    }

    /// Closes the window.
    fn finish(&self) {
        self.closed.set(true);
        // The loop has to wake up to notice.
        // SAFETY: a call without pointers.
        let _ = unsafe { PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    }

    fn press(&self, id: usize) {
        if self.stage.get() == Stage::Busy {
            return; // it takes seconds, and halfway through there is nothing useful to keep
        }
        match id {
            ID_CLOSE => self.finish(),
            ID_OPTION => self.checked.set(self.is_checked()),
            ID_OTHER => {
                if self.stage.get() == Stage::Asking {
                    self.answer.set(Answer::No);
                }
                self.finish();
            }
            ID_MAIN => match &self.setup.work {
                Some(work) if self.stage.get() != Stage::Finished => self.start(work.clone()),
                _ => {
                    self.answer.set(Answer::Yes);
                    self.finish();
                }
            },
            _ => {}
        }
    }

    fn is_checked(&self) -> bool {
        send(self.option, BM_GETCHECK, 0, 0) == 1
    }

    fn start(&self, work: Work) {
        self.stage.set(Stage::Busy);
        self.dipped.set(false);
        self.started.set(Instant::now());
        self.look.set(RUST);
        self.progress.store(0f64.to_bits(), Ordering::Relaxed);
        self.show(&self.setup.busy);
        let (option, progress) = (self.checked.get(), self.progress.clone());
        let job = thread::spawn(move || work(option, &|p| progress.store(p.to_bits(), Ordering::Relaxed)));
        self.job.replace(Some(job));
        self.animate();
    }

    fn animate(&self) {
        self.last.set(Instant::now());
        // SAFETY: the timer sends messages instead of calling a function.
        unsafe { SetTimer(Some(self.hwnd), ANIMATION_TIMER, 15, None) };
    }

    /// Takes note of the end of the work.
    fn collect(&self) {
        let job = self.job.borrow_mut().take_if(|job| job.is_finished());
        if let Some(job) = job {
            let result = job.join().unwrap_or_else(|_| Err(anyhow!("something failed inside the program")));
            self.outcome.replace(Some(result));
        }
    }

    /// Moves the cloud a little and notices when the work is over.
    fn tick(&self) {
        let now = Instant::now();
        let step = 1.0 - (-(now - self.last.replace(now)).as_secs_f64() * 7.0).exp();
        self.collect();
        let failure = match &*self.outcome.borrow() {
            Some(Err(e)) => Some(sentence(e)),
            _ => None,
        };
        let worked = failure.is_none() && self.outcome.borrow().is_some();
        let (busy, leaving) = (self.stage.get() == Stage::Busy, self.setup.leaving);
        let mut target = 1.0;
        if busy {
            // Even if the copy is instantaneous, it has to be seen happening.
            let elapsed = (now - self.started.get()).as_secs_f64();
            let progress = if worked { 1.0 } else { f64::from_bits(self.progress.load(Ordering::Relaxed)) };
            target = progress.min(elapsed / 1.5);
            if leaving {
                target = 1.0 - target;
            } else if !self.dipped.get() {
                target = 0.0;
                self.dipped.set(self.level.get() < 0.04);
            } else if !self.still {
                // While the previous version closes, it peeks out.
                target = target.max(0.16 + 0.1 * (elapsed * 4.0).sin());
            }
        } else if leaving && self.stage.get() == Stage::Finished {
            target = 0.0;
        }
        let before = self.level.get();
        let mut level = before + (target - before) * step;
        if self.still || (target - level).abs() < 0.004 {
            level = target;
        }
        self.level.set(level);
        if level != before {
            // SAFETY: the area outlives the call.
            let _ = unsafe { InvalidateRect(Some(self.hwnd), Some(&self.logo_area()), false) };
        }
        if let Some(text) = failure {
            self.outcome.take();
            self.stage.set(Stage::Failed);
            self.look.set(PROBLEM);
            self.show(&Page { title: self.setup.failed.clone(), text, main: "Try again".into(), other: "Close".into(), ..Page::default() });
        } else if worked && level == target && (level == 1.0) != leaving {
            self.outcome.take();
            self.stage.set(Stage::Finished);
            self.done.set(true);
            self.show(&self.setup.done);
            if self.setup.now {
                self.finish();
            }
        } else if !busy && level == target {
            // SAFETY: a call without pointers.
            let _ = unsafe { KillTimer(Some(self.hwnd), ANIMATION_TIMER) };
        }
    }

    /// Changes the page.
    fn show(&self, page: &Page) {
        set_text(self.title, &page.title);
        set_text(self.text, &page.text);
        set_text(self.hwnd, &format!("{DISPLAY_NAME}: {}", page.title));
        for (button, text) in [(self.option, &page.option), (self.main, &page.main), (self.other, &page.other)] {
            if !text.is_empty() {
                set_text(button, text);
            }
            show_control(button, !text.is_empty());
        }
        show_control(self.close, self.stage.get() != Stage::Busy);
        self.layout();
        // SAFETY: a call on this thread's own windows.
        let _ = unsafe { SetFocus(Some(if page.main.is_empty() { self.hwnd } else { self.main })) };
        invalidate(self.hwnd);
    }

    fn px(&self, n: i32) -> i32 {
        (n * self.dpi.get() + 48) / 96
    }

    /// Prepares the fonts for the screen the window is on.
    fn scale(&self) {
        // SAFETY: a call without pointers.
        self.dpi.set((unsafe { GetDpiForWindow(self.hwnd) } as i32).max(96));
        self.delete_fonts();
        let fonts = Fonts {
            title: self.font(32, 400, "Segoe UI Variable Display"),
            text: self.font(15, 400, "Segoe UI Variable Text"),
            bold: self.font(15, 600, "Segoe UI Variable Text"),
        };
        self.fonts.set(fonts);
        send(self.title, WM_SETFONT, fonts.title.0 as usize, 0);
        send(self.text, WM_SETFONT, fonts.text.0 as usize, 0);
        for b in self.buttons() {
            send(b, WM_SETFONT, fonts.bold.0 as usize, 0);
        }
    }

    fn delete_fonts(&self) {
        let Fonts { title, text, bold } = self.fonts.take();
        for font in [title, text, bold] {
            // SAFETY: nothing draws with them any more; deleting a null one does nothing.
            let _ = unsafe { DeleteObject(font.into()) };
        }
    }

    /// Creates a font, or the classic one if this Windows doesn't have it.
    fn font(&self, size: i32, weight: i32, face: &str) -> HFONT {
        let height = -self.px(size);
        let create = |face: &str| {
            let (out, clip) = (OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS);
            // SAFETY: the name outlives the call.
            unsafe { CreateFontW(height, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, out, clip, CLEARTYPE_QUALITY, 0, &HSTRING::from(face)) }
        };
        let font = create(face);
        let mut got = [0; 64];
        // SAFETY: Windows writes at most the length of `got`.
        let n = self.with_font(font, |dc| unsafe { GetTextFaceW(dc, Some(&mut got)) });
        if String::from_utf16_lossy(&got[..n.clamp(0, 64) as usize]).trim_end_matches('\0') == face {
            return font;
        }
        // SAFETY: nobody uses the font any more.
        let _ = unsafe { DeleteObject(font.into()) };
        create("Segoe UI")
    }

    /// Does something with the window's device context and a font.
    fn with_font<T>(&self, font: HFONT, f: impl FnOnce(HDC) -> T) -> T {
        // SAFETY: everything is left as it was.
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let old = SelectObject(dc, font.into());
            let result = f(dc);
            SelectObject(dc, old);
            ReleaseDC(Some(self.hwnd), dc);
            result
        }
    }

    /// How much a text takes up, at most `width` wide.
    fn measure(&self, text: &str, font: HFONT, width: i32) -> (i32, i32) {
        let mut r = RECT { right: width, ..Default::default() };
        let mut text: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: the text and the area outlive the call, and it only measures.
        self.with_font(font, |dc| unsafe { DrawTextW(dc, &mut text, &mut r, MEASURE) });
        (r.right, r.bottom)
    }

    /// Places the controls. The window grows if the text doesn't fit.
    fn layout(&self) {
        let px = |n| self.px(n);
        let fonts = self.fonts.get();
        let (mut x, width) = (px(PANE_WIDTH + MARGIN), px(WIDTH - PANE_WIDTH - 2 * MARGIN));
        let mut y = px(62);
        for (label, font, gap) in [(self.title, fonts.title, 12), (self.text, fonts.text, 18)] {
            let (_, height) = self.measure(&get_text(label), font, width);
            place(label, x, y, width, height);
            y += height + px(gap);
        }
        place(self.option, x, y, width, px(28));
        if visible(self.option) {
            y += px(28 + 18);
        }
        let height = px(HEIGHT).max(y + px(BUTTON_HEIGHT + MARGIN));
        y = height - px(MARGIN + BUTTON_HEIGHT);
        for b in [self.main, self.other].into_iter().filter(|&b| visible(b)) {
            let w = self.measure(&get_text(b), fonts.bold, width).0 + px(40);
            place(b, x, y, w, px(BUTTON_HEIGHT));
            x += w + px(10);
        }
        place(self.close, px(WIDTH - 46), px(10), px(36), px(36));
        // SAFETY: a call without pointers.
        let _ = unsafe { SetWindowPos(self.hwnd, None, 0, 0, px(WIDTH), height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
        invalidate(self.hwnd);
    }

    fn center(&self) {
        let (mut x, mut y) = (-5000, -5000);
        if !self.hidden {
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            // SAFETY: `info` outlives the call.
            let _ = unsafe { GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTOPRIMARY), &mut info) };
            let usable = info.rcWork;
            x = (usable.left + usable.right) / 2 - self.px(WIDTH) / 2;
            y = (usable.top + usable.bottom) / 2 - self.px(HEIGHT) / 2;
        }
        // SAFETY: a call without pointers.
        let _ = unsafe { SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    fn logo_area(&self) -> RECT {
        let (side, x, y) = (self.px(LOGO_SIZE), self.px((PANE_WIDTH - LOGO_SIZE) / 2), self.px(74));
        RECT { left: x, top: y, right: x + side, bottom: y + side }
    }

    fn paint(&self) {
        let mut p = PAINTSTRUCT::default();
        // SAFETY: `p` outlives both calls, which go in pairs.
        unsafe {
            let dc = BeginPaint(self.hwnd, &mut p);
            self.draw(dc, p.rcPaint);
            let _ = EndPaint(self.hwnd, &p);
        }
    }

    fn draw(&self, dc: HDC, dirty: RECT) {
        let (_, height) = client_size(self.hwnd);
        // The dark side's color at a given height, like the icon's background.
        let pane = |y: i32| rustbox_logo::background(f64::from(y) / f64::from(height));
        let area = self.logo_area();
        let side = (area.right - area.left) as usize;
        let (look, sunk) = (self.look.get(), 32.0 * (1.0 - self.level.get()));
        let image = rustbox_logo::draw(side, 3, |x, y| rustbox_logo::open_box(x, y, &look, sunk));
        let mut logo = Canvas::new(side, side, DARK.page);
        for (i, (to, from)) in logo.pixels.iter_mut().zip(image.as_chunks().0).enumerate() {
            *to = mix(pane(area.top + (i / side) as i32), *from, f64::from(from[3]) / 255.0);
        }
        logo.show(dc, area.left, area.top);
        if dirty == area {
            return; // only the cloud moved
        }

        let wide = self.px(PANE_WIDTH);
        let band = |left: i32, top: i32, right: i32, bottom: i32| {
            let mut c = Canvas::new((right - left).max(0) as usize, (bottom - top).max(0) as usize, DARK.page);
            for (i, row) in c.pixels.chunks_exact_mut(c.width.max(1)).enumerate() {
                row.fill(pane(top + i as i32));
            }
            c.show(dc, left, top);
        };
        // The pane around the logo.
        band(0, 0, wide, area.top);
        band(0, area.top, area.left, area.bottom);
        band(area.right, area.top, wide, area.bottom);
        band(0, area.bottom, wide, height);
        let fonts = self.fonts.get();
        let line = |top, bottom| RECT { left: 0, top: area.bottom + self.px(top), right: wide, bottom: area.bottom + self.px(bottom) };
        let name = line(10, 34);
        draw_text(dc, DISPLAY_NAME, fonts.bold, DARK.ink, name, CENTERED);
        draw_text(dc, &self.setup.version, fonts.text, DARK.soft, RECT { top: name.bottom, bottom: name.bottom + self.px(22), ..name }, CENTERED);

        let right = self.px(WIDTH);
        fill(dc, RECT { left: wide, top: 0, right, bottom: height }, self.colors.page);
        if self.frame {
            for (left, top, right, bottom) in [(0, 0, right, 1), (0, height - 1, right, height), (0, 0, 1, height), (right - 1, 0, right, height)] {
                fill(dc, RECT { left, top, right, bottom }, self.colors.edge);
            }
        }
    }

    fn paint_button(&self, d: &NMCUSTOMDRAW) {
        let (button, area, c) = (d.hdr.hwndFrom, d.rc, self.colors);
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        if width <= 0 || height <= 0 {
            return;
        }
        // SAFETY: a call without pointers.
        let ring = self.keys.get() && unsafe { GetFocus() } == button;
        let (over, pressed) = (d.uItemState.contains(CDIS_HOT), d.uItemState.contains(CDIS_SELECTED));
        let unit = f64::from(self.dpi.get()) / 96.0;
        let mut canvas = Canvas::new(width as usize, height as usize, c.page);
        let (width, height) = (f64::from(width), f64::from(height));
        let whole = |radius| Round { x: 0.0, y: 0.0, width, height, radius };
        let fonts = self.fonts.get();
        if button == self.option {
            let (side, top) = (20.0 * unit, (height - 20.0 * unit) / 2.0);
            let square = Round { x: unit, y: top, width: side, height: side, radius: 5.0 * unit };
            if self.is_checked() {
                let middle = (9.3 * unit, top + 14.0 * unit);
                canvas.rounded(square, c.main, c.main, 0.0);
                canvas.line((5.5 * unit, top + 10.5 * unit), middle, 2.0 * unit, c.on_main);
                canvas.line(middle, (16.3 * unit, top + 6.5 * unit), 2.0 * unit, c.on_main);
            } else {
                canvas.rounded(square, c.field, c.edge, unit.max(1.0));
            }
            if ring {
                canvas.outline(whole(6.0 * unit), c.focus, 2.0 * unit);
            }
            canvas.show(d.hdc, area.left, area.top);
            let label = RECT { left: area.left + self.px(32), ..area };
            draw_text(d.hdc, &get_text(button), fonts.text, c.ink, label, ONE_LINE);
            return;
        }
        if button == self.close {
            if over {
                canvas.rounded(whole(8.0 * unit), mix(c.page, c.ink, 0.1), c.page, 0.0);
            }
            let ink = if over { c.ink } else { c.soft };
            let (a, b) = (width / 2.0 - 5.0 * unit, width / 2.0 + 5.0 * unit);
            canvas.line((a, a), (b, b), 1.4 * unit, ink);
            canvas.line((a, b), (b, a), 1.4 * unit, ink);
            if ring {
                canvas.outline(whole(8.0 * unit), c.focus, 2.0 * unit);
            }
            canvas.show(d.hdc, area.left, area.top);
            return;
        }
        let main = button == self.main;
        let (mut face, mut line, ink) = if main { (c.main, c.main, c.on_main) } else { (c.field, c.line, c.ink) };
        if pressed {
            face = mix(face, c.soft, 0.3);
        } else if over && main {
            face = mix(face, c.soft, 0.14);
        } else if over {
            line = c.edge;
        }
        // A gap separates the focus from the button, so it can be seen on any of them.
        let inset = if ring { 3.0 * unit } else { 0.0 };
        if ring {
            canvas.outline(whole(11.0 * unit), c.focus, 2.0 * unit);
        }
        let shape = Round { x: inset, y: inset, width: width - 2.0 * inset, height: height - 2.0 * inset, radius: 10.0 * unit - inset };
        canvas.rounded(shape, face, line, unit.max(1.0));
        canvas.show(d.hdc, area.left, area.top);
        draw_text(d.hdc, &get_text(button), fonts.bold, ink, area, CENTERED);
    }
}

/// Asks for rounded corners and the shadow from Windows 11. Before that, it asks for the
/// usual shadow and returns `false`.
fn round_corners(hwnd: HWND, line: Rgba) -> bool {
    let attribute = |which, value: u32| {
        // SAFETY: both attributes are four bytes long.
        unsafe { DwmSetWindowAttribute(hwnd, which, std::ptr::from_ref(&value).cast(), 4) }.is_ok()
    };
    let round = attribute(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
    if round {
        attribute(DWMWA_BORDER_COLOR, color_ref(line).0);
    } else {
        // SAFETY: a call without pointers.
        unsafe { SetClassLongPtrW(hwnd, GCL_STYLE, CS_DROPSHADOW.0 as isize) };
    }
    round
}

fn control(parent: HWND, class: PCWSTR, style: WINDOW_STYLE, id: usize) -> HWND {
    // SAFETY: for a child window, the menu is its identifier.
    unsafe { CreateWindowExW(Default::default(), class, None, WS_CHILD | style, 0, 0, 0, 0, Some(parent), Some(HMENU(id as _)), None, None) }
        .unwrap_or_default()
}

/// Only for messages without pointers.
fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: the messages used here carry numbers and handles.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

fn set_text(hwnd: HWND, text: &str) {
    // SAFETY: the text outlives the call.
    let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(text)) };
}

fn get_text(hwnd: HWND) -> String {
    let mut text = [0; 2048];
    // SAFETY: Windows writes at most the length of `text`.
    let n = unsafe { GetWindowTextW(hwnd, &mut text) };
    String::from_utf16_lossy(&text[..n.max(0) as usize])
}

fn invalidate(hwnd: HWND) {
    // SAFETY: without an area it's the whole window.
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

fn show_control(hwnd: HWND, show: bool) {
    // SAFETY: a call without pointers.
    let _ = unsafe { ShowWindow(hwnd, if show { SW_SHOWNA } else { SW_HIDE }) };
}

fn place(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    // SAFETY: a call without pointers.
    let _ = unsafe { SetWindowPos(hwnd, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE) };
    invalidate(hwnd);
}

/// Tells whether a control was asked to be shown, even if the window isn't yet.
fn visible(hwnd: HWND) -> bool {
    // SAFETY: a call without pointers.
    WINDOW_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32).contains(WS_VISIBLE)
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    // SAFETY: `r` outlives the call.
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    (r.right, r.bottom)
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
