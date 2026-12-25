//! What the program's own windows share.

use std::panic::{AssertUnwindSafe, catch_unwind};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, SetWindowLongPtrW};

/// Answers the messages of a window. Windows calls again while a call hasn't finished,
/// so everything goes through `&self`, and no `RefCell` may stay borrowed meanwhile.
pub(crate) trait Handler {
    /// `None` leaves the message to Windows.
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT>;
    /// Answering failed: the window has to close.
    fn broke(&self);
}

/// The procedure of the windows whose messages a `T` answers, once [`attach`] says which.
pub(crate) unsafe extern "system" fn procedure<T: Handler>(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: `attach` guarantees that the pointer is a live T, or null.
    let handler = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const T).as_ref() };
    if let Some(handler) = handler {
        // A panic can't cross into Windows.
        match catch_unwind(AssertUnwindSafe(|| handler.handle(msg, wparam, lparam))) {
            Ok(Some(result)) => return result,
            Ok(None) => {}
            Err(_) => handler.broke(),
        }
    }
    // SAFETY: the arguments are the ones Windows gave.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Makes `handler` answer the messages of a window, or nobody.
///
/// # Safety
/// The window's procedure has to be `procedure::<T>`, and `handler` has to stay alive and
/// in place until it's detached or the window is destroyed.
pub(crate) unsafe fn attach<T: Handler>(hwnd: HWND, handler: Option<&T>) {
    let pointer = handler.map_or(0, |h| std::ptr::from_ref(h) as isize);
    // SAFETY: a call without pointers for Windows: it only keeps the number.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, pointer) };
}

/// The program's module, which owns its window classes.
pub(crate) fn module() -> Option<HINSTANCE> {
    // SAFETY: without a name it's this program's module, which is never unloaded.
    unsafe { GetModuleHandleW(None) }.ok().map(Into::into)
}
