use crate::{PlatformBundle, PlatformError, ScrollInjector};
use bs_core::IntPoint;
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::GetCursorPos},
};

impl ScrollInjector for PlatformBundle {
    fn inject_wheel_delta(&self, delta: i32) -> Result<(), PlatformError> {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_WHEEL,
                    mouseData: delta as u32,
                    ..Default::default()
                },
            },
        };
        if unsafe { SendInput(1, &input, size_of::<INPUT>() as _) } != 1 {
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

impl PlatformBundle {
    /// Deliver a wheel message to the window under the selected content point.
    /// The signed coordinates in WM_MOUSEWHEEL are screen coordinates; the
    /// physical pointer and keyboard focus belong to the user throughout.
    pub fn scroll_at(&self, target: IntPoint, delta: i32) -> Result<(), PlatformError> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            PostMessageW, WM_MOUSEWHEEL, WindowFromPoint,
        };
        let point = POINT {
            x: target.x,
            y: target.y,
        };
        let hwnd = unsafe { WindowFromPoint(point) };
        let coordinates = (u32::from(target.y as u16) << 16) | u32::from(target.x as u16);
        if hwnd.is_null()
            || unsafe {
                PostMessageW(
                    hwnd,
                    WM_MOUSEWHEEL,
                    (u32::from(delta as u16) << 16) as usize,
                    coordinates as isize,
                )
            } == 0
        {
            return Err(PlatformError::Unavailable("系统未接受滚轮输入"));
        }
        Ok(())
    }
}
