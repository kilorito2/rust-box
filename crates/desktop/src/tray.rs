use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use anyhow::Context;
use rustbox_logo::{Look, PROBLEM, RUST, rgb};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EndMenu, GetCursorPos, GetMessageW,
    GetSystemMetrics, HICON, HMENU, MF_BYCOMMAND, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, ModifyMenuW, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetTimer, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, WM_APP, WM_COMMAND,
    WM_ENDSESSION, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, w};

use crate::DISPLAY_NAME;
use crate::os::plain;
use crate::window::{Handler, attach, module, procedure};

/// The color of the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Ok,
    Busy,
    Off,
    Error,
    /// Something waits for an answer: it also shows a notification.
    Asking,
}

impl Mood {
    fn look(self) -> Look {
        match self {
            Mood::Ok => RUST,
            Mood::Busy => Look { cloud: rgb(0x62a0f5), ..RUST },
            Mood::Off => Look { cloud: rgb(0x7a7a7a), left: rgb(0xb0b0b0), right: rgb(0x8c8c8c) },
            Mood::Error | Mood::Asking => PROBLEM,
        }
    }

    /// Draws the icon at the size Windows uses next to the clock.
    fn icon(self) -> windows::core::Result<HICON> {
        // SAFETY: a call without pointers.
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 256);
        let look = self.look();
        let mut pixels = rustbox_logo::draw(size as usize, 8, |x, y| rustbox_logo::tile(x, y, &look));
        pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2)); // Windows wants blue first
        // The mask of an icon with opacity isn't used, but it has to be there: one bit per
        // pixel, in rows of whole 16-bit words.
        let mask = vec![0; (size as usize).div_ceil(16) * 2 * size as usize];
        // SAFETY: both images have the size that is announced.
        unsafe { CreateIcon(module(), size, size, 1, 32, mask.as_ptr(), pixels.as_ptr()) }
    }
}

/// The actions of the tray icon. They run on another thread, one at a time, so the icon
/// always responds.
pub struct Tray<'a> {
    /// What to show now: the color, a phrase and whether it's paused. It has to be quick.
    pub look: Box<dyn Fn() -> (Mood, String, bool) + Sync + 'a>,
    pub open_panel: Box<dyn Fn() + Sync + 'a>,
    pub open_folder: Box<dyn Fn() + Sync + 'a>,
    pub pause: Box<dyn Fn(bool) + Sync + 'a>,
    pub quit: Box<dyn Fn() + Sync + 'a>,
    /// Tells whether the program ends.
    pub done: Box<dyn Fn() -> bool + Sync + 'a>,
}

#[derive(Clone, Copy)]
enum Action {
    Panel = 1,
    Folder,
    Pause,
    Quit,
}

/// The line of the menu that says how it's going.
const STATUS: usize = 5;
/// What the icon sends when the mouse uses it.
const WM_ICON: u32 = WM_APP + 1;
/// An action finished: what is shown may have changed.
const WM_REFRESH: u32 = WM_APP + 2;
const CHECK_EVERY: u32 = 200; // milliseconds
const CHECKS_PER_LOOK: u32 = 5;

impl Tray<'_> {
    /// Shows the icon until `done` says so. It blocks the thread, which has to be the
    /// main one.
    pub fn run(&self) -> anyhow::Result<()> {
        self.run_with(false, |_| {})
    }

    /// `hidden` leaves the icon out, for tests.
    fn run_with(&self, hidden: bool, opened: impl FnOnce(HWND)) -> anyhow::Result<()> {
        thread::scope(|s| {
            let (actions, received) = channel();
            let window = Window::create(self, hidden, actions).map_err(plain).context("show the icon next to the clock")?;
            let hwnd = window.hwnd.0 as isize;
            s.spawn(move || self.work(received, hwnd));
            // SAFETY: from here on `window` stays in place, and dropping it detaches it first.
            unsafe { attach(window.hwnd, Some(&window)) };
            window.refresh();
            opened(window.hwnd);
            window.run();
            Ok(()) // dropping the window ends the other thread
        })
    }

    fn work(&self, actions: Receiver<Action>, hwnd: isize) {
        for action in actions {
            // A failure in one of them can't take the icon with it.
            let _ = catch_unwind(AssertUnwindSafe(|| match action {
                Action::Panel => (self.open_panel)(),
                Action::Folder => (self.open_folder)(),
                Action::Pause => (self.pause)(!(self.look)().2),
                Action::Quit => (self.quit)(),
            }));
            // SAFETY: a call without pointers; if the window is gone it just fails.
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_REFRESH, WPARAM(0), LPARAM(0)) };
        }
    }
}

struct Window<'a> {
    tray: &'a Tray<'a>,
    actions: Sender<Action>,
    hidden: bool,
    hwnd: HWND,
    menu: HMENU,
    /// The message that says the taskbar is new: Explorer restarted.
    taskbar_created: u32,
    icon: Cell<HICON>,
    mood: Cell<Option<Mood>>,
    text: RefCell<String>,
    paused: Cell<bool>,
    asked: Cell<bool>,
    /// The icon is next to the clock.
    shown: Cell<bool>,
    checks: Cell<u32>,
}

