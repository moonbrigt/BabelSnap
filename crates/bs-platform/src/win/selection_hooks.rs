use super::selection_apps::{client_target, invalidate_drag, press_generation, target};
use crate::{PlatformError, SelectionCallback, SelectionFocus, SelectionSample, SelectionTarget};
use bs_core::{
    HoldModifier, IntPoint, SelectionSettings, SelectionTriggerMode, selection::SelectionInput,
};
use std::{
    cell::RefCell,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

// Age belongs to each queued endpoint, not the duration of the gesture.
const MAX_ENDPOINT_AGE: Duration = Duration::from_millis(300);

struct Context {
    callback: SelectionCallback,
    modifier: HoldModifier,
    drag_target: Option<SelectionTarget>,
    modifier_down: [Option<bool>; 3],
}
impl Context {
    fn button(
        &mut self,
        message: u32,
        target: SelectionTarget,
        modifier_down: [bool; 3],
    ) -> SelectionInput {
        let held = modifier_down.contains(&true);
        match message {
            WM_LBUTTONDOWN => {
                self.drag_target = Some(target);
                // Preserve the first key-up even if the hook missed its key-down.
                self.modifier_down = modifier_down.map(|down| down.then_some(true));
                SelectionInput::Down { held }
            }
            WM_LBUTTONUP => {
                if self.drag_target.take().is_some() {
                    SelectionInput::Up { held }
                } else {
                    SelectionInput::Interrupted
                }
            }
            _ => {
                self.drag_target = None;
                SelectionInput::OtherButtonDown
            }
        }
    }

    fn modifier_event(
        &mut self,
        key: u16,
        pressed: bool,
    ) -> Option<(SelectionInput, SelectionTarget)> {
        let target = self.drag_target?;
        if key == VK_TAB && pressed {
            // The release could otherwise sample a newly focused sibling
            // control in the same frame, with a fresh press generation.
            self.drag_target = None;
            return None;
        }
        let index = modifier_keys(self.modifier)
            .iter()
            .position(|&vk| vk == key)?;
        if self.modifier_down[index].replace(pressed) == Some(pressed) {
            return None;
        }
        Some((
            SelectionInput::Modifier {
                key: self.modifier,
                pressed,
            },
            target,
        ))
    }
}
enum RawInput {
    Button(u32, [bool; 3]),
    Modifier(u16, bool),
    Copy(u32),
}

struct Event {
    input: RawInput,
    point: IntPoint,
    time: Instant,
    foreground: isize,
    focus: Option<SelectionFocus>,
}

struct Hook {
    sender: mpsc::Sender<Event>,
    modifier: HoldModifier,
    mode: SelectionTriggerMode,
    c_down: bool,
}

impl Hook {
    fn send(&self, input: RawInput, point: IntPoint) {
        let _ = self.sender.send(Event {
            point,
            time: Instant::now(),
            foreground: unsafe { GetForegroundWindow() } as isize,
            // AutoOnSelect has no keyboard hook to notice Tab after mouse-up.
            // Capture only native identity here. Hit testing stays on the resolver.
            focus: if matches!(input, RawInput::Button(WM_LBUTTONUP, _)) {
                SelectionFocus::at_release()
            } else {
                None
            },
            input,
        });
    }
}

thread_local! {static CONTEXT:RefCell<Option<Hook>>=const{RefCell::new(None)};}
fn held(key: u16) -> bool {
    unsafe { GetAsyncKeyState(key as i32) < 0 }
}
fn modifier_keys(modifier: HoldModifier) -> [u16; 3] {
    match modifier {
        HoldModifier::Ctrl => [VK_CONTROL, VK_LCONTROL, VK_RCONTROL],
        HoldModifier::Alt => [VK_MENU, VK_LMENU, VK_RMENU],
        HoldModifier::Shift => [VK_SHIFT, VK_LSHIFT, VK_RSHIFT],
    }
}
impl Context {
    fn endpoint(
        &mut self,
        message: u32,
        pointer: Option<SelectionTarget>,
        down: [bool; 3],
    ) -> (SelectionInput, SelectionTarget) {
        if let Some(pointer) = pointer {
            return (self.button(message, pointer, down), pointer);
        }
        // An invalid down must still retire pending acquisition and click history.
        self.drag_target = None;
        let input = if message == WM_LBUTTONUP {
            SelectionInput::Interrupted
        } else {
            SelectionInput::OtherButtonDown
        };
        (input, SelectionTarget { window: 0, pid: 0 })
    }

    fn release(
        &mut self,
        pointer: Option<SelectionTarget>,
        down: [bool; 3],
        captured: Option<SelectionFocus>,
        current: Option<SelectionFocus>,
    ) -> (SelectionInput, SelectionTarget) {
        let verified = pointer.filter(|_| {
            matches!((captured, current), (Some(a), Some(b)) if a.control == b.control && a.press == b.press)
        });
        self.endpoint(WM_LBUTTONUP, verified, down)
    }

    fn dispatch(&mut self, event: Event) {
        self.resolve(event, Instant::now(), client_target, |foreground| {
            SelectionFocus::capture(target(foreground as HWND), press_generation())
        });
    }

    fn resolve(
        &mut self,
        event: Event,
        now: Instant,
        hit_test: impl FnOnce(IntPoint) -> Option<SelectionTarget>,
        capture: impl FnOnce(isize) -> Option<SelectionFocus>,
    ) {
        let Event {
            input,
            point,
            time,
            foreground,
            focus,
        } = event;
        let mut clipboard_sequence = 0;
        let (input, target) = match input {
            RawInput::Button(message, down) => {
                let pointer = if matches!(message, WM_LBUTTONDOWN | WM_LBUTTONUP)
                    && now.saturating_duration_since(time) < MAX_ENDPOINT_AGE
                {
                    hit_test(point)
                } else {
                    None
                };
                if message == WM_LBUTTONUP {
                    let current = capture(foreground);
                    self.release(pointer, down, focus, current)
                } else {
                    self.endpoint(message, pointer, down)
                }
            }
            RawInput::Modifier(key, pressed) => {
                let Some(event) = self.modifier_event(key, pressed) else {
                    return;
                };
                event
            }
            RawInput::Copy(seq) => {
                clipboard_sequence = seq;
                (SelectionInput::Copy, target(foreground as HWND))
            }
        };
        (self.callback)(SelectionSample {
            target,
            input,
            point,
            time,
            focus,
            clipboard_sequence,
        });
    }
}

unsafe extern "system" fn mouse(code: i32, msg: usize, data: isize) -> isize {
    if code == HC_ACTION as i32
        && matches!(
            msg as u32,
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        let ev = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        CONTEXT.with_borrow_mut(|ctx| {
            if let Some(c) = ctx {
                if msg as u32 != WM_LBUTTONUP {
                    invalidate_drag();
                }
                let down = if c.mode == SelectionTriggerMode::HoldModifierDrag
                    && matches!(msg as u32, WM_LBUTTONDOWN | WM_LBUTTONUP)
                {
                    let [either, left, right] = modifier_keys(c.modifier).map(held);
                    [either && !left && !right, left, right]
                } else {
                    [false; 3]
                };
                c.send(
                    RawInput::Button(msg as u32, down),
                    IntPoint::new(ev.pt.x, ev.pt.y),
                );
            }
        });
    }
    unsafe { CallNextHookEx(null_mut(), code, msg, data) }
}
unsafe extern "system" fn keyboard(code: i32, msg: usize, data: isize) -> isize {
    if code == HC_ACTION as i32 {
        let ev = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        if ev.flags & LLKHF_INJECTED == 0 {
            CONTEXT.with_borrow_mut(|ctx| {
                let Some(c) = ctx else { return };
                let up = matches!(msg as u32, WM_KEYUP | WM_SYSKEYUP);
                let key = ev.vkCode as u16;
                if !up && matches!(key, VK_C | VK_INSERT | VK_X) && held(VK_CONTROL) {
                    super::selection_clipboard::user_copy();
                }
                if !up && key == VK_TAB && c.mode == SelectionTriggerMode::HoldModifierDrag {
                    invalidate_drag();
                }
                let input = match c.mode {
                    SelectionTriggerMode::DoubleCtrlC if key == VK_C => {
                        let first = !c.c_down;
                        c.c_down = !up;
                        if up || !first || !held(VK_CONTROL) || held(VK_MENU) || held(VK_SHIFT) {
                            return;
                        }
                        // The hook lifecycle test can overlap a real key press.
                        RawInput::Copy(if cfg!(test) {
                            0
                        } else {
                            super::selection_clipboard::sequence()
                        })
                    }
                    SelectionTriggerMode::HoldModifierDrag
                        if key == VK_TAB || modifier_keys(c.modifier).contains(&key) =>
                    {
                        RawInput::Modifier(key, !up)
                    }
                    _ => return,
                };
                if let Some(p) = crate::cursor_position() {
                    c.send(input, p);
                }
            });
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, msg, data) }
}
pub(crate) struct Worker {
    tid: u32,
    join: Option<thread::JoinHandle<()>>,
    resolver: Option<thread::JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    pub mouse: bool,
    pub keyboard: bool,
}
impl Worker {
    pub fn start(
        s: &SelectionSettings,
        callback: SelectionCallback,
    ) -> Result<Self, PlatformError> {
        use SelectionTriggerMode::*;
        let mode = s.mode;
        let modifier = s.hold_modifier;
        let need_mouse = matches!(mode, HoldModifierDrag | SelectionHoverIcon | AutoOnSelect);
        let need_key = matches!(mode, HoldModifierDrag | DoubleCtrlC);
        let (sender, events) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let resolver = thread::Builder::new()
            .name("selection-resolver".into())
            .spawn(move || {
                let mut context = Context {
                    callback,
                    modifier,
                    drag_target: None,
                    modifier_down: [None; 3],
                };
                for event in events {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    context.dispatch(event);
                }
            })?;
        let (tx, rx) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name("selection-hooks".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                CONTEXT.set(Some(Hook {
                    sender,
                    modifier,
                    mode,
                    c_down: false,
                }));
                let module = GetModuleHandleW(std::ptr::null());
                let m = if need_mouse {
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0)
                } else {
                    null_mut()
                };
                let k = if need_key {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0)
                } else {
                    null_mut()
                };
                let ok = (!need_mouse || !m.is_null()) && (!need_key || !k.is_null());
                if tx.send(ok.then(|| GetCurrentThreadId())).is_ok() && ok {
                    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if !m.is_null() {
                    UnhookWindowsHookEx(m);
                }
                if !k.is_null() {
                    UnhookWindowsHookEx(k);
                }
                CONTEXT.set(None);
            })?;
        if let Ok(Some(tid)) = rx.recv() {
            Ok(Self {
                tid,
                join: Some(join),
                resolver: Some(resolver),
                stopping,
                mouse: need_mouse,
                keyboard: need_key,
            })
        } else {
            let _ = join.join();
            let _ = resolver.join();
            Err(PlatformError::Unavailable("无法安装划词监听"))
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        unsafe {
            PostThreadMessageW(self.tid, WM_QUIT, 0, 0);
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        if let Some(resolver) = self.resolver.take() {
            let _ = resolver.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::selection::{ForegroundAppInfo, GestureMiss, SelectionTriggerStateMachine};

    #[test]
    fn delayed_first_drag_keeps_preheld_ctrl_and_rejects_stale_endpoints_and_tab() {
        let frame = SelectionTarget { window: 1, pid: 10 };
        let focus = SelectionFocus {
            control: SelectionTarget { window: 2, ..frame },
            press: 7,
        };
        let settings = SelectionSettings::default();
        let app = ForegroundAppInfo {
            pid: frame.pid,
            process_name: "editor".into(),
            ..Default::default()
        };
        for (down_age, up_age, tab, held, expected) in [
            (200, 120, false, true, true),
            (120, 200, false, false, true),
            (290, 25, false, false, true),
            (300, 20, false, true, false),
            (120, 500, false, true, false),
            (200, 120, true, true, false),
        ] {
            let (tx, rx) = mpsc::channel();
            let mut context = Context {
                callback: Arc::new(move |sample| tx.send(sample).unwrap()),
                modifier: HoldModifier::Ctrl,
                drag_target: None,
                modifier_down: [None; 3],
            };
            let start = Instant::now();
            let mut send = |input, x, ms, age| {
                let time = start + Duration::from_millis(ms);
                context.resolve(
                    Event {
                        input,
                        point: IntPoint::new(x, 0),
                        time,
                        foreground: frame.window,
                        focus: Some(focus),
                    },
                    time + Duration::from_millis(age),
                    |_| Some(frame),
                    |_| Some(focus),
                );
            };
            send(
                RawInput::Button(WM_LBUTTONDOWN, [false, true, false]),
                0,
                0,
                down_age,
            );
            if tab {
                send(RawInput::Modifier(VK_TAB, true), 20, 300, 80);
            }
            if !held {
                send(RawInput::Modifier(VK_LCONTROL, false), 30, 310, 70);
            }
            send(
                RawInput::Button(WM_LBUTTONUP, [false, held, false]),
                40,
                400,
                up_age,
            );
            let mut machine = SelectionTriggerStateMachine::default();
            let last = rx
                .try_iter()
                .map(|s| {
                    machine.handle(
                        &settings,
                        &app,
                        s.input,
                        s.point,
                        s.time.duration_since(start).as_millis() as u64,
                    )
                })
                .last()
                .unwrap();
            assert_eq!(matches!(last, Ok(Some(_))), expected);
        }
    }

    #[test]
    fn auto_selection_cannot_rebind_to_a_sibling_after_mouse_up() {
        let frame = SelectionTarget { window: 1, pid: 10 };
        let focus = |window, press| SelectionFocus {
            control: SelectionTarget {
                window,
                pid: frame.pid,
            },
            press,
        };
        let mut c = Context {
            callback: Arc::new(|_| {}),
            modifier: HoldModifier::Ctrl,
            drag_target: None,
            modifier_down: [None; 3],
        };
        let original = Some(focus(2, 7));
        for (release, current) in [
            (original, Some(focus(3, 7))), // Tab to another field, no new mouse press
            (Some(focus(1, 7)), original), // root to child cannot prove identity
            (original, Some(focus(2, 8))),
            (original, None),
            (None, original),
            (None, None),
        ] {
            c.button(WM_LBUTTONDOWN, frame, [false; 3]);
            let (input, _) = c.release(Some(frame), [false; 3], release, current);
            assert_eq!(input, SelectionInput::Interrupted);
            assert!(c.drag_target.is_none());
        }
        c.button(WM_LBUTTONDOWN, frame, [false; 3]);
        assert_eq!(
            c.release(Some(frame), [false; 3], original, original),
            (SelectionInput::Up { held: false }, frame)
        );
    }

    #[test]
    fn either_non_client_endpoint_breaks_the_drag_and_the_next_client_drag_works() {
        let target = SelectionTarget { window: 1, pid: 10 };
        let held = [false, true, false];
        let mut c = Context {
            callback: Arc::new(|_| {}),
            modifier: HoldModifier::Ctrl,
            drag_target: None,
            modifier_down: [None; 3],
        };
        for (start, end) in [(None, Some(target)), (Some(target), None), (None, None)] {
            c.endpoint(WM_LBUTTONDOWN, start, held);
            assert_eq!(
                c.endpoint(WM_LBUTTONUP, end, held).0,
                SelectionInput::Interrupted
            );
            assert!(c.drag_target.is_none());
        }
        c.endpoint(WM_LBUTTONDOWN, Some(target), held);
        assert_eq!(
            c.endpoint(WM_LBUTTONUP, Some(target), held).0,
            SelectionInput::Up { held: true }
        );
    }

    #[test]
    fn a_focus_switch_or_competing_button_during_drag_cannot_retarget_the_release() {
        let target = SelectionTarget { window: 1, pid: 10 };
        let ctrl = [false, true, false];
        let mut c = Context {
            callback: Arc::new(|_| {}),
            modifier: HoldModifier::Ctrl,
            drag_target: None,
            modifier_down: [None; 3],
        };
        for tab in [true, false] {
            c.button(WM_LBUTTONDOWN, target, ctrl);
            if tab {
                assert!(c.modifier_event(VK_TAB, true).is_none());
            } else {
                assert_eq!(
                    c.button(WM_RBUTTONDOWN, target, ctrl),
                    SelectionInput::OtherButtonDown
                );
            }
            assert!(c.modifier_event(VK_LCONTROL, false).is_none());
            assert_eq!(
                c.button(WM_LBUTTONUP, target, ctrl),
                SelectionInput::Interrupted
            );
            for held in [true, false] {
                c.button(WM_LBUTTONDOWN, target, ctrl);
                if !held {
                    assert!(c.modifier_event(VK_LCONTROL, false).is_some());
                }
                assert_eq!(
                    c.button(WM_LBUTTONUP, target, [false, held, false]),
                    SelectionInput::Up { held }
                );
            }
        }
    }

    #[test]
    fn held_modifier_drag_forwards_only_key_transitions() {
        let target = SelectionTarget { window: 1, pid: 10 };
        for modifier in [HoldModifier::Ctrl, HoldModifier::Alt, HoldModifier::Shift] {
            let [_, left, right] = modifier_keys(modifier);
            let mut context = Context {
                callback: Arc::new(|_| {}),
                modifier,
                drag_target: None,
                modifier_down: [None; 3],
            };
            let event = |pressed| {
                Some((
                    SelectionInput::Modifier {
                        key: modifier,
                        pressed,
                    },
                    target,
                ))
            };

            context.button(WM_LBUTTONDOWN, target, [false; 3]);
            assert_eq!(context.modifier_event(left, true), event(true));
            for _ in 0..36 {
                assert!(context.modifier_event(left, true).is_none());
            }
            // Pressing the other physical key while the first is held is a distinct press.
            assert_eq!(context.modifier_event(right, true), event(true));
            assert_eq!(context.modifier_event(left, false), event(false));
            assert!(context.modifier_event(left, false).is_none());
            assert!(context.modifier_event(right, true).is_none());
            assert_eq!(context.modifier_event(right, false), event(false));
            assert_eq!(context.modifier_event(left, true), event(true));
            context.button(WM_LBUTTONUP, target, [false, true, false]);

            // A drag may start with the physical modifier already held.
            assert_eq!(
                context.button(WM_LBUTTONDOWN, target, [false, true, false]),
                SelectionInput::Down { held: true }
            );
            for _ in 0..36 {
                assert!(context.modifier_event(left, true).is_none());
            }
            assert_eq!(context.modifier_event(left, false), event(false));

            context.button(WM_LBUTTONUP, target, [false; 3]);
            context.button(WM_LBUTTONDOWN, target, [false; 3]);
            assert_eq!(context.modifier_event(right, false), event(false));
            assert!(context.modifier_event(right, false).is_none());
        }
    }

    #[test]
    fn modifier_release_between_windows_preserves_drag_and_checks_mouse_endpoints() {
        let a = SelectionTarget { window: 1, pid: 10 };
        let b = SelectionTarget { window: 2, pid: 20 };
        let settings = SelectionSettings {
            blacklisted_processes: vec!["blocked".into()],
            ..Default::default()
        };
        let app = |target: SelectionTarget, blocked: bool| ForegroundAppInfo {
            pid: target.pid,
            process_name: if blocked { "blocked" } else { "editor" }.into(),
            ..Default::default()
        };
        for (down_blocked, up_target, up_blocked) in
            [(false, a, false), (true, a, true), (false, b, true)]
        {
            let mut machine = SelectionTriggerStateMachine::default();
            let mut context = Context {
                callback: Arc::new(|_| {}),
                modifier: HoldModifier::Ctrl,
                drag_target: None,
                modifier_down: [None; 3],
            };
            let down = context.button(WM_LBUTTONDOWN, a, [false, true, false]);
            let start = machine.handle(
                &settings,
                &app(a, down_blocked),
                down,
                IntPoint::new(0, 0),
                0,
            );
            assert_eq!(
                start,
                if down_blocked {
                    Err(GestureMiss::Blocked)
                } else {
                    Ok(None)
                }
            );

            // At x=30 the pointer is over B. The keyboard event carries A's identity.
            let (release, target) = context.modifier_event(VK_LCONTROL, false).unwrap();
            assert_eq!(target, a);
            let _ = machine.handle(
                &settings,
                &app(target, down_blocked),
                release,
                IntPoint::new(30, 0),
                40,
            );

            let up = context.button(WM_LBUTTONUP, up_target, [false; 3]);
            let action = machine.handle(
                &settings,
                &app(up_target, up_blocked),
                up,
                IntPoint::new(40, 0),
                60,
            );
            if up_blocked {
                assert_eq!(action, Err(GestureMiss::Blocked));
            } else {
                assert!(action.unwrap().is_some());
            }
            assert!(context.modifier_event(VK_LCONTROL, true).is_none());
        }
    }
}
