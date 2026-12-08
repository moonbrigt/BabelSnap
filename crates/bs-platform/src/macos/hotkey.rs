use super::objc::*;
use crate::{
    HotkeyCallback, HotkeySpec, PlatformError,
    macos_common::{ALT, CMD, CTRL, SHIFT, flags, keycode},
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

pub(super) const PERMISSION: PlatformError = PlatformError::Unavailable(
    "请在「系统设置 → 隐私与安全性」中允许 BabelSnap 使用辅助功能和输入监控",
);
pub(super) const KEY_DOWN: u32 = 10;
pub(super) const MODIFIERS: u64 = ALT | CMD | CTRL | SHIFT;
pub(super) const INJECTED_COPY: i64 = 0x42534e415043;
type Callback = Box<dyn Fn(u32, Id) + Send>;
type TapCallback = unsafe extern "C" fn(Id, u32, Id, Id) -> Id;
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        location: u32,
        placement: u32,
        options: u32,
        mask: u64,
        callback: TapCallback,
        context: Id,
    ) -> Id;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGEventTapEnable(tap: Id, enable: bool);
    pub(super) fn CGEventGetIntegerValueField(event: Id, field: u32) -> i64;
    pub(super) fn CGEventGetFlags(event: Id) -> u64;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: Id;
    fn CFMachPortCreateRunLoopSource(alloc: Id, port: Id, order: isize) -> Id;
    fn CFRunLoopGetCurrent() -> Id;
    fn CFRunLoopAddSource(loop_: Id, source: Id, mode: Id);
    fn CFRunLoopRemoveSource(loop_: Id, source: Id, mode: Id);
    fn CFRunLoopRunInMode(mode: Id, seconds: f64, return_after_source: u8) -> i32;
    fn CFMachPortInvalidate(port: Id);
}
struct Context {
    callback: Callback,
    tap: Id,
}
unsafe extern "C" fn event_callback(_: Id, kind: u32, event: Id, ctx: Id) -> Id {
    unsafe {
        // AppKit may service nested run loops. A reentrant tap only borrows shared state.
        let state = &*ctx.cast::<Context>();
        if kind == u32::MAX || kind == u32::MAX - 1 {
            CGEventTapEnable(state.tap, true);
        } else if !event.is_null() && CGEventGetIntegerValueField(event, 42) != INJECTED_COPY {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _pool = Pool::new();
                (state.callback)(kind, event)
            }));
        }
    }
    event
}
pub(crate) struct Tap {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Tap {
    pub(super) fn listen(mask: u64, callback: Callback) -> Result<Self, PlatformError> {
        if !unsafe { CGPreflightListenEventAccess() } {
            return Err(PERMISSION);
        }
        let (ready, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = thread::Builder::new()
            .name("babelsnap-event-tap".into())
            .spawn(move || unsafe {
                let _pool = Pool::new();
                let mut state = Context { callback, tap: NIL };
                let Some(tap) = Cf::take(CGEventTapCreate(
                    1,
                    1,
                    1,
                    mask,
                    event_callback,
                    (&raw mut state).cast(),
                )) else {
                    return;
                };
                state.tap = tap.id();
                let Some(source) = Cf::take(CFMachPortCreateRunLoopSource(NIL, tap.id(), 0)) else {
                    return;
                };
                let run_loop = CFRunLoopGetCurrent();
                CFRunLoopAddSource(run_loop, source.id(), kCFRunLoopDefaultMode);
                CGEventTapEnable(tap.id(), true);
                if ready.send(()).is_ok() {
                    // A bounded run avoids the stop-before-run race, even during startup.
                    while !stopping.load(Ordering::Acquire) {
                        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0);
                    }
                }
                CGEventTapEnable(tap.id(), false);
                CFMachPortInvalidate(tap.id());
                CFRunLoopRemoveSource(run_loop, source.id(), kCFRunLoopDefaultMode);
                drop(state);
            })?;
        let worker = Self {
            stop,
            thread: Some(thread),
        };
        rx.recv().map_err(|_| PERMISSION)?;
        Ok(worker)
    }
}

static BINDINGS: std::sync::Mutex<Vec<(u16, u64)>> = std::sync::Mutex::new(Vec::new());
struct Binding(u16, u64);
impl Binding {
    fn reserve(code: u16, mods: u64) -> Result<Self, PlatformError> {
        let mut active = BINDINGS.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains(&(code, mods)) {
            return Err(PlatformError::HotkeyConflict);
        }
        active.push((code, mods));
        Ok(Self(code, mods))
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        BINDINGS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|b| *b != (self.0, self.1));
    }
}
// Stop delivery before releasing the process-wide shortcut reservation.
pub(crate) struct Registration {
    _tap: Tap,
    _binding: Binding,
}
impl Registration {
    pub(crate) fn bind(
        id: u32,
        spec: HotkeySpec,
        callback: HotkeyCallback,
    ) -> Result<Self, PlatformError> {
        let code = keycode(spec.virtual_key).ok_or(PlatformError::Unavailable(
            "此按键没有 macOS 键码，请录制其他快捷键",
        ))?;
        let mods = flags(spec.modifiers);
        let binding = Binding::reserve(code, mods)?;
        let tap = Tap::listen(
            1 << KEY_DOWN,
            Box::new(move |_, event| unsafe {
                if CGEventGetIntegerValueField(event, 9) == i64::from(code)
                    && CGEventGetIntegerValueField(event, 8) == 0
                    && CGEventGetFlags(event) & MODIFIERS == mods
                {
                    callback(id)
                }
            }),
        )?;
        Ok(Self {
            _tap: tap,
            _binding: binding,
        })
    }
}
impl Drop for Tap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take()
            && worker.thread().id() != thread::current().id()
        {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conflicting_bindings_release_without_installing_a_tap() {
        let first = Binding::reserve(8, CMD).unwrap();
        assert!(matches!(
            Binding::reserve(8, CMD),
            Err(PlatformError::HotkeyConflict)
        ));
        drop(first);
        assert!(Binding::reserve(8, CMD).is_ok());
    }
}