impl<'a> Window<'a> {
    fn create(tray: &'a Tray<'a>, hidden: bool, actions: Sender<Action>) -> windows::core::Result<Window<'a>> {
        let class = w!("RustBoxTray");
        // SAFETY: the class's name and procedure last as long as the program. If the class
        // was already registered, that call does nothing.
        unsafe {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure::<Window>),
                hInstance: module().unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            });
            // It's never shown. A message-only window wouldn't hear about a new taskbar.
            let hwnd = CreateWindowExW(Default::default(), class, w!("Rust Box"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, module(), None)?;
            let window = Window {
                tray,
                actions,
                hidden,
                hwnd,
                menu: CreatePopupMenu().unwrap_or_default(),
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                icon: Cell::default(),
                mood: Cell::default(),
                text: RefCell::default(),
                paused: Cell::default(),
                asked: Cell::default(),
                shown: Cell::default(),
                checks: Cell::default(),
            };
            AppendMenuW(window.menu, MF_STRING, Action::Panel as usize, w!("Open Rust Box"))?;
            AppendMenuW(window.menu, MF_STRING, Action::Folder as usize, w!("Open the folder"))?;
            AppendMenuW(window.menu, MF_SEPARATOR, 0, None)?;
            AppendMenuW(window.menu, MF_STRING | MF_GRAYED, STATUS, w!(""))?;
            AppendMenuW(window.menu, MF_STRING, Action::Pause as usize, w!("Pause"))?;
            AppendMenuW(window.menu, MF_SEPARATOR, 0, None)?;
            AppendMenuW(window.menu, MF_STRING, Action::Quit as usize, w!("Close"))?;
            SetTimer(Some(hwnd), 1, CHECK_EVERY, None);
            Ok(window)
        }
    }

    fn run(&self) {
        let mut m = MSG::default();
        // SAFETY: `m` outlives the calls, and the window belongs to this thread.
        unsafe {
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }

    /// Shows what the program says now.
    fn refresh(&self) {
        let (mood, text, paused) = (self.tray.look)();
        let mut changed = false;
        if self.mood.get() != Some(mood)
            && let Ok(icon) = mood.icon()
        {
            self.mood.set(Some(mood));
            changed = true;
            // The old one can go once the new one is shown.
            let old = self.icon.replace(icon);
            self.notify();
            delete_icon(old);
        }
        if *self.text.borrow() != text {
            // SAFETY: the text outlives the call.
            let _ = unsafe { ModifyMenuW(self.menu, STATUS as u32, MF_BYCOMMAND | MF_STRING | MF_GRAYED, STATUS, &HSTRING::from(&text)) };
            self.text.replace(text.clone());
            changed = true;
        }
        if self.paused.replace(paused) != paused {
            let (id, title) = (Action::Pause as usize, if paused { w!("Resume") } else { w!("Pause") });
            // SAFETY: the title lasts as long as the program.
            let _ = unsafe { ModifyMenuW(self.menu, id as u32, MF_BYCOMMAND | MF_STRING, id, title) };
        }
        // At sign-in the program may start before the taskbar: it tries again each time.
        if changed || !self.shown.get() {
            self.notify();
        }
        // It's shown once, when it starts.
        if self.asked.replace(mood == Mood::Asking) != (mood == Mood::Asking) && mood == Mood::Asking {
            self.pop_up(&text);
        }
    }

    /// Puts the icon next to the clock, or updates it.
    fn notify(&self) {
        if self.hidden {
            return;
        }
        let mut data = self.data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_ICON;
        data.hIcon = self.icon.get();
        fill(&mut data.szTip, &format!("{DISPLAY_NAME}: {}", self.text.borrow()));
        // SAFETY: `data` is complete and outlives the calls.
        self.shown.set(unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() || Shell_NotifyIconW(NIM_ADD, &data).as_bool() });
    }

    /// Shows a notification of Windows. Clicking on it opens the panel.
    fn pop_up(&self, text: &str) {
        if self.hidden {
            return;
        }
        let mut data = self.data();
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_WARNING;
        fill(&mut data.szInfoTitle, DISPLAY_NAME);
        fill(&mut data.szInfo, text);
        // SAFETY: `data` is complete and outlives the call.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: 100, ..Default::default() }
    }

    fn remove(&self) {
        if self.shown.replace(false) {
            // SAFETY: `data` outlives the call.
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data()) };
        }
    }

    fn show_menu(&self) {
        let mut at = POINT::default();
        // SAFETY: `at` outlives the call. While the menu is open Windows goes on calling
        // `handle`, which holds nothing borrowed.
        unsafe {
            if GetCursorPos(&mut at).is_err() {
                return;
            }
            // Without the first one the menu doesn't close when clicking elsewhere, and
            // without the last one it closes right away the second time.
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(self.menu, TPM_BOTTOMALIGN | TPM_LEFTALIGN, at.x, at.y, None, self.hwnd, None);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }

    fn check(&self) {
        if (self.tray.done)() {
            self.broke();
            return;
        }
        let n = self.checks.get() + 1;
        self.checks.set(n % CHECKS_PER_LOOK);
        if n == CHECKS_PER_LOOK {
            self.refresh();
        }
    }

    fn act(&self, action: Action) {
        let _ = self.actions.send(action);
    }
}

