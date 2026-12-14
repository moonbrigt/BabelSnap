use crate::{PlatformError, SelectionFocus, SelectionSample, SelectionTarget, clamp_to_work_area};
use bs_core::{
    IntPoint, IntRect, SelectionTriggerMode,
    selection::{ForegroundAppInfo, SelectionInput},
};
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    Storage::FileSystem::*,
    System::{DataExchange::GetClipboardSequenceNumber, Threading::*},
    UI::WindowsAndMessaging::*,
};

pub(super) fn target(hwnd: HWND) -> SelectionTarget {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    SelectionTarget {
        window: hwnd as isize,
        pid,
    }
}

// A second press can precede the controller's handling of the first release.
// Never wait on the controller or call a UIA provider from a low-level hook.
static PRESS: AtomicU64 = AtomicU64::new(0);

pub(super) fn invalidate_drag() {
    PRESS.fetch_add(1, Ordering::SeqCst);
}

pub(super) fn focused_hwnd(root: SelectionTarget) -> HWND {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as _,
        ..Default::default()
    };
    // Hosted controls can receive focus on a thread other than the frame's.
    unsafe {
        if GetGUIThreadInfo(0, &mut info) == 0
            || GetAncestor(info.hwndFocus, GA_ROOT) != root.window as HWND
        {
            return null_mut();
        }
    }
    info.hwndFocus
}

impl SelectionFocus {
    fn capture(root: SelectionTarget) -> Option<Self> {
        let press = PRESS.load(Ordering::SeqCst);
        let control = target(focused_hwnd(root));
        (control.pid != 0).then_some(Self { control, press })
    }

    pub(super) fn superseded(self) -> bool {
        self.press != PRESS.load(Ordering::SeqCst)
    }
}

impl SelectionSample {
    pub(super) fn requires_immediate_focus(self, mode: SelectionTriggerMode) -> bool {
        matches!(
            (self.input, mode),
            (
                SelectionInput::Up { .. },
                SelectionTriggerMode::HoldModifierDrag | SelectionTriggerMode::AutoOnSelect
            ) | (
                SelectionInput::Hotkey,
                SelectionTriggerMode::SelectThenHotkey
            )
        )
    }

    pub fn selection_focus_current(self, mode: SelectionTriggerMode) -> bool {
        !self.requires_immediate_focus(mode)
            || self.focus.is_some_and(|focus| {
                still_foreground(self.target)
                    && target(focused_hwnd(self.target)) == focus.control
                    && !focus.superseded()
            })
    }
}

