use super::selection_apps::{foreground_target, invalidate_drag, sample, target};
use crate::{PlatformError, SelectionCallback, SelectionTarget};
use bs_core::{
    HoldModifier, IntPoint, SelectionSettings, SelectionTriggerMode, selection::SelectionInput,
};
use std::{cell::RefCell, ptr::null_mut, sync::mpsc, thread};
use windows_sys::Win32::{
    Foundation::POINT,
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

struct Context {
    callback: SelectionCallback,
    modifier: HoldModifier,
    mode: SelectionTriggerMode,
    c_down: bool,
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
thread_local! {static CONTEXT:RefCell<Option<Context>>=const{RefCell::new(None)};}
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
fn mouse_target(pt: POINT) -> SelectionTarget {
    let pointer = target(unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) });
    if pointer.window == 0 || pointer.pid == 0 {
        return foreground_target();
    }
    pointer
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
                let target = mouse_target(ev.pt);
                let down = if c.mode == SelectionTriggerMode::HoldModifierDrag
                    && matches!(msg as u32, WM_LBUTTONDOWN | WM_LBUTTONUP)
                {
                    let [either, left, right] = modifier_keys(c.modifier).map(held);
                    [either && !left && !right, left, right]
                } else {
                    [false; 3]
                };
                let input = c.button(msg as u32, target, down);
                (c.callback)(sample(target, input, IntPoint::new(ev.pt.x, ev.pt.y)));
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
                if !up && key == VK_TAB && c.mode == SelectionTriggerMode::HoldModifierDrag {
                    invalidate_drag();
                }
                let (input, target) = match c.mode {
                    SelectionTriggerMode::DoubleCtrlC if key == VK_C => {
                        let first = !c.c_down;
                        c.c_down = !up;
                        if up || !first || !held(VK_CONTROL) || held(VK_MENU) || held(VK_SHIFT) {
                            return;
                        }
                        (SelectionInput::Copy, foreground_target())
                    }
                    SelectionTriggerMode::HoldModifierDrag => {
                        let Some(event) = c.modifier_event(key, !up) else {
                            return;
                        };
                        event
                    }
                    _ => return,
                };
                if let Some(p) = crate::cursor_position() {
                    (c.callback)(sample(target, input, p));
                }
            });
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, msg, data) }
}
pub(crate) struct Worker {
    tid: u32,
    join: Option<thread::JoinHandle<()>>,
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
        let (tx, rx) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name("selection-hooks".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                CONTEXT.set(Some(Context {
                    callback,
                    modifier,
                    mode,
                    c_down: false,
                    drag_target: None,
                    modifier_down: [None; 3],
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
                mouse: need_mouse,
                keyboard: need_key,
            })
        } else {
            let _ = join.join();
            Err(PlatformError::Unavailable("无法安装划词监听"))
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.tid, WM_QUIT, 0, 0);
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::selection::{ForegroundAppInfo, GestureMiss, SelectionTriggerStateMachine};
    use std::sync::Arc;

    #[test]
    fn a_focus_switch_or_competing_button_during_drag_cannot_retarget_the_release() {
        let target = SelectionTarget { window: 1, pid: 10 };
        let ctrl = [false, true, false];
        let mut c = Context {
            callback: Arc::new(|_| {}),
            modifier: HoldModifier::Ctrl,
            mode: SelectionTriggerMode::HoldModifierDrag,
            c_down: false,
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
                mode: SelectionTriggerMode::HoldModifierDrag,
                c_down: false,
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
                mode: SelectionTriggerMode::HoldModifierDrag,
                c_down: false,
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
