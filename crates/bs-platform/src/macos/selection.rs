use super::{
    capture::{CGEventGetLocation, displays},
    hotkey::{self, CGEventGetFlags, CGEventGetIntegerValueField, KEY_DOWN, MODIFIERS, Tap},
    objc::*,
};
use crate::{
    PlatformError, SelectionCallback, SelectionSample, SelectionTarget, clamp_to_work_area,
    macos_common::{ALT, CMD, CTRL, SHIFT, secure_subrole},
};
use bs_core::{
    HoldModifier, IntPoint, IntRect, SelectionSettings, SelectionTriggerMode,
    selection::{ForegroundAppInfo, SelectionInput},
};
use std::time::Instant;
type Result<T> = std::result::Result<T, PlatformError>;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> Id;
    fn AXUIElementCopyAttributeValue(element: Id, key: Id, value: *mut Id) -> i32;
    fn AXUIElementGetPid(element: Id, pid: *mut i32) -> i32;
    fn AXUIElementGetTypeID() -> usize;
}
unsafe extern "C" {
    fn CFStringGetTypeID() -> usize;
    fn CFGetTypeID(value: Id) -> usize;
    fn CFEqual(a: Id, b: Id) -> u8;
}
unsafe fn workspace() -> Id {
    unsafe { msg!(class(c"NSWorkspace"), c"sharedWorkspace"; Id) }
}
unsafe fn target(app: Id) -> Option<SelectionTarget> {
    unsafe {
        if app.is_null() || msg!(app, c"activationPolicy"; isize) != 0 {
            return None;
        }
        let pid = u32::try_from(msg!(app, c"processIdentifier"; i32)).ok()?;
        (pid != 0 && pid != std::process::id()).then_some(SelectionTarget {
            pid,
            window: pid as isize,
        })
    }
}
unsafe fn foreground() -> Option<SelectionTarget> {
    unsafe { target(msg!(workspace(), c"frontmostApplication"; Id)) }
}
unsafe fn info(app: Id) -> Option<ForegroundAppInfo> {
    unsafe {
        let pid = target(app)?.pid;
        let display_name = rust_string(msg!(app, c"localizedName"; Id))?;
        let process_name =
            rust_string(msg!(app, c"bundleIdentifier"; Id)).unwrap_or_else(|| display_name.clone());
        Some(ForegroundAppInfo {
            pid,
            process_name,
            display_name,
            window_title: String::new(),
        })
    }
}
pub fn app_info(t: SelectionTarget) -> Option<ForegroundAppInfo> {
    let _pool = Pool::new();
    unsafe {
        let app = msg!(class(c"NSRunningApplication"), c"runningApplicationWithProcessIdentifier:", i32::try_from(t.pid).ok()? => i32; Id);
        (target(app) == Some(t)).then(|| info(app)).flatten()
    }
}
pub fn list_running_visible_apps() -> Result<Vec<ForegroundAppInfo>> {
    let _pool = Pool::new();
    unsafe {
        let apps = msg!(workspace(), c"runningApplications"; Id);
        let mut visible: Vec<_> = (0..msg!(apps, c"count"; usize))
            .filter_map(|i| info(msg!(apps, c"objectAtIndex:", i => usize; Id)))
            .collect();
        visible.sort_by(|a, b| a.display_name.cmp(&b.display_name));
        Ok(visible)
    }
}
pub fn popup_work_area(p: IntPoint) -> Option<IntRect> {
    let monitor = displays().ok()?.into_iter().find(|r| r.contains(p))?;
    // NSScreen.visibleFrame excludes the menu bar and Dock. Its origin is at the
    // bottom left. Match by display ID, then convert within that screen.
    if unsafe { libc::pthread_main_np() } == 0 {
        return Some(monitor);
    }
    let _pool = Pool::new();
    unsafe {
        let list = msg!(class(c"NSScreen"), c"screens"; Id);
        for i in 0..msg!(list, c"count"; usize) {
            let screen = msg!(list, c"objectAtIndex:", i => usize; Id);
            let desc = msg!(screen, c"deviceDescription"; Id);
            let number = msg!(desc, c"objectForKey:", string("NSScreenNumber") => Id; Id);
            if number.is_null()
                || super::capture::bounds(msg!(number, c"unsignedIntValue"; u32)) != monitor
            {
                continue;
            }
            let frame = rect_message(screen, c"frame");
            let visible = rect_message(screen, c"visibleFrame");
            return crate::macos_common::work_area(
                monitor,
                [frame.origin.x, frame.origin.y, frame.size.height],
                [
                    visible.origin.x,
                    visible.origin.y,
                    visible.size.width,
                    visible.size.height,
                ],
            )
            .or(Some(monitor));
        }
    }
    Some(monitor)
}
pub fn clamp_popup_to_work_area(x: i32, y: i32, w: u32, h: u32) -> IntPoint {
    let p = IntPoint::new(x, y);
    popup_work_area(p).map_or(p, |area| clamp_to_work_area(p, w, h, area))
}
unsafe fn board() -> Id {
    unsafe { msg!(class(c"NSPasteboard"), c"generalPasteboard"; Id) }
}
unsafe fn sequence(pb: Id) -> u32 {
    unsafe { msg!(pb, c"changeCount"; isize) as u32 }
}
unsafe fn sample(input: SelectionInput, point: IntPoint) -> Option<SelectionSample> {
    unsafe {
        Some(SelectionSample {
            target: foreground()?,
            input,
            point,
            time: Instant::now(),
            clipboard_sequence: if input == SelectionInput::Copy {
                sequence(board())
            } else {
                0
            },
        })
    }
}
pub fn foreground_sample() -> Option<SelectionSample> {
    let _pool = Pool::new();
    unsafe { sample(SelectionInput::Hotkey, super::cursor_position()?) }
}
pub(crate) struct Listener {
    _tap: Tap,
    pub mouse: bool,
    pub keyboard: bool,
}
impl Listener {
    pub(crate) fn start(s: &SelectionSettings, callback: SelectionCallback) -> Result<Self> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(hotkey::PERMISSION);
        }
        let copy = s.mode == SelectionTriggerMode::DoubleCtrlC;
        let hold = s.mode == SelectionTriggerMode::HoldModifierDrag;
        let modifier = s.hold_modifier;
        let flag = match modifier {
            HoldModifier::Ctrl => CTRL,
            HoldModifier::Alt => ALT,
            HoldModifier::Shift => SHIFT,
        };
        let mask = if copy {
            1 << KEY_DOWN
        } else {
            (1 << 1) | (1 << 2) | (1 << 3) | (1 << 25) | if hold { 1 << 12 } else { 0 }
        };
        let tap = Tap::listen(
            mask,
            Box::new(move |kind, event| unsafe {
                let flags = CGEventGetFlags(event);
                let key = || CGEventGetIntegerValueField(event, 9);
                let input = match kind {
                    1 => SelectionInput::Down {
                        held: flags & flag != 0,
                    },
                    2 => SelectionInput::Up {
                        held: flags & flag != 0,
                    },
                    3 | 25 => SelectionInput::OtherButtonDown,
                    12 if matches!(
                        (modifier, key()),
                        (HoldModifier::Ctrl, 59 | 62)
                            | (HoldModifier::Shift, 56 | 60)
                            | (HoldModifier::Alt, 58 | 61)
                    ) =>
                    {
                        SelectionInput::Modifier {
                            key: modifier,
                            pressed: flags & flag != 0,
                        }
                    }
                    KEY_DOWN
                        if key() == 8
                            && matches!(flags & MODIFIERS, CMD | CTRL)
                            && CGEventGetIntegerValueField(event, 8) == 0 =>
                    {
                        SelectionInput::Copy
                    }
                    _ => return,
                };
                let p = CGEventGetLocation(event);
                if let Some(s) =
                    sample(input, IntPoint::new(p.x.floor() as i32, p.y.floor() as i32))
                {
                    callback(s)
                }
            }),
        )?;
        Ok(Self {
            _tap: tap,
            mouse: !copy,
            keyboard: copy || hold,
        })
    }
}
unsafe fn attribute(element: Id, name: &str) -> Result<Option<Cf>> {
    unsafe {
        let mut value = NIL;
        match AXUIElementCopyAttributeValue(element, string(name), &mut value) {
            0 => Ok(Cf::take(value)),
            -25205 | -25212 => Ok(None), // unsupported attribute / absent value
            _ => Err(PlatformError::Unavailable(
                "无法安全读取辅助功能焦点，请检查 BabelSnap 辅助功能权限",
            )),
        }
    }
}
unsafe fn ax_string(element: Id, name: &str) -> Result<Option<String>> {
    unsafe {
        let Some(value) = attribute(element, name)? else {
            return Ok(None);
        };
        if CFGetTypeID(value.id()) != CFStringGetTypeID() {
            return Err(PlatformError::SelectionProtected);
        }
        rust_string(value.id())
            .map(Some)
            .ok_or(PlatformError::Unavailable("选中文字过长或无法读取"))
    }
}
unsafe fn focus(system: Id, t: SelectionTarget) -> Result<Option<Cf>> {
    unsafe {
        if foreground() != Some(t) {
            return Ok(None);
        }
        let Some(element) = attribute(system, "AXFocusedUIElement")? else {
            return Ok(None);
        };
        let mut pid = 0;
        if CFGetTypeID(element.id()) != AXUIElementGetTypeID()
            || AXUIElementGetPid(element.id(), &mut pid) != 0
            || u32::try_from(pid) != Ok(t.pid)
        {
            return Ok(None);
        }
        if ax_string(element.id(), "AXRole")?.is_none() {
            return Ok(None);
        }
        if ax_string(element.id(), "AXSubrole")?
            .as_deref()
            .is_some_and(secure_subrole)
        {
            return Err(PlatformError::SelectionProtected);
        }
        Ok(Some(element))
    }
}
pub fn acquire_selected_text(
    s: SelectionSample,
    direct: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    if cancel() {
        return Ok(None);
    }
    let _pool = Pool::new();
    unsafe {
        if !AXIsProcessTrusted() {
            return Err(hotkey::PERMISSION);
        }
        let system = Cf::take(AXUIElementCreateSystemWide()).ok_or(hotkey::PERMISSION)?;
        let Some(initial) = focus(system.id(), s.target)? else {
            return Ok(None);
        };
        let safe = || -> Result<bool> {
            Ok(!cancel()
                && focus(system.id(), s.target)?
                    .is_some_and(|e| CFEqual(e.id(), initial.id()) != 0))
        };
        if let Some(text) =
            ax_string(initial.id(), "AXSelectedText")?.filter(|s| !s.trim().is_empty())
        {
            return Ok(safe()?.then_some(text));
        }
        clipboard_text(s, direct, &safe)
    }
}
unsafe fn clipboard_text(
    s: SelectionSample,
    direct: bool,
    safe: &dyn Fn() -> Result<bool>,
) -> Result<Option<String>> {
    if !direct {
        return Ok(None);
    }
    unsafe {
        let pb = board();
        while s.time.elapsed() < std::time::Duration::from_millis(500) && safe()? {
            let seq = sequence(pb);
            if seq == s.clipboard_sequence.wrapping_add(1) {
                let text = rust_string(
                    msg!(pb, c"stringForType:", string("public.utf8-plain-text") => Id; Id),
                );
                return Ok(if safe()? && sequence(pb) == seq {
                    text
                } else {
                    None
                });
            }
            if seq != s.clipboard_sequence {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(None)
    }
}