pub(super) fn sample(
    target: SelectionTarget,
    input: SelectionInput,
    point: IntPoint,
) -> SelectionSample {
    SelectionSample {
        target,
        input,
        point,
        time: Instant::now(),
        focus: match input {
            // The pointer can be over a same-process popup while focus remains
            // in the original document. Bind to the actual foreground frame.
            SelectionInput::Up { .. } => SelectionFocus::capture(foreground_target()),
            SelectionInput::Hotkey => SelectionFocus::capture(target),
            _ => None,
        },
        clipboard_sequence: if input == SelectionInput::Copy {
            unsafe { GetClipboardSequenceNumber() }
        } else {
            0
        },
    }
}
pub fn foreground_sample() -> Option<SelectionSample> {
    Some(sample(
        foreground_target(),
        SelectionInput::Hotkey,
        crate::cursor_position()?,
    ))
}
pub(super) fn foreground_target() -> SelectionTarget {
    target(unsafe { GetForegroundWindow() })
}
pub(super) fn still_foreground(t: SelectionTarget) -> bool {
    t.pid != 0 && foreground_target() == t
}
// File version resources need only be decoded once while the user stays in the same app.
thread_local! {static LAST_DESCRIPTION:std::cell::RefCell<(String,String)>=const{std::cell::RefCell::new((String::new(),String::new()))};}
fn display_name(image: &str, path: &[u16], process: &str) -> String {
    LAST_DESCRIPTION.with_borrow_mut(|last| {
        if last.0 != image {
            *last = (
                image.into(),
                description(path).unwrap_or_else(|| process.into()),
            );
        }
        last.1.clone()
    })
}
fn description(path: &[u16]) -> Option<String> {
    unsafe {
        let len = GetFileVersionInfoSizeW(path.as_ptr(), null_mut());
        if len == 0 || len > 4_000_000 {
            return None;
        }
        let mut data = vec![0u32; (len as usize).div_ceil(4)];
        if GetFileVersionInfoW(path.as_ptr(), 0, len, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let query = |key: &str| {
            let key: Vec<_> = key.encode_utf16().chain([0]).collect();
            let mut out = null_mut();
            let mut len = 0;
            (VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut out, &mut len) != 0
                && !out.is_null())
            .then_some((out.cast::<u16>(), len as usize))
        };
        let (pair, n) = query(r"\VarFileInfo\Translation")?;
        if n < 4 {
            return None;
        }
        let (ptr, n) = query(&format!(
            r"\StringFileInfo\{:04x}{:04x}\FileDescription",
            *pair,
            *pair.add(1)
        ))?;
        Some(
            String::from_utf16_lossy(std::slice::from_raw_parts(ptr, n))
                .trim_end_matches('\0')
                .to_owned(),
        )
        .filter(|s| !s.is_empty())
    }
}
pub fn app_info(t: SelectionTarget) -> Option<ForegroundAppInfo> {
    let hwnd = t.window as HWND;
    if t.pid == 0 || t.pid == std::process::id() || target(hwnd) != t {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, t.pid);
        if handle.is_null() {
            return None;
        }
        let mut path = vec![0u16; 32768];
        let mut n = path.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut n);
        CloseHandle(handle);
        if ok == 0 || n as usize >= path.len() {
            return None;
        }
        path.truncate(n as usize + 1);
        let image = String::from_utf16_lossy(&path[..n as usize]);
        let process_name = std::path::Path::new(&image)
            .file_stem()?
            .to_string_lossy()
            .into_owned();
        let mut title = vec![0; GetWindowTextLengthW(hwnd).clamp(0, 32767) as usize + 1];
        let len = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        Some(ForegroundAppInfo {
            pid: t.pid,
            display_name: display_name(&image, &path, &process_name),
            process_name,
            window_title: String::from_utf16_lossy(&title[..len as usize]),
        })
    }
}
pub fn list_running_visible_apps() -> Result<Vec<ForegroundAppInfo>, PlatformError> {
    unsafe extern "system" fn visit(hwnd: HWND, data: isize) -> i32 {
        unsafe {
            let mut cloaked = 0u32;
            if IsWindowVisible(hwnd) != 0
                && DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED as _,
                    (&mut cloaked as *mut u32).cast(),
                    4,
                ) >= 0
                && cloaked == 0
                && let Some(app) = app_info(target(hwnd))
                && !app.window_title.is_empty()
            {
                (&mut *(data as *mut Vec<ForegroundAppInfo>)).push(app);
            }
            1
        }
    }
    let mut apps = Vec::<ForegroundAppInfo>::new();
    unsafe { SetLastError(0) };
    if unsafe { EnumWindows(Some(visit), (&mut apps as *mut _) as isize) } == 0
        && unsafe { GetLastError() } != 0
    {
        return Err(PlatformError::Unavailable("无法列出运行中的应用"));
    }
    apps.sort_by_cached_key(|a| a.process_name.to_lowercase());
    apps.dedup_by(|a, b| a.process_name.eq_ignore_ascii_case(&b.process_name));
    Ok(apps)
}
pub fn clamp_popup_to_work_area(x: i32, y: i32, width: u32, height: u32) -> IntPoint {
    let p = IntPoint::new(x, y);
    popup_work_area(p).map_or(p, |work| clamp_to_work_area(p, width, height, work))
}
pub fn popup_work_area(p: IntPoint) -> Option<IntRect> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        let w = info.rcWork;
        Some(IntRect::new(
            w.left,
            w.top,
            w.right - w.left,
            w.bottom - w.top,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_drag_is_stale_as_soon_as_the_next_press_arrives() {
        let focus = SelectionFocus {
            control: SelectionTarget {
                window: 10,
                pid: 42,
            },
            press: PRESS.load(Ordering::SeqCst),
        };
        let sample = SelectionSample {
            target: SelectionTarget { window: 1, pid: 42 },
            point: IntPoint::default(),
            input: SelectionInput::Up { held: false },
            time: Instant::now(),
            clipboard_sequence: 0,
            focus: None,
        };
        assert!(!sample.selection_focus_current(SelectionTriggerMode::HoldModifierDrag));
        assert!(!sample.selection_focus_current(SelectionTriggerMode::AutoOnSelect));
        assert!(sample.selection_focus_current(SelectionTriggerMode::SelectionHoverIcon));
        let hotkey = SelectionSample {
            input: SelectionInput::Hotkey,
            ..sample
        };
        assert!(!hotkey.selection_focus_current(SelectionTriggerMode::SelectThenHotkey));
        assert!(!focus.superseded());
        invalidate_drag();
        assert!(focus.superseded());
    }
}
