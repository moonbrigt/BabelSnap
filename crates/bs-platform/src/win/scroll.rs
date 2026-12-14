use crate::{PlatformBundle, PlatformError, ScrollInjector};
use bs_core::{IntPoint, IntRect};
use std::{cell::Cell, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

// Only the system wheel dispatched by a long capture carries this tag. Touchpad
// drivers and accessibility tools may also inject events and must take priority.
const AUTOMATIC_WHEEL: usize = 0x4253_5748;
thread_local! {
    static LISTENING: Cell<Option<IntRect>> = const { Cell::new(None) };
    static TAKEN_OVER: Cell<bool> = const { Cell::new(false) };
}

fn manual_wheel(region: IntRect, event: &MSLLHOOKSTRUCT) -> bool {
    region.contains(IntPoint::new(event.pt.x, event.pt.y))
        && (event.flags & LLMHF_INJECTED == 0 || event.dwExtraInfo != AUTOMATIC_WHEEL)
}

unsafe extern "system" fn wheel_hook(code: i32, message: usize, data: isize) -> isize {
    if code == HC_ACTION as i32
        && matches!(message as u32, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
        && let Some(region) = LISTENING.get()
        // SAFETY: HC_ACTION in WH_MOUSE_LL supplies an MSLLHOOKSTRUCT until return.
        && manual_wheel(region, unsafe { &*(data as *const MSLLHOOKSTRUCT) })
    {
        TAKEN_OVER.set(true);
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

/// Thread-local, non-blocking wheel observation scoped to a single automatic run.
/// Dropped before opening a dialog, returning to manual mode or closing the host.
pub struct WheelTakeover {
    hook: HHOOK,
    foreground: HWND,
}
impl WheelTakeover {
    pub fn watch(region: IntRect) -> Option<Self> {
        if region.is_empty() || LISTENING.get().is_some() {
            return None;
        }
        let hook = unsafe {
            SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(wheel_hook),
                GetModuleHandleW(std::ptr::null()),
                0,
            )
        };
        if hook.is_null() {
            return None;
        }
        TAKEN_OVER.set(false);
        LISTENING.set(Some(region));
        Some(Self {
            hook,
            foreground: unsafe { GetForegroundWindow() },
        })
    }
    pub fn requested(&self) -> bool {
        TAKEN_OVER.get() || unsafe { GetForegroundWindow() } != self.foreground
    }
}
impl Drop for WheelTakeover {
    fn drop(&mut self) {
        LISTENING.set(None);
        unsafe { UnhookWindowsHookEx(self.hook) };
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                dwFlags: flags,
                mouseData: data,
                ..Default::default()
            },
        },
    }
}

fn send_mouse(inputs: &[INPUT]) -> bool {
    let sent = unsafe { SendInput(inputs.len() as _, inputs.as_ptr(), size_of::<INPUT>() as _) };
    sent == inputs.len() as u32
}

impl ScrollInjector for PlatformBundle {
    fn inject_wheel_delta(&self, delta: i32) -> Result<(), PlatformError> {
        if !send_mouse(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, delta as u32)]) {
            Err(PlatformError::Unavailable("系统未接受滚轮输入"))
        } else {
            Ok(())
        }
    }
}
pub fn cursor_position() -> Option<IntPoint> {
    let mut p = POINT::default();
    (unsafe { GetCursorPos(&mut p) } != 0).then_some(IntPoint::new(p.x, p.y))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollWheelError {
    TargetChanged,
    Unavailable,
}

/// The root window originally selected for long capture.
#[derive(Clone, Copy)]
pub struct ScrollTarget(HWND);

fn hit_window(target: IntPoint) -> HWND {
    unsafe {
        WindowFromPoint(POINT {
            x: target.x,
            y: target.y,
        })
    }
}

fn root(window: HWND) -> HWND {
    unsafe { GetAncestor(window, GA_ROOT) }
}

impl ScrollTarget {
    pub fn at(point: IntPoint) -> Option<Self> {
        let root = root(hit_window(point));
        (!root.is_null()).then_some(Self(root))
    }

    fn send(
        self,
        hit_root: HWND,
        foreground_root: Option<HWND>,
        wheel: impl FnOnce() -> bool,
    ) -> Result<(), ScrollWheelError> {
        if hit_root != self.0 || foreground_root.is_some_and(|window| window != self.0) {
            return Err(ScrollWheelError::TargetChanged);
        }
        if wheel() {
            Ok(())
        } else {
            Err(ScrollWheelError::Unavailable)
        }
    }

    /// Post to the child under the capture point without moving the pointer.
    pub fn post_wheel(self, target: IntPoint, delta: i32) -> Result<(), ScrollWheelError> {
        let coordinates = (u32::from(target.y as u16) << 16) | u32::from(target.x as u16);
        let hwnd = hit_window(target);
        self.send(root(hwnd), None, || unsafe {
            PostMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                (u32::from(delta as u16) << 16) as usize,
                coordinates as isize,
            ) != 0
        })
    }

    /// Batch move, wheel and restore so user input cannot interleave.
    pub fn inject_wheel(self, target: IntPoint, delta: i32) -> Result<(), ScrollWheelError> {
        let start = cursor_position().ok_or(ScrollWheelError::Unavailable)?;
        let send = |inputs: &[INPUT]| {
            // Windows can route wheel input to either the hovered or focused window.
            self.send(
                root(hit_window(target)),
                Some(root(unsafe { GetForegroundWindow() })),
                || send_mouse(inputs),
            )
        };
        let mut wheel = mouse(MOUSEEVENTF_WHEEL, 0, 0, delta as u32);
        wheel.Anonymous.mi.dwExtraInfo = AUTOMATIC_WHEEL;
        if start == target {
            return send(&[wheel]);
        }
        let (x, y, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if w <= 0 || h <= 0 {
            return Err(ScrollWheelError::Unavailable);
        }
        let position = |p: IntPoint| {
            let normalize = |offset: i32, size: i32| {
                let size = i64::from(size);
                ((i64::from(offset.max(0)) * 65_536 + size - 1) / size).min(65_535) as i32
            };
            mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                normalize(p.x - x, w),
                normalize(p.y - y, h),
                0,
            )
        };
        let result = send(&[position(target), wheel, position(start)]);
        if result == Err(ScrollWheelError::Unavailable) && cursor_position() == Some(target) {
            unsafe { SetCursorPos(start.x, start.y) };
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn takeover_observes_only_wheels_in_the_region_except_our_injected_wheel() {
        let area = IntRect::new(-510, 50, 500, 300);
        let mut event = MSLLHOOKSTRUCT {
            pt: POINT { x: -200, y: 110 },
            ..Default::default()
        };
        assert!(manual_wheel(area, &event));
        event.flags = LLMHF_INJECTED;
        assert!(manual_wheel(area, &event));
        event.dwExtraInfo = AUTOMATIC_WHEEL;
        assert!(!manual_wheel(area, &event));
        event.flags = 0;
        assert!(manual_wheel(area, &event));
        event.pt.x = 350;
        assert!(!manual_wheel(area, &event));
    }

    #[test]
    fn changed_hit_or_foreground_sends_zero_wheel_inputs() {
        // Window identity is compared here. The fake handles never reach Win32.
        let selected = std::ptr::without_provenance_mut(1);
        let other = std::ptr::without_provenance_mut(2);
        let target = ScrollTarget(selected);
        let inputs = Cell::new(0);
        let wheel = || {
            inputs.set(inputs.get() + 1);
            true
        };
        for (hit, foreground) in [
            (other, None),
            (other, Some(other)),
            (other, Some(selected)),
            (selected, Some(other)),
            (std::ptr::null_mut(), None),
        ] {
            assert_eq!(
                target.send(hit, foreground, wheel),
                Err(ScrollWheelError::TargetChanged)
            );
        }
        assert_eq!(inputs.get(), 0);
        for foreground in [None, Some(selected)] {
            assert_eq!(target.send(selected, foreground, wheel), Ok(()));
        }
        assert_eq!(inputs.get(), 2);
    }
}
