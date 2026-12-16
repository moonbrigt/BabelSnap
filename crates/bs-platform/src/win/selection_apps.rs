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
    System::Threading::*,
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

fn foreground_focus_hwnd() -> HWND {
    // A foreground queue can briefly be unavailable during activation.
    // Retry the state query in place, never bind a missing release to a later event.
    for _ in 0..2 {
        let hwnd = query_focus();
        if !hwnd.is_null() {
            return hwnd;
        }
    }
    null_mut()
}

fn query_focus() -> HWND {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as _,
        ..Default::default()
    };
    // Thread id zero queries the foreground input queue, including hosted
    // controls. This is a state query, not a message to the target window.
    if unsafe { GetGUIThreadInfo(0, &mut info) } == 0 {
        return null_mut();
    }
    info.hwndFocus
}

pub(super) fn focused_hwnd(root: SelectionTarget) -> HWND {
    let hwnd = foreground_focus_hwnd();
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != root.window as HWND {
        return null_mut();
    }
    hwnd
}

pub(super) fn press_generation() -> u64 {
    PRESS.load(Ordering::SeqCst)
}

pub(super) fn class_name(hwnd: HWND) -> String {
    let mut name = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
    String::from_utf16_lossy(&name[..n as usize]).to_ascii_lowercase()
}

impl Default for SelectionFocus {
    fn default() -> Self {
        Self {
            control: SelectionTarget { window: 0, pid: 0 },
            press: u64::MAX,
        }
    }
}

impl SelectionFocus {
    pub(super) fn at_release() -> Self {
        Self {
            press: press_generation(),
            control: target(foreground_focus_hwnd()),
        }
    }

    pub(super) fn superseded(self) -> bool {
        self.press != PRESS.load(Ordering::SeqCst)
    }
}

impl SelectionSample {
    /// Keep the original document, but start a new press generation at
    /// the icon click. A further click supersedes the queued acquisition.
    pub fn at_hover_click(mut self) -> Self {
        self.focus = Some(SelectionFocus {
            press: press_generation(),
            ..Default::default()
        });
        self
    }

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

    pub(super) fn focus_issue(self, mode: SelectionTriggerMode) -> Option<&'static str> {
        if mode == SelectionTriggerMode::SelectionHoverIcon {
            return self.focus.filter(|f| f.superseded()).map(|_| "superseded");
        }
        if !self.requires_immediate_focus(mode) {
            return None;
        }
        let focus = self.focus?;
        if focus.superseded() {
            return Some("superseded");
        }
        // A browser can swap child HWNDs on mouse-up. Only bind a known
        // native EDIT range or a passive auto-selection to its original control.
        if focus.control.pid != 0
            && (mode == SelectionTriggerMode::AutoOnSelect
                || class_name(focus.control.window as HWND) == "edit")
            && target(focused_hwnd(self.target)) != focus.control
        {
            return Some("native_focus_changed");
        }
        None
    }

    pub fn selection_focus_current(self, mode: SelectionTriggerMode) -> bool {
        (!self.requires_immediate_focus(mode) || still_foreground(self.target))
            && self.focus_issue(mode).is_none()
    }
}

pub fn foreground_sample() -> Option<SelectionSample> {
    let target = foreground_target();
    Some(SelectionSample {
        target,
        input: SelectionInput::Hotkey,
        point: crate::cursor_position()?,
        time: Instant::now(),
        focus: Some(SelectionFocus::at_release()),
        clipboard_sequence: 0,
    })
}

fn pack_point(point: IntPoint) -> Option<isize> {
    let x = i16::try_from(point.x).ok()? as u16;
    let y = i16::try_from(point.y).ok()? as u16;
    Some((u32::from(x) | (u32::from(y) << 16)) as isize)
}

fn client_hit(hit: Option<usize>) -> bool {
    hit == Some(HTCLIENT as usize)
}

fn hit_test(hwnd: HWND, point: isize) -> Option<usize> {
    let mut result = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NCHITTEST,
            0,
            point,
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            // Allow a busy client one frame of extra scheduling time. Both
            // child and frame must still explicitly answer HTCLIENT.
            50,
            &mut result,
        )
    };
    (ok != 0).then_some(result)
}

// Called only by the resolver. A client child can have its own border or
// scrollbar, and a custom frame can draw caption controls over client content.
pub(super) fn client_target(point: IntPoint) -> Option<SelectionTarget> {
    let packed = pack_point(point)?;
    let child = unsafe {
        WindowFromPoint(POINT {
            x: point.x,
            y: point.y,
        })
    };
    if child.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(child, GA_ROOT) };
    let frame = target(root);
    if frame.pid == 0 || frame.pid == std::process::id() {
        return None;
    }
    let mut name = [0u16; 64];
    let len = unsafe { GetClassNameW(child, name.as_mut_ptr(), name.len() as i32) };
    if len <= 0
        || matches!(
            String::from_utf16_lossy(&name[..len as usize])
                .to_ascii_lowercase()
                .as_str(),
            "scrollbar" | "button" | "msctls_trackbar32" | "sysheader32" | "toolbarwindow32"
        )
        || !client_hit(hit_test(child, packed))
        || (root != child && !client_hit(hit_test(root, packed)))
    {
        return None;
    }
    (target(root) == frame).then_some(frame)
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
    fn only_client_hits_count_and_signed_monitor_coordinates_survive() {
        for hit in [
            HTCAPTION,
            HTSYSMENU,
            HTMINBUTTON,
            HTMAXBUTTON,
            HTCLOSE,
            HTMENU,
            HTHSCROLL,
            HTVSCROLL,
            HTBORDER,
            HTNOWHERE,
        ]
        .into_iter()
        .chain(HTLEFT..=HTBOTTOMRIGHT)
        {
            assert!(!client_hit(Some(hit as usize)));
        }
        assert!(!client_hit(None));
        assert!(!client_hit(Some(usize::MAX)));
        assert!(client_hit(Some(HTCLIENT as usize)));
        assert_eq!(
            pack_point(IntPoint::new(-2, -3)),
            Some(0xfffd_fffeu32 as isize)
        );
        assert!(pack_point(IntPoint::new(32768, 5)).is_none());
    }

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
        let hover = sample.at_hover_click();
        assert_eq!(hover.target, sample.target);
        assert!(hover.selection_focus_current(SelectionTriggerMode::SelectionHoverIcon));
        invalidate_drag();
        assert!(!hover.selection_focus_current(SelectionTriggerMode::SelectionHoverIcon));
        assert!(focus.superseded());
    }
}
