use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, mpsc};
use std::time::Duration;
use std::{env, fs::File, io::BufWriter};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::{BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, GetDIBits};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::ApplicationInstallationAndServicing::{ACTCTXW, ActivateActCtx, CreateActCtxW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::*;

/// The handles of an open window, for a test on another thread.
#[derive(Clone, Copy, Default, PartialEq)]
struct Shown {
    hwnd: isize,
    title: isize,
    option: isize,
    main: isize,
    other: isize,
    close: isize,
}

fn hwnd(handle: isize) -> HWND {
    HWND(handle as _)
}

/// Gives the test what the program gets from its manifest: today's controls and the real
/// size of the screen.
fn as_program() -> Box<dyn Fn() + Send> {
    let mut folder = [0; 260];
    // SAFETY: every pointer outlives its call; the context is never released.
    let context = unsafe {
        assert!(GetSystemDirectoryW(Some(&mut folder)) > 0);
        let context = ACTCTXW {
            cbSize: size_of::<ACTCTXW>() as u32,
            dwFlags: 0x4 | 0x8, // the folder and the resource are filled in
            lpSource: w!("shell32.dll"),
            lpAssemblyDirectory: PCWSTR(folder.as_ptr()),
            lpResourceName: PCWSTR(124 as _),
            ..Default::default()
        };
        CreateActCtxW(&context).unwrap().0 as isize
    };
    Box::new(move || {
        let mut cookie = 0;
        // SAFETY: the context is valid and `cookie` outlives the call.
        unsafe {
            ActivateActCtx(Some(HANDLE(context as _)), &mut cookie).unwrap();
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    })
}

struct Open {
    shown: Arc<Mutex<Shown>>,
    ending: mpsc::Receiver<(Answer, bool)>,
}

impl Open {
    fn new(setup: Setup) -> Open {
        let shown = Arc::new(Mutex::new(Shown::default()));
        let (sender, ending) = mpsc::channel();
        let tell = shown.clone();
        let opened = move |w: &Window| {
            let [hwnd, title, option, main, other, close] = [w.hwnd, w.title, w.option, w.main, w.other, w.close].map(|h| h.0 as isize);
            *tell.lock().unwrap() = Shown { hwnd, title, option, main, other, close };
        };
        let hooks = Hooks { hidden: true, prepare: Some(as_program()), opened: Some(Box::new(opened)) };
        thread::spawn(move || sender.send(setup.run_with(&hooks)));
        Open { shown, ending }
    }

    fn shown(&self) -> Shown {
        *self.shown.lock().unwrap()
    }

    /// Waits for the window's title to be the one for a page.
    fn until(&self, title: &str) {
        for _ in 0..400 {
            let shown = self.shown();
            if shown != Shown::default() && get_text(hwnd(shown.title)) == title {
                thread::sleep(Duration::from_millis(60));
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("the page {title:?} didn't appear");
    }

    fn click(&self, which: impl Fn(Shown) -> isize) {
        send(hwnd(which(self.shown())), BM_CLICK, 0, 0);
    }

    fn key(&self, key: u16) {
        // SAFETY: a call without pointers.
        unsafe { PostMessageW(Some(hwnd(self.shown().hwnd)), WM_KEYDOWN, WPARAM(key.into()), LPARAM(0)) }.unwrap();
    }

    fn ends(self, answer: Answer, done: bool) {
        let got = self.ending.recv_timeout(Duration::from_secs(10)).expect("the window didn't close");
        assert_eq!(got, (answer, done));
    }

    /// Saves what the window looks like in the folder that RUSTBOX_PHOTOS points to.
    fn photo(&self, name: &str) {
        let Some(dir) = env::var_os("RUSTBOX_PHOTOS") else { return };
        thread::sleep(Duration::from_millis(1500)); // Windows takes a moment to compose a new window
        let hwnd = hwnd(self.shown().hwnd);
        let (width, height) = client_size(hwnd);
        let mut bits = vec![[0u8; 4]; (width * height) as usize];
        let head = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut info = BITMAPINFO { bmiHeader: head, ..Default::default() };
        // SAFETY: `bits` holds the width × height pixels that `info` announces.
        unsafe {
            let screen = GetDC(None);
            let (dc, bitmap) = (CreateCompatibleDC(Some(screen)), CreateCompatibleBitmap(screen, width, height));
            let old = SelectObject(dc, bitmap.into());
            // Off the screen, Windows only finishes composing the window when asked for it.
            for _ in 0..3 {
                assert!(PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(2)).as_bool());
                thread::sleep(Duration::from_millis(300));
            }
            SelectObject(dc, old);
            GetDIBits(dc, bitmap, 0, height as u32, Some(bits.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
        let file = File::create(PathBuf::from(dir).join(format!("{name}.png"))).unwrap();
        let mut image = png::Encoder::new(BufWriter::new(file), width as u32, height as u32);
        image.set_color(png::ColorType::Rgb);
        let pixels: Vec<u8> = bits.iter().flat_map(|&[b, g, r, _]| [r, g, b]).collect();
        image.write_header().unwrap().write_image_data(&pixels).unwrap();
    }
}

fn page(title: &str, text: &str, main: &str) -> Page {
    Page { title: title.into(), text: text.into(), main: main.into(), ..Page::default() }
}

#[derive(Default)]
struct Switches {
    option: AtomicBool,
    fail: AtomicBool,
}

fn install(switches: &Arc<Switches>) -> Setup {
    let s = switches.clone();
    let ask = "One folder, identical on all your computers. It goes in the Start menu, and you can uninstall it whenever you want.";
    Setup {
        version: "0.9.0".into(),
        ask: Page { option: "Open it when the computer starts".into(), other: "Use without installing".into(), ..page("Install Rust Box", ask, "Install") },
        busy: page("Installing", "This takes a few seconds.", ""),
        work: Some(Arc::new(move |option, progress| {
            s.option.store(option, Ordering::SeqCst);
            progress(0.5);
            if s.fail.load(Ordering::SeqCst) {
                return Err(anyhow!(
                    r"copy the program: open C:\Users\Someone\AppData\Local\Programs\RustBox\RustBox.exe.new: there isn't enough space on the disk"
                ));
            }
            progress(1.0);
            Ok(())
        })),
        done: page("Rust Box is ready", "Next, choose the folder you want on all your computers.", "Open Rust Box"),
        failed: "It couldn't be installed".into(),
        ..Setup::default()
    }
}

#[test]
fn the_setup_window() {
    if high_contrast() {
        return; // there is no window of our own
    }
    let switches = Arc::new(Switches::default());

    let w = Open::new(install(&switches));
    w.until("Install Rust Box");
    w.photo("ask");
    w.click(|w| w.option);
    w.key(VK_RETURN.0);
    w.until("Installing");
    w.key(VK_ESCAPE.0); // halfway through it can't be closed
    w.until("Rust Box is ready");
    w.photo("done");
    w.key(VK_RETURN.0);
    w.ends(Answer::Yes, true);
    assert!(!switches.option.load(Ordering::SeqCst), "ignored the unchecked option");

    switches.fail.store(true, Ordering::SeqCst);
    let w = Open::new(install(&switches));
    w.until("Install Rust Box");
    w.click(|w| w.main);
    w.until("It couldn't be installed");
    w.photo("failed");
    switches.fail.store(false, Ordering::SeqCst);
    w.click(|w| w.main);
    w.until("Rust Box is ready");
    w.click(|w| w.close);
    w.ends(Answer::Cancel, true);
    assert!(switches.option.load(Ordering::SeqCst), "the option doesn't start checked");

    let w = Open::new(install(&switches));
    w.until("Install Rust Box");
    w.click(|w| w.other);
    w.ends(Answer::No, false);

    let w = Open::new(install(&switches));
    w.until("Install Rust Box");
    w.key(VK_ESCAPE.0);
    w.ends(Answer::Cancel, false);

    let mut leaving = install(&switches);
    leaving.leaving = true;
    leaving.ask.title = "Uninstall Rust Box".into();
    leaving.done.title = "Rust Box was uninstalled".into();
    let w = Open::new(leaving);
    w.until("Uninstall Rust Box");
    w.click(|w| w.main);
    w.until("Rust Box was uninstalled");
    w.photo("uninstalled");
    w.click(|w| w.main);
    w.ends(Answer::Yes, true);

    let ask = page("Rust Box couldn't open", &sentence(&anyhow!("the configuration is damaged")), "Close");
    let w = Open::new(Setup { version: "0.9.0".into(), ask, bad: true, ..Setup::default() });
    w.until("Rust Box couldn't open");
    w.photo("problem");
    w.key(VK_RETURN.0);
    w.ends(Answer::Yes, false);
}

/// In Go a panic took the whole program down; here the person sees that it failed.
#[test]
fn work_that_panics_is_a_failure() {
    if high_contrast() {
        return;
    }
    let mut setup = install(&Arc::default());
    setup.work = Some(Arc::new(|_, _| panic!("on purpose")));
    let w = Open::new(setup);
    w.until("Install Rust Box");
    w.click(|w| w.main);
    w.until("It couldn't be installed");
    w.key(VK_TAB.0); // shows the focus
    w.click(|w| w.close);
    w.ends(Answer::Cancel, false);
}

/// The person already said yes in the panel: there is nothing to press unless it fails.
#[test]
fn starts_by_itself() {
    if high_contrast() {
        return;
    }
    Open::new(Setup { now: true, ..install(&Arc::default()) }).ends(Answer::Cancel, true);
    let switches = Arc::new(Switches::default());
    switches.fail.store(true, Ordering::SeqCst);
    let w = Open::new(Setup { now: true, ..install(&switches) });
    w.until("It couldn't be installed");
    switches.fail.store(false, Ordering::SeqCst);
    w.click(|w| w.main);
    w.ends(Answer::Cancel, true);
}
