use crate::{HotkeyCallback, HotkeySpec, PlatformError};
use std::{
    collections::{HashMap, hash_map::Entry},
    ptr::null_mut,
    sync::mpsc,
    thread,
};
use windows_sys::Win32::{
    Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError},
    System::Threading::GetCurrentThreadId,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const REGISTER: u32 = WM_APP + 1;
fn disconnected() -> PlatformError {
    PlatformError::Unavailable("系统热键服务已停止")
}
struct Registration {
    id: u32,
    spec: HotkeySpec,
    callback: HotkeyCallback,
    reply: mpsc::Sender<Result<(), PlatformError>>,
}
pub(crate) struct Worker {
    tid: u32,
    tx: mpsc::Sender<Registration>,
    join: Option<thread::JoinHandle<()>>,
}
impl Worker {
    pub fn start() -> Result<Self, PlatformError> {
        let (tx, rx) = mpsc::channel::<Registration>();
        let (ready, started) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name("capture-hotkeys".into())
            .spawn(move || {
                let mut callbacks = HashMap::<u32, HotkeyCallback>::new();
                let mut msg = MSG::default();
                unsafe {
                    PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                    if ready.send(GetCurrentThreadId()).is_err() {
                        return;
                    }
                    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                        match msg.message {
                            REGISTER => {
                                if let Ok(r) = rx.try_recv() {
                                    let m = r.spec.modifiers;
                                    let flags = MOD_NOREPEAT
                                        | (u32::from(m.ctrl) * MOD_CONTROL)
                                        | (u32::from(m.alt) * MOD_ALT)
                                        | (u32::from(m.shift) * MOD_SHIFT)
                                        | (u32::from(m.win) * MOD_WIN);
                                    let result = match callbacks.entry(r.id) {
                                        Entry::Occupied(_) => {
                                            Err(PlatformError::Unavailable("热键标识已注册"))
                                        }
                                        Entry::Vacant(entry) => {
                                            if RegisterHotKey(
                                                null_mut(),
                                                r.id as i32,
                                                flags,
                                                r.spec.virtual_key,
                                            ) != 0
                                            {
                                                entry.insert(r.callback);
                                                Ok(())
                                            } else {
                                                use crate::diagnostics::{
                                                    Detail, ErrorCode, Stage, Trace,
                                                };
                                                let code = GetLastError();
                                                Trace::start().report(
                                                    Stage::ShortcutRegister,
                                                    if code == ERROR_HOTKEY_ALREADY_REGISTERED {
                                                        ErrorCode::Conflict
                                                    } else {
                                                        ErrorCode::Unavailable
                                                    },
                                                    Detail::Os(code as i32),
                                                );
                                                if code == ERROR_HOTKEY_ALREADY_REGISTERED {
                                                    Err(PlatformError::HotkeyConflict)
                                                } else {
                                                    Err(PlatformError::Unavailable(
                                                        "无法注册系统热键",
                                                    ))
                                                }
                                            }
                                        }
                                    };
                                    let _ = r.reply.send(result);
                                }
                            }
                            WM_HOTKEY => {
                                if let Some(cb) = callbacks.get(&(msg.wParam as u32)) {
                                    cb(msg.wParam as u32);
                                }
                            }
                            _ => {}
                        }
                    }
                    for id in callbacks.keys() {
                        UnregisterHotKey(null_mut(), *id as i32);
                    }
                }
            })?;
        Ok(Self {
            tid: started.recv().map_err(|_| disconnected())?,
            tx,
            join: Some(join),
        })
    }
    pub fn register(
        &self,
        id: u32,
        spec: HotkeySpec,
        callback: HotkeyCallback,
    ) -> Result<(), PlatformError> {
        if id > 0xbfff {
            return Err(PlatformError::Unavailable("无效的热键标识"));
        }
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Registration {
                id,
                spec,
                callback,
                reply,
            })
            .map_err(|_| disconnected())?;
        if unsafe { PostThreadMessageW(self.tid, REGISTER, 0, 0) } == 0 {
            return Err(disconnected());
        }
        rx.recv().map_err(|_| disconnected())?
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.tid, WM_QUIT, 0, 0);
        }
        if let Some(join) = self.join.take()
            && join.thread().id() != thread::current().id()
        {
            let _ = join.join();
        }
    }
}
