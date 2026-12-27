//! Responsibility: Keep one of this program's windows over the whole desktop and in front of
//! every other window: the Focus app while everything is locked (`cover.rs` of the Focus app)
//! and the update's covering window (`update_cover.rs` of the service).

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MENU};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, IsIconic,
    SetForegroundWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_SHOWWINDOW, SW_RESTORE,
};

/// Put `own_window` (a window of the calling thread's program) over the whole desktop (every
/// monitor), on top of every other window, and make it the window in front. Windows only lets
/// the program in front hand over the front, so the window joins that program's input for the
/// moment it takes it; when that is not enough, one press of Alt (the last input then is this
/// program's) lets it take the front.
pub fn hold_over_desktop(own_window: HWND) {
    // SAFETY: Win32 calls on the caller's window handle (a stale one only makes them fail),
    // and on the foreground window's thread, which AttachThreadInput only joins for these calls.
    unsafe {
        if IsIconic(own_window) != 0 {
            ShowWindow(own_window, SW_RESTORE);
        }
        SetWindowPos(
            own_window,
            HWND_TOPMOST,
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            SWP_SHOWWINDOW,
        );
        let front = GetForegroundWindow();
        if front == own_window {
            return;
        }
        let own_thread = GetCurrentThreadId();
        let front_thread = if front.is_null() {
            0
        } else {
            GetWindowThreadProcessId(front, std::ptr::null_mut())
        };
        let joined = front_thread != 0
            && front_thread != own_thread
            && AttachThreadInput(own_thread, front_thread, 1) != 0;
        BringWindowToTop(own_window);
        SetForegroundWindow(own_window);
        if joined {
            AttachThreadInput(own_thread, front_thread, 0);
        }
        if GetForegroundWindow() != own_window {
            keybd_event(VK_MENU as u8, 0, 0, 0);
            keybd_event(VK_MENU as u8, 0, KEYEVENTF_KEYUP, 0);
            SetForegroundWindow(own_window);
        }
    }
}
