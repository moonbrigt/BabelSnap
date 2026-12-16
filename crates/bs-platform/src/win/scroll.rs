use crate::{PlatformBundle, PlatformError, ScrollInjector};
use bs_core::{IntPoint, IntRect};
use std::{cell::Cell, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

// Only the system wheel dispatched by a long capture carries this tag. Touchpad
// drivers and accessibility tools may also inject events and must take priority.
const AUTOMATIC_WHEEL: usize = 0x4253_5748;
thread_local! {
    static LISTENING: Cell<Option<IntRect>> = const { Cell::new(None) };
    static TAKEN_OVER: Cell<bool> = const { Cell::new(false) };
    static RELEASE_CURSOR: Cell<bool> = const { Cell::new(false) };
    static FOREGROUND: Cell<HWND> = const { Cell::new(null_mut()) };
    static PENDING_WHEEL: Cell<Option<(ScrollTarget, IntPoint)>> = const { Cell::new(None) };
}

fn automatic_wheel(event: &MSLLHOOKSTRUCT) -> bool {
    event.flags & LLMHF_INJECTED != 0 && event.dwExtraInfo == AUTOMATIC_WHEEL
}

fn manual_wheel(region: IntRect, event: &MSLLHOOKSTRUCT) -> bool {
    region.contains(IntPoint::new(event.pt.x, event.pt.y)) && !automatic_wheel(event)
}

// Accept a tagged wheel only at the exact point already approved by the
// pane and obstruction checks. The hook consumes that permission once.
fn swallow_wheel(
    region: IntRect,
    event: &MSLLHOOKSTRUCT,
    hit: impl FnOnce(IntPoint) -> HWND,
    foreground: impl FnOnce() -> HWND,
    follows_pointer: impl FnOnce() -> bool,
) -> bool {
    let automatic = automatic_wheel(event);
    if automatic {
        let point = IntPoint::new(event.pt.x, event.pt.y);
        if let Some((target, approved)) = PENDING_WHEEL.take()
            && !TAKEN_OVER.get()
            && point == approved
            && region.contains(point)
            && FOREGROUND.with(|history| {
                let root = hit(point);
                let focus = target.required_focus(history, foreground(), follows_pointer);
                target.check_target(root, focus).is_ok()
            })
        {
            return false;
        }
    } else if !manual_wheel(region, event) {
        return false;
    }
    TAKEN_OVER.set(true);
    RELEASE_CURSOR.set(true);
    automatic
}

unsafe extern "system" fn wheel_hook(code: i32, message: usize, data: isize) -> isize {
    if code == HC_ACTION as i32
        && matches!(message as u32, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
        && let Some(region) = LISTENING.get()
        // SAFETY: HC_ACTION in WH_MOUSE_LL supplies an MSLLHOOKSTRUCT until return.
        && swallow_wheel(region, unsafe { &*(data as *const MSLLHOOKSTRUCT) },
            |point| root(hit_window(point)), foreground_root, wheel_follows_pointer)
    {
        return 1;
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

/// Thread-local, non-blocking wheel observation scoped to a single automatic run.
/// Dropped before opening a dialog, returning to manual mode or closing the host.
pub struct WheelTakeover {
    hook: HHOOK,
    cursor: CursorPark,
}
impl WheelTakeover {
    pub fn watch(region: IntRect) -> Option<Self> {
        if region.is_empty() || LISTENING.get().is_some() {
            return None;
        }
        let cursor = CursorPark::new(physical_cursor()?);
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
        RELEASE_CURSOR.set(false);
        FOREGROUND.set(foreground_root());
        LISTENING.set(Some(region));
        Some(Self { hook, cursor })
    }
    pub fn requested(&self) -> bool {
        TAKEN_OVER.get() || foreground_root() != FOREGROUND.get()
    }

    /// Focus may settle back on the selected pane after the overlay closes.
    /// Once it does, switching away (even to the original app) interrupts.
    pub fn requested_for(&self, target: ScrollTarget) -> bool {
        if FOREGROUND.with(|history| target.switched_away(history, foreground_root())) {
            TAKEN_OVER.set(true);
        }
        TAKEN_OVER.get()
    }

    pub fn moved_from(anchor: IntPoint, point: IntPoint) -> bool {
        let dx = anchor.x.abs_diff(point.x);
        let dy = anchor.y.abs_diff(point.y);
        dx > 8 || dy > 8 || dx * dx + dy * dy > 64
    }

    pub fn pointer_moved(&self) -> bool {
        self.cursor.check(physical_cursor()).is_err()
    }

    pub fn post_wheel(
        &self,
        target: ScrollTarget,
        point: IntPoint,
        delta: i32,
    ) -> Result<(), ScrollWheelError> {
        target.post_checked(point, delta, || {
            self.pointer_moved() || self.requested_for(target)
        })
    }

    /// A real move needs a separate message-loop turn before the impulse.
    pub fn park_for_wheel(
        &self,
        target: ScrollTarget,
        point: IntPoint,
    ) -> Result<bool, ScrollWheelError> {
        let focus = FOREGROUND.with(|history| {
            target.required_focus(history, foreground_root(), wheel_follows_pointer)
        });
        target.check_target(root(hit_window(point)), focus)?;
        self.cursor
            .park(physical_cursor(), point, move_and_read_cursor)
    }

    /// Use the same foreground history for polling and the final SendInput gate.
    pub fn inject_wheel(
        &self,
        target: ScrollTarget,
        point: IntPoint,
        delta: i32,
    ) -> Result<(), ScrollWheelError> {
        self.park_for_wheel(target, point)?;
        self.inject_parked(target, delta, |_| true)
    }

    pub fn inject_parked(
        &self,
        target: ScrollTarget,
        delta: i32,
        allowed: impl FnOnce(IntPoint) -> bool,
    ) -> Result<(), ScrollWheelError> {
        let actual = self.cursor.checked_target(physical_cursor(), allowed)?;
        target.send_at_cursor(actual, delta)
    }
}
impl Drop for WheelTakeover {
    fn drop(&mut self) {
        LISTENING.set(None);
        unsafe { UnhookWindowsHookEx(self.hook) };
        PENDING_WHEEL.set(None);
        self.cursor.finish(physical_cursor(), set_cursor);
        TAKEN_OVER.set(false);
        RELEASE_CURSOR.set(false);
        FOREGROUND.set(null_mut());
    }
}

// The wheel hook and captured pane are in physical desktop pixels. Keep
// the park, ownership check and restore in that same coordinate space,
// independent of the calling thread's DPI awareness.
fn physical_cursor() -> Option<IntPoint> {
    let mut p = POINT::default();
    (unsafe { GetPhysicalCursorPos(&mut p) } != 0).then_some(IntPoint::new(p.x, p.y))
}

fn set_cursor(point: IntPoint) -> bool {
    unsafe { SetPhysicalCursorPos(point.x, point.y) != 0 }
}

fn move_and_read_cursor(point: IntPoint) -> Result<IntPoint, ScrollWheelError> {
    if !set_cursor(point) {
        return Err(ScrollWheelError::Unavailable);
    }
    let actual = physical_cursor().ok_or(ScrollWheelError::TargetChanged)?;
    if actual != point {
        let mut clip = RECT::default();
        if unsafe { GetClipCursor(&mut clip) } == 0 || !clipped_landing(point, actual, clip) {
            // Do not reclaim a pointer the user moved during SetPhysicalCursorPos.
            return Err(ScrollWheelError::TargetChanged);
        }
    }
    Ok(actual)
}

fn clipped_landing(point: IntPoint, actual: IntPoint, clip: RECT) -> bool {
    clip.left < clip.right
        && clip.top < clip.bottom
        && actual.x == point.x.clamp(clip.left, clip.right - 1)
        && actual.y == point.y.clamp(clip.top, clip.bottom - 1)
}

// The anchor follows successful moves only. Once the user takes the pointer,
// even a return to the same position must not re-arm restoration.
struct CursorPark {
    anchor: Cell<IntPoint>,
    original: Cell<Option<IntPoint>>,
    landed: Cell<bool>,
    released: Cell<bool>,
}

impl CursorPark {
    fn new(start: IntPoint) -> Self {
        Self {
            anchor: Cell::new(start),
            original: Cell::new(None),
            landed: Cell::new(false),
            released: Cell::new(false),
        }
    }

    fn check(&self, current: Option<IntPoint>) -> Result<IntPoint, ScrollWheelError> {
        if !self.released.get()
            && let Some(point) = current
            && !WheelTakeover::moved_from(self.anchor.get(), point)
        {
            return Ok(point);
        }
        self.released.set(true);
        Err(ScrollWheelError::TargetChanged)
    }

    fn checked_target(
        &self,
        current: Option<IntPoint>,
        allowed: impl FnOnce(IntPoint) -> bool,
    ) -> Result<IntPoint, ScrollWheelError> {
        let actual = self.check(current)?;
        if self.landed.get()
            && LISTENING
                .get()
                .is_some_and(|region| region.contains(actual))
            && allowed(actual)
        {
            Ok(actual)
        } else {
            Err(ScrollWheelError::TargetChanged)
        }
    }

    fn park(
        &self,
        current: Option<IntPoint>,
        point: IntPoint,
        move_to: impl FnOnce(IntPoint) -> Result<IntPoint, ScrollWheelError>,
    ) -> Result<bool, ScrollWheelError> {
        let current = self.check(current)?;
        if self.landed.get() && self.anchor.get() == point {
            return Ok(false);
        }
        self.landed.set(false);
        let landed = if current == point {
            current
        } else {
            move_to(point).inspect_err(|error| {
                if *error == ScrollWheelError::TargetChanged {
                    self.released.set(true);
                }
            })?
        };
        if self.original.get().is_none() {
            // Posted probes can precede the first real park by hundreds
            // of milliseconds. Tolerated jitter must not move the return
            // address captured when the watch acquired the pointer.
            self.original.set(Some(self.anchor.get()));
        }
        if landed != point {
            // ClipCursor owns the limit. Keep the actual landing for cleanup,
            // but never dispatch the requested wheel at this different point.
            self.anchor.set(landed);
            return Err(ScrollWheelError::Unavailable);
        }
        self.anchor.set(point);
        self.landed.set(true);
        Ok(current != landed)
    }

    fn finish(&self, current: Option<IntPoint>, move_to: impl FnOnce(IntPoint) -> bool) {
        if RELEASE_CURSOR.get() {
            self.released.set(true);
        }
        self.restore(current, move_to);
    }

    fn restore(&self, current: Option<IntPoint>, move_to: impl FnOnce(IntPoint) -> bool) {
        self.landed.set(false);
        if let Some(original) = self.original.take()
            && self.check(current).is_ok()
            && current != Some(original)
        {
            move_to(original);
        }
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
pub struct ScrollTarget {
    window: HWND,
    initial_foreground: HWND,
}

fn foreground_root() -> HWND {
    root(unsafe { GetForegroundWindow() })
}

fn wheel_follows_pointer() -> bool {
    let mut routing = MOUSEWHEEL_ROUTING_FOCUS;
    unsafe {
        SystemParametersInfoW(SPI_GETMOUSEWHEELROUTING, 0, (&raw mut routing).cast(), 0) != 0
            && routing == MOUSEWHEEL_ROUTING_MOUSE_POS
    }
}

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

fn system_wheel_class(name: &str) -> bool {
    const CHROME: &str = "Chrome_WidgetWin_";
    name.get(..CHROME.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(CHROME))
        || name.eq_ignore_ascii_case("MozillaWindowClass")
        || name.eq_ignore_ascii_case("ApplicationFrameWindow")
}

impl ScrollTarget {
    pub fn prefers_system_wheel(self) -> bool {
        let mut name = [0u16; 256];
        let len = unsafe { GetClassNameW(self.window, name.as_mut_ptr(), name.len() as i32) };
        len > 0 && system_wheel_class(&String::from_utf16_lossy(&name[..len as usize]))
    }

    pub fn at(point: IntPoint) -> Option<Self> {
        let root = root(hit_window(point));
        (!root.is_null()).then(|| Self {
            window: root,
            initial_foreground: foreground_root(),
        })
    }

    fn switched_away(self, previous: &Cell<HWND>, current: HWND) -> bool {
        if current == self.window {
            previous.set(current);
        }
        previous.get() != current || (current != self.window && current != self.initial_foreground)
    }

    // Never relax hit testing. Only an unchanged foreground from the original
    // capture is safe when Windows explicitly routes wheels by pointer.
    fn required_focus(
        self,
        foreground: &Cell<HWND>,
        current: HWND,
        follows_pointer: impl FnOnce() -> bool,
    ) -> Option<HWND> {
        if !self.switched_away(foreground, current)
            && current != self.window
            && !current.is_null()
            && follows_pointer()
        {
            None
        } else {
            Some(current)
        }
    }

    fn check_target(
        self,
        hit_root: HWND,
        foreground_root: Option<HWND>,
    ) -> Result<(), ScrollWheelError> {
        if (LISTENING.get().is_some() && TAKEN_OVER.get())
            || hit_root != self.window
            || foreground_root.is_some_and(|window| window != self.window)
        {
            return Err(ScrollWheelError::TargetChanged);
        }
        Ok(())
    }

    fn send(
        self,
        hit_root: HWND,
        foreground_root: Option<HWND>,
        wheel: impl FnOnce() -> bool,
    ) -> Result<(), ScrollWheelError> {
        self.check_target(hit_root, foreground_root)?;
        if wheel() {
            Ok(())
        } else {
            Err(ScrollWheelError::Unavailable)
        }
    }

    /// Post to the child under the capture point without moving the pointer.
    pub fn post_wheel(self, target: IntPoint, delta: i32) -> Result<(), ScrollWheelError> {
        self.post_checked(target, delta, || false)
    }

    fn post_checked(
        self,
        target: IntPoint,
        delta: i32,
        interrupted: impl FnOnce() -> bool,
    ) -> Result<(), ScrollWheelError> {
        let coordinates = (u32::from(target.y as u16) << 16) | u32::from(target.x as u16);
        let hwnd = hit_window(target);
        let hit = root(hwnd);
        if interrupted() {
            return Err(ScrollWheelError::TargetChanged);
        }
        self.send(hit, None, || unsafe {
            PostMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                (u32::from(delta as u16) << 16) as usize,
                coordinates as isize,
            ) != 0
        })
    }

    /// A standalone injection owns the cursor for one call only.
    pub fn inject_wheel(self, point: IntPoint, delta: i32) -> Result<(), ScrollWheelError> {
        let watch = WheelTakeover::watch(IntRect::new(point.x, point.y, 1, 1))
            .ok_or(ScrollWheelError::Unavailable)?;
        watch.inject_wheel(self, point, delta)
    }

    fn send_at_cursor(self, actual: IntPoint, delta: i32) -> Result<(), ScrollWheelError> {
        // Recheck the actual hit and focus after parking. Hover popups,
        // cursor clipping and focus changes can all invalidate a safe probe.
        let mut wheel = mouse(MOUSEEVENTF_WHEEL, 0, 0, delta as u32);
        wheel.Anonymous.mi.dwExtraInfo = AUTOMATIC_WHEEL;
        let hit = root(hit_window(actual));
        let focus = FOREGROUND
            .with(|history| self.required_focus(history, foreground_root(), wheel_follows_pointer));
        self.check_target(hit, focus)?;
        if PENDING_WHEEL.get().is_some() {
            return Err(ScrollWheelError::TargetChanged);
        }
        PENDING_WHEEL.set(Some((self, actual)));
        let sent = send_mouse(&[wheel]);
        if !sent {
            PENDING_WHEEL.set(None);
        }
        if TAKEN_OVER.get() {
            Err(ScrollWheelError::TargetChanged)
        } else if !sent {
            Err(ScrollWheelError::Unavailable)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn delivery_hook_rechecks_root_point_foreground_and_takeover_before_passing_one_wheel() {
        let window = std::ptr::without_provenance_mut(1);
        let other = std::ptr::without_provenance_mut(2);
        let target = ScrollTarget {
            window,
            initial_foreground: window,
        };
        let region = IntRect::new(0, 0, 400, 400);
        let approved = IntPoint::new(25, 40);
        LISTENING.set(Some(region));
        FOREGROUND.set(window);
        let deliver = |point: IntPoint, hit, focus| {
            let event = MSLLHOOKSTRUCT {
                pt: POINT {
                    x: point.x,
                    y: point.y,
                },
                flags: LLMHF_INJECTED,
                dwExtraInfo: AUTOMATIC_WHEEL,
                ..Default::default()
            };
            swallow_wheel(
                region,
                &event,
                |p| {
                    assert_eq!(p, point);
                    hit
                },
                || focus,
                || true,
            )
        };
        PENDING_WHEEL.set(Some((target, approved)));
        assert!(!deliver(approved, window, window));
        assert!(!TAKEN_OVER.get());
        assert!(!RELEASE_CURSOR.get());
        assert!(deliver(approved, window, window), "replayed event");
        for (point, hit, focus, interrupted) in [
            (approved, other, window, false),
            (approved, window, other, false),
            (IntPoint::new(26, 40), window, window, false),
            (IntPoint::new(-1, 40), other, other, false),
            (approved, window, window, true),
        ] {
            PENDING_WHEEL.set(Some((target, approved)));
            TAKEN_OVER.set(interrupted);
            RELEASE_CURSOR.set(false);
            assert!(deliver(point, hit, focus));
            assert!(TAKEN_OVER.get());
            assert!(RELEASE_CURSOR.get());
            assert!(PENDING_WHEEL.get().is_none());
        }
        LISTENING.set(None);
        FOREGROUND.set(null_mut());
        TAKEN_OVER.set(false);
        RELEASE_CURSOR.set(false);
    }

    #[test]
    fn manual_hook_passes_user_input_and_keeps_pointer_in_pane_only_on_takeover() {
        let start = IntPoint::new(700, 10);
        let point = IntPoint::new(120, 140);
        let region = IntRect::new(0, 0, 400, 400);
        for manual in [false, true] {
            let cursor = CursorPark::new(start);
            cursor.park(Some(start), point, Ok).unwrap();
            if manual {
                let event = MSLLHOOKSTRUCT {
                    pt: POINT {
                        x: point.x,
                        y: point.y,
                    },
                    ..Default::default()
                };
                assert!(!swallow_wheel(
                    region,
                    &event,
                    |_| panic!("manual hit test"),
                    || panic!("manual focus test"),
                    || panic!("manual routing test")
                ));
            }
            assert_eq!(TAKEN_OVER.get(), manual);
            let mut restored = None;
            cursor.finish(Some(point), |p| {
                restored = Some(p);
                true
            });
            assert_eq!(restored, (!manual).then_some(start));
            assert_eq!(cursor.released.get(), manual);
            TAKEN_OVER.set(false);
            RELEASE_CURSOR.set(false);
        }
    }

    #[test]
    fn clipped_landings_never_arm_dispatch_even_inside_the_jitter_radius() {
        let start = IntPoint::new(25, 30);
        let requested = IntPoint::new(100, 100);
        LISTENING.set(Some(IntRect::new(0, 0, 200, 200)));
        for dx in [1, 8, 9] {
            let actual = IntPoint::new(100 - dx, 100);
            let clip = RECT {
                left: 0,
                top: 0,
                right: actual.x + 1,
                bottom: 200,
            };
            assert!(clipped_landing(requested, actual, clip));
            let park = CursorPark::new(start);
            assert_eq!(
                park.park(Some(start), requested, |_| Ok(actual)),
                Err(ScrollWheelError::Unavailable)
            );
            assert_eq!(
                park.checked_target(Some(actual), |_| true),
                Err(ScrollWheelError::TargetChanged)
            );
            let mut restored = None;
            park.finish(Some(actual), |p| {
                restored = Some(p);
                true
            });
            assert_eq!(restored, Some(start));

            let park = CursorPark::new(start);
            park.park(Some(start), requested, Ok).unwrap();
            assert_eq!(park.checked_target(Some(actual), |_| true).is_ok(), dx <= 8);
        }
        LISTENING.set(None);
    }

    #[test]
    fn clipped_success_uses_the_real_landing_only_for_cleanup() {
        let start = IntPoint::new(25, 30);
        let requested = IntPoint::new(500, 400);
        let landed = IntPoint::new(299, 199);
        let clip = RECT {
            left: 0,
            top: 0,
            right: 300,
            bottom: 200,
        };
        assert!(clipped_landing(requested, landed, clip));
        assert!(!clipped_landing(requested, IntPoint::new(50, 50), clip));
        let cursor = CursorPark::new(start);
        assert_eq!(
            cursor.park(Some(start), requested, |_| Ok(landed)),
            Err(ScrollWheelError::Unavailable)
        );
        assert_eq!(cursor.check(Some(landed)), Ok(landed));
        assert_eq!(cursor.anchor.get(), landed);
        let mut restored = None;
        cursor.finish(Some(landed), |p| {
            restored = Some(p);
            true
        });
        assert_eq!(restored, Some(start));
        let cursor = CursorPark::new(start);
        cursor.park(Some(start), landed, Ok).unwrap();
        assert_eq!(
            cursor.park(Some(landed), requested, |_| Err(
                ScrollWheelError::TargetChanged
            )),
            Err(ScrollWheelError::TargetChanged)
        );
        cursor.finish(Some(landed), |_| panic!("restored over user movement"));
    }

    #[test]
    fn only_composited_root_classes_prefer_system_wheels() {
        for name in [
            "Chrome_WidgetWin_1",
            "chrome_widgetwin_0",
            "CHROME_WIDGETWIN_42",
            "MozillaWindowClass",
            "mozillawindowclass",
            "APPLICATIONFRAMEWINDOW",
        ] {
            assert!(system_wheel_class(name), "{name}");
        }
        for name in [
            "",
            "Chrome_WidgetWin",
            "Chrome_RenderWidgetHostHWND",
            "Notepad",
            "OtherMozillaWindowClass",
            "MozillaWindowClass2",
            "ApplicationFrameWindowChild",
        ] {
            assert!(!system_wheel_class(name), "{name}");
        }
    }

    #[test]
    fn jitter_before_the_first_park_keeps_the_exact_watch_origin() {
        let start = IntPoint::new(-1281, 481);
        let cursor = CursorPark::new(start);
        let point = IntPoint::new(-620, 751);
        cursor
            .park(Some(IntPoint::new(-1279, 481)), point, Ok)
            .unwrap();
        let mut restored = None;
        cursor.finish(Some(point), |p| {
            restored = Some(p);
            true
        });
        assert_eq!(restored, Some(start));

        let cursor = CursorPark::new(start);
        assert_eq!(
            cursor.park(Some(IntPoint::new(-1272, 481)), point, Ok),
            Err(ScrollWheelError::TargetChanged)
        );
        cursor.finish(Some(start), |_| panic!("user took over before the park"));
    }

    #[test]
    fn parked_ticks_and_retargeting_restore_the_first_position_once() {
        let start = IntPoint::new(-380, 20);
        let first = IntPoint::new(80, 70);
        let second = IntPoint::new(120, 150);
        let cursor = CursorPark::new(start);
        let mut moves = Vec::new();
        cursor
            .park(Some(start), first, |p| {
                moves.push(p);
                Ok(p)
            })
            .unwrap();
        for _ in 0..12 {
            assert_eq!(cursor.check(Some(first)), Ok(first));
            cursor
                .park(Some(first), first, |_| panic!("moved during a parked tick"))
                .unwrap();
        }
        cursor
            .park(Some(first), second, |p| {
                moves.push(p);
                Ok(p)
            })
            .unwrap();
        let near = IntPoint::new(second.x + 8, second.y);
        cursor
            .park(Some(near), second, |_| panic!("fought small jitter"))
            .unwrap();
        cursor.restore(Some(near), |p| {
            moves.push(p);
            true
        });
        cursor.restore(Some(second), |_| panic!("restored twice"));
        assert_eq!(moves, [first, second, start]);
    }

    #[test]
    fn leaving_the_park_cancels_retries_and_never_yanks_the_pointer_back() {
        let start = IntPoint::new(120, 10);
        let parked = IntPoint::new(300, 400);
        for moved in [
            Some(IntPoint::new(309, 400)),
            Some(IntPoint::new(306, 406)),
            Some(start),
            None,
        ] {
            let cursor = CursorPark::new(start);
            cursor.park(Some(start), parked, Ok).unwrap();
            assert_eq!(
                cursor.park(moved, start, |_| panic!("reparked after takeover")),
                Err(ScrollWheelError::TargetChanged)
            );
            cursor.restore(Some(parked), |_| panic!("restored after manual takeover"));
            let cursor = CursorPark::new(start);
            cursor.park(Some(start), parked, Ok).unwrap();
            cursor.restore(moved, |_| panic!("moved between polling and drop"));
        }
    }

    #[test]
    fn jitter_cannot_route_input_outside_the_region_or_active_pane() {
        let region = IntRect::new(40, 20, 400, 300);
        let pane = IntRect::new(42, 20, 300, 300);
        let point = IntPoint::new(43, 40);
        let cursor = CursorPark::new(point);
        LISTENING.set(Some(region));
        assert!(
            !cursor
                .park(Some(point), point, |_| panic!("already there"))
                .unwrap()
        );
        for x in [39, 41] {
            let actual = IntPoint::new(x, 40);
            assert_eq!(cursor.check(Some(actual)), Ok(actual));
            assert_eq!(
                cursor.checked_target(Some(actual), |p| pane.contains(p)),
                Err(ScrollWheelError::TargetChanged)
            );
        }
        assert_eq!(
            cursor.checked_target(Some(point), |p| pane.contains(p)),
            Ok(point)
        );
        LISTENING.set(None);
    }

    #[test]
    fn failed_park_does_not_claim_the_target_or_move_on_exit() {
        let start = IntPoint::new(120, 10);
        let cursor = CursorPark::new(start);
        let target = IntPoint::new(0, 80);
        assert_eq!(
            cursor.park(Some(start), target, |_| Err(ScrollWheelError::Unavailable)),
            Err(ScrollWheelError::Unavailable)
        );
        assert_eq!(cursor.check(Some(start)), Ok(start));
        cursor.restore(Some(start), |_| panic!("restored without ownership"));
    }

    #[test]
    fn manual_wheel_between_poll_and_dispatch_vetoes_both_methods() {
        let window = std::ptr::without_provenance_mut(1);
        let target = ScrollTarget {
            window,
            initial_foreground: window,
        };
        let region = IntRect::new(0, 0, 400, 400);
        LISTENING.set(Some(region));
        let event = MSLLHOOKSTRUCT {
            pt: POINT { x: 20, y: 20 },
            ..Default::default()
        };
        TAKEN_OVER.set(manual_wheel(region, &event));
        for focus in [None, Some(window)] {
            assert_eq!(
                target.send(window, focus, || panic!("sent after takeover")),
                Err(ScrollWheelError::TargetChanged)
            );
        }
        LISTENING.set(None);
        TAKEN_OVER.set(false);
    }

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
    fn toolbar_focus_can_settle_on_target_but_foreground_switch_interrupts() {
        let pane = std::ptr::without_provenance_mut(1);
        let initial = std::ptr::without_provenance_mut(2);
        let other = std::ptr::without_provenance_mut(3);
        let target = ScrollTarget {
            window: pane,
            initial_foreground: initial,
        };
        let watch = Cell::new(initial);
        assert!(target.switched_away(&Cell::new(other), other));
        assert!(!target.switched_away(&watch, initial));
        let send = |hit, focus, hover| {
            target.send(hit, target.required_focus(&watch, focus, || hover), || true)
        };
        assert_eq!(send(pane, initial, true), Ok(()));
        for result in [
            send(pane, initial, false),
            send(other, initial, true),
            send(pane, other, true),
            send(pane, null_mut(), true),
        ] {
            assert_eq!(result, Err(ScrollWheelError::TargetChanged));
        }
        assert!(!target.switched_away(&watch, pane));
        assert_eq!(send(pane, pane, false), Ok(()));
        assert!(target.switched_away(&watch, initial));
        assert!(target.switched_away(&watch, other));
    }

    #[test]
    fn returning_to_initial_foreground_between_poll_and_injection_sends_nothing() {
        let pane = std::ptr::without_provenance_mut(1);
        let initial = std::ptr::without_provenance_mut(2);
        let target = ScrollTarget {
            window: pane,
            initial_foreground: initial,
        };
        let watch = Cell::new(initial);
        assert!(!target.switched_away(&watch, pane));
        // The final foreground sample differs from the immediately preceding poll.
        let focus = target.required_focus(&watch, initial, || true);
        let result = target.send(pane, focus, || panic!("sent after a foreground switch"));
        assert_eq!(result, Err(ScrollWheelError::TargetChanged));
    }

    #[test]
    fn changed_hit_or_foreground_sends_zero_wheel_inputs() {
        // Window identity is compared here. The fake handles never reach Win32.
        let selected = std::ptr::without_provenance_mut(1);
        let other = std::ptr::without_provenance_mut(2);
        let target = ScrollTarget {
            window: selected,
            initial_foreground: selected,
        };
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
