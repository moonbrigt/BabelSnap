use std::{cell::RefCell, ptr::null_mut, time::Duration};

use bs_core::IntRect;
use slint::{Timer, TimerMode};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    w,
};

use super::{
    native::{NativeWindow, Result, fill, monitor_scale, rgb, wide, work_area},
    win_text::GdiObject,
};

const STYLE: u32 = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
const SHOW_FLAGS: u32 = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW;

thread_local! {
    static TOAST: RefCell<Option<NativeWindow>> = const { RefCell::new(None) };
    static TIMEOUT: Timer = Timer::default();
}

pub(crate) fn show(message: &str, selection: IntRect) {
    if let Ok(window) = open(message, selection) {
        TOAST.replace(Some(window));
        TIMEOUT.with(|timer| {
            timer.start(TimerMode::SingleShot, Duration::from_secs(2), || {
                TOAST.replace(None);
            })
        });
    }
}

/// Independent of the timed result toast. Releasing Ctrl immediately closes just this hint.
pub(crate) struct ReleaseHint {
    _window: NativeWindow,
}

impl ReleaseHint {
    pub(crate) fn show(point: bs_core::IntPoint, english: bool) -> Result<Self> {
        let message = crate::view_model::tr(
            english,
            "松开 Ctrl 完成取词",
            "Release Ctrl to finish selecting",
        );
        open(message, IntRect::new(point.x, point.y, 1, 1)).map(|window| Self { _window: window })
    }
}

fn open(message: &str, selection: IntRect) -> Result<NativeWindow> {
    let scale = monitor_scale(POINT {
        x: selection.x,
        y: selection.y,
    });
    let px = |value: f32| bs_capture::overlay_ui::px(value, scale);
    let area = work_area(selection, selection);
    let width = px(286.).min(area.width);
    let height = px(44.).min(area.height);
    let window = NativeWindow::popup(
        IntRect::new(
            (area.right() - width - px(20.)).max(area.x),
            (area.bottom() - height - px(20.)).max(area.y),
            width,
            height,
        ),
        STYLE,
    )?;
    unsafe {
        if SetWindowSubclass(window.0, Some(paint), 1, px(15.) as usize) == 0
            || SetLayeredWindowAttributes(window.0, 0, 255, LWA_ALPHA) == 0
            || SetWindowTextW(window.0, wide(message).as_ptr()) == 0
        {
            return Err("无法显示识别通知".into());
        }
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, px(16.), px(16.));
        if !region.is_null() && SetWindowRgn(window.0, region, 0) == 0 {
            DeleteObject(region);
        }
        // A foreground app may already be topmost. Raise this window while
        // leaving activation and keyboard focus with the foreground app.
        if SetWindowPos(window.0, HWND_TOPMOST, 0, 0, 0, 0, SHOW_FLAGS) == 0 {
            return Err("无法显示识别通知".into());
        }
        RedrawWindow(
            window.0,
            std::ptr::null(),
            null_mut(),
            RDW_INVALIDATE | RDW_UPDATENOW,
        );
    }
    Ok(window)
}

unsafe extern "system" fn paint(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    font_size: usize,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => return HTTRANSPARENT as LRESULT,
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut area = RECT::default();
            GetClientRect(hwnd, &mut area);
            let [r, g, b, _] = bs_capture::overlay_ui::palette::INK;
            fill(
                dc,
                IntRect::new(0, 0, area.right, area.bottom),
                rgb(r, g, b),
            );
            let font = GdiObject(CreateFontW(
                -(font_size as i32),
                0,
                0,
                0,
                FW_MEDIUM as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                0,
                w!("Microsoft YaHei UI"),
            ));
            let previous = if font.0.is_null() {
                null_mut()
            } else {
                SelectObject(dc, font.0)
            };
            SetTextColor(dc, rgb(250, 251, 252));
            SetBkMode(dc, TRANSPARENT as i32);
            let text = super::win_text::value(hwnd);
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut area,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            if !previous.is_null() {
                SelectObject(dc, previous);
            }
            EndPaint(hwnd, &ps);
            return 0;
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_style_prevents_activation_and_interception() {
        assert_eq!(STYLE & WS_EX_NOACTIVATE, WS_EX_NOACTIVATE);
        assert_eq!(
            SHOW_FLAGS & (SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOZORDER),
            SWP_SHOWWINDOW | SWP_NOACTIVATE
        );
        assert_eq!(
            STYLE & (WS_EX_TRANSPARENT | WS_EX_LAYERED),
            WS_EX_TRANSPARENT | WS_EX_LAYERED
        );
    }
}
