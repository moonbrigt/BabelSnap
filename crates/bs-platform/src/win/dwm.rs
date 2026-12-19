use std::mem::size_of_val;
use windows_sys::Win32::{Foundation::HWND, Graphics::Dwm::*, UI::WindowsAndMessaging::*};

pub fn exclude_window_from_capture(raw: isize) -> bool {
    unsafe { SetWindowDisplayAffinity(raw as HWND, WDA_EXCLUDEFROMCAPTURE) != 0 }
}

pub struct CaptureHideGuard {
    hwnd: HWND,
    visible: bool,
}
pub fn hide_window_for_capture(raw: isize) -> CaptureHideGuard {
    let guard = CaptureHideGuard::hide(raw);
    if !guard.hwnd.is_null() {
        CaptureHideGuard::wait_until_hidden();
    }
    guard
}
impl CaptureHideGuard {
    /// Hide on the owning UI thread. Keep this guard there for restoration,
    /// and wait for composition on the capture thread before reading pixels.
    pub fn hide(raw: isize) -> Self {
        let hwnd = raw as HWND;
        let mut guard = CaptureHideGuard {
            hwnd,
            visible: false,
        };
        if hwnd.is_null() {
            return guard;
        }
        unsafe {
            guard.visible = IsWindowVisible(hwnd) != 0;
            set_transitions(hwnd, 1);
            ShowWindow(hwnd, SW_HIDE);
        }
        guard
    }

    pub fn wait_until_hidden() {
        unsafe {
            DwmFlush();
            DwmFlush();
        }
    }
}
fn set_transitions(hwnd: HWND, flag: i32) {
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as _,
            (&flag as *const i32).cast(),
            size_of_val(&flag) as _,
        );
    }
}
impl Drop for CaptureHideGuard {
    fn drop(&mut self) {
        if self.hwnd.is_null() {
            return;
        }
        unsafe {
            // DWMWA_TRANSITIONS_FORCEDISABLED is a setter-only attribute.
            set_transitions(self.hwnd, 0);
            if self.visible {
                ShowWindow(self.hwnd, SW_SHOWNA);
            }
        }
    }
}
