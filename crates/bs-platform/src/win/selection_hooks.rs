use super::selection_apps::{foreground_target, sample, target};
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
}
thread_local! {static CONTEXT:RefCell<Option<Context>>=const{RefCell::new(None)};}
fn held(key: u16) -> bool {
    unsafe { GetAsyncKeyState(key as i32) < 0 }
}
fn vk(m: HoldModifier) -> u16 {
    match m {
        HoldModifier::Ctrl => VK_CONTROL,
        HoldModifier::Alt => VK_MENU,
        HoldModifier::Shift => VK_SHIFT,
    }
}
fn mouse_target(msg: u32, pt: POINT) -> SelectionTarget {
    if msg == WM_LBUTTONUP {
        let foreground = foreground_target();
        if foreground.window != 0 && foreground.pid != 0 && foreground.pid != std::process::id() {
            return foreground;
        }
    }
    target(unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) })
}

unsafe extern "system" fn mouse(code: i32, msg: usize, data: isize) -> isize {
    if code == HC_ACTION as i32
        && matches!(
            msg as u32,
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        let ev = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        CONTEXT.with_borrow(|ctx| {
            if let Some(c) = ctx {
                let input = if msg as u32 == WM_LBUTTONDOWN {
                    SelectionInput::Down
                } else if msg as u32 != WM_LBUTTONUP {
                    SelectionInput::OtherButtonDown
                } else {
                    SelectionInput::Up {
                        held: held(vk(c.modifier)),
                    }
                };
                (c.callback)(sample(
                    mouse_target(msg as u32, ev.pt),
                    input,
                    IntPoint::new(ev.pt.x, ev.pt.y),
                ));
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
                let input = match c.mode {
                    SelectionTriggerMode::DoubleCtrlC if key == VK_C => {
                        let first = !c.c_down;
                        c.c_down = !up;
                        if up || !first || !held(VK_CONTROL) || held(VK_MENU) || held(VK_SHIFT) {
                            return;
                        }
                        SelectionInput::Copy
                    }
                    SelectionTriggerMode::HoldModifierDrag if up => {
                        let modifier = match key {
                            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => HoldModifier::Ctrl,
                            VK_MENU | VK_LMENU | VK_RMENU => HoldModifier::Alt,
                            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => HoldModifier::Shift,
                            _ => return,
                        };
                        if modifier != c.modifier {
                            return;
                        }
                        SelectionInput::Released(modifier)
                    }
                    _ => return,
                };
                if let Some(p) = crate::cursor_position() {
                    (c.callback)(sample(foreground_target(), input, p));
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