impl Handler for Window<'_> {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ICON => match lparam.0 as u32 {
                WM_LBUTTONUP | NIN_BALLOONUSERCLICK => self.act(Action::Panel),
                WM_RBUTTONUP => self.show_menu(),
                _ => {}
            },
            WM_COMMAND => self.act([Action::Panel, Action::Folder, Action::Pause, Action::Quit].into_iter().find(|a| *a as usize == wparam.0)?),
            WM_REFRESH => self.refresh(),
            WM_TIMER => self.check(),
            WM_ENDSESSION if wparam.0 != 0 => self.remove(), // the computer is shutting down
            _ if msg == self.taskbar_created => {
                self.shown.set(false);
                self.notify();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn broke(&self) {
        // SAFETY: calls without pointers.
        unsafe {
            let _ = EndMenu(); // an open menu would keep the loop inside it
            PostQuitMessage(0);
        }
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        self.remove();
        // SAFETY: HWND isn't Send, so this is the thread that created everything here, and
        // nothing uses it afterwards.
        unsafe {
            attach::<Window>(self.hwnd, None);
            let _ = DestroyWindow(self.hwnd);
            let _ = DestroyMenu(self.menu);
        }
        delete_icon(self.icon.get());
    }
}

/// Copies a text into a field of a fixed size, which ends with a zero.
fn fill(field: &mut [u16], text: &str) {
    let end = field.len() - 1;
    for (to, from) in field[..end].iter_mut().zip(text.encode_utf16()) {
        *to = from;
    }
}

fn delete_icon(icon: HICON) {
    if !icon.is_invalid() {
        // SAFETY: it came from CreateIcon, and nothing shows it any more.
        let _ = unsafe { DestroyIcon(icon) };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::UI::WindowsAndMessaging::GetMenuStringW;

    use super::*;

    #[test]
    fn every_mood_has_an_icon() {
        for mood in [Mood::Ok, Mood::Busy, Mood::Off, Mood::Error] {
            delete_icon(mood.icon().unwrap());
        }
    }

    /// The whole thing except the icon, so nothing appears on the person's taskbar.
    #[test]
    fn the_menu_acts_until_the_program_ends() {
        let (did, paused, done) = (Mutex::new(Vec::new()), AtomicBool::new(false), AtomicBool::new(false));
        let note = |what: &'static str| did.lock().unwrap().push(what);
        let tray = Tray {
            look: Box::new(|| (Mood::Ok, "All good".into(), paused.load(Ordering::SeqCst))),
            open_panel: Box::new(|| note("panel")),
            open_folder: Box::new(|| {
                note("folder");
                panic!("on purpose");
            }),
            pause: Box::new(|on| {
                note(if on { "pause" } else { "resume" });
                paused.store(on, Ordering::SeqCst);
            }),
            quit: Box::new(|| {
                note("quit");
                done.store(true, Ordering::SeqCst);
            }),
            done: Box::new(|| done.load(Ordering::SeqCst)),
        };
        let start = |hwnd: HWND| {
            let send = |msg, wparam: usize, lparam: u32| {
                // SAFETY: a call without pointers.
                unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wparam), LPARAM(lparam as isize)) }.unwrap();
            };
            send(WM_ICON, 0, WM_LBUTTONUP);
            for action in [Action::Folder, Action::Pause, Action::Pause, Action::Quit] {
                send(WM_COMMAND, action as usize, 0);
            }
        };
        tray.run_with(true, start).unwrap();
        assert_eq!(*did.lock().unwrap(), ["panel", "folder", "pause", "resume", "quit"]);
    }

    #[test]
    fn the_menu_says_how_it_is_going() {
        let tray = Tray {
            look: Box::new(|| (Mood::Off, "Paused".into(), true)),
            open_panel: Box::new(|| {}),
            open_folder: Box::new(|| {}),
            pause: Box::new(|_| {}),
            quit: Box::new(|| {}),
            done: Box::new(|| true),
        };
        let window = Window::create(&tray, true, channel().0).unwrap();
        window.refresh();
        let title = |id: usize| {
            let mut text = [0; 64];
            // SAFETY: Windows writes at most the length of `text`.
            let n = unsafe { GetMenuStringW(window.menu, id as u32, Some(&mut text), MF_BYCOMMAND) };
            String::from_utf16_lossy(&text[..n as usize])
        };
        assert_eq!((title(STATUS), title(Action::Pause as usize)), ("Paused".into(), "Resume".into()));
    }
}
