use super::objc::*;
use crate::{PlatformError, TrayCommand, TrayConfig, TrayHandle};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{c_char, c_void},
    sync::{Arc, OnceLock},
};

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    static NSApp: Id;
}
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> Id;
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn objc_disposeClassPair(class: Id);
    fn class_addMethod(
        class: Id,
        selector: Id,
        imp: unsafe extern "C" fn(Id, Id, Id),
        types: *const c_char,
    ) -> Bool;
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *const c_void, context: Id, work: extern "C" fn(Id));
    fn pthread_main_np() -> i32;
}
type Action = Arc<dyn Fn(TrayCommand) + Send + Sync>;
const COMMANDS: [TrayCommand; 4] = [
    TrayCommand::OpenWindow,
    TrayCommand::Capture,
    TrayCommand::ToggleSelection,
    TrayCommand::Quit,
];
const FAILED: PlatformError = PlatformError::Unavailable("无法创建 macOS 原生托盘");
struct Status {
    item: Owned,
    _target: Owned,
    callback: Action,
}
impl Drop for Status {
    fn drop(&mut self) {
        unsafe {
            let bar = msg!(class(c"NSStatusBar"), c"systemStatusBar"; Id);
            msg!(bar, c"removeStatusItem:", self.item.id() => Id; ());
        }
    }
}
thread_local! {static ACTIVE:RefCell<HashMap<usize,Status>>=RefCell::default();}
unsafe extern "C" fn action(target: Id, _cmd: Id, sender: Id) {
    let _ = std::panic::catch_unwind(|| unsafe {
        let index = msg!(sender, c"tag"; isize);
        if let Some(command) = usize::try_from(index).ok().and_then(|i| COMMANDS.get(i)) {
            let cb = ACTIVE
                .with_borrow(|items| items.get(&(target as usize)).map(|s| s.callback.clone()));
            if let Some(cb) = cb {
                cb(*command)
            }
        }
    });
}
fn target_class() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        let class = objc_allocateClassPair(
            class(c"NSObject"),
            c"BabelSnapStatusMenuTargetV2".as_ptr(),
            0,
        );
        if class.is_null() {
            return 0;
        }
        if class_addMethod(class, sel(c"bsMenuAction:"), action, c"v@:@".as_ptr()) != YES {
            objc_disposeClassPair(class);
            return 0;
        }
        objc_registerClassPair(class);
        class as usize
    }) as Id
}
fn on_main(f: impl FnOnce() + Send + 'static) {
    if unsafe { pthread_main_np() } != 0 {
        f();
        return;
    }
    extern "C" fn execute<F: FnOnce()>(raw: Id) {
        let f = unsafe { Box::from_raw(raw.cast::<F>()) };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    }
    fn enqueue<F: FnOnce() + Send + 'static>(f: F) {
        unsafe {
            dispatch_async_f(
                &raw const _dispatch_main_q,
                Box::into_raw(Box::new(f)).cast(),
                execute::<F>,
            )
        }
    }
    enqueue(f);
}
struct Tray(usize);
impl Tray {
    fn update(&self, f: impl FnOnce(&Status) + Send + 'static) {
        let id = self.0;
        on_main(move || {
            let _pool = Pool::new();
            ACTIVE.with_borrow(|items| {
                if let Some(s) = items.get(&id) {
                    f(s)
                }
            });
        })
    }
}
impl TrayHandle for Tray {
    fn set_tooltip(&self, text: &str) -> Result<(), PlatformError> {
        let text = text.to_owned();
        self.update(move |s| unsafe {
            let button = msg!(s.item.id(), c"button"; Id);
            msg!(button, c"setToolTip:", string(&text) => Id; ());
        });
        Ok(())
    }
    fn set_language(&self, english: bool) -> Result<(), PlatformError> {
        self.update(move |s| unsafe {
            let menu = msg!(s.item.id(), c"menu"; Id);
            for (i, cmd) in COMMANDS.iter().enumerate() {
                let item = msg!(menu, c"itemAtIndex:", i as isize => isize; Id);
                msg!(item, c"setTitle:", string(cmd.label(english)) => Id; ());
            }
        });
        Ok(())
    }
    fn is_supported(&self) -> bool {
        true
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        let id = self.0;
        on_main(move || {
            let _pool = Pool::new();
            ACTIVE.with_borrow_mut(|map| map.remove(&id));
        });
    }
}
pub(crate) fn start_tray(
    config: TrayConfig,
    callback: Action,
) -> Result<Option<Box<dyn TrayHandle>>, PlatformError> {
    unsafe {
        if pthread_main_np() == 0 || NSApp.is_null() {
            return Ok(None);
        }
        let Some(_session) = Cf::take(CGSessionCopyCurrentDictionary()) else {
            return Ok(None);
        };
        let _pool = Pool::new();
        let target = Owned::take(msg!(target_class(), c"new"; Id)).ok_or(FAILED)?;
        let image = msg!(class(c"NSImage"), c"alloc"; Id);
        let icon = Owned::take(msg!(image, c"initWithData:", data(&config.icon_png) => Id; Id))
            .ok_or(FAILED)?;
        msg!(icon.id(), c"setSize:", Size{width:18., height:18.} => Size; ());
        let menu = Owned::take(msg!(class(c"NSMenu"), c"new"; Id)).ok_or(FAILED)?;
        for (i, command) in COMMANDS.iter().enumerate() {
            let entry = msg!(menu.id(), c"addItemWithTitle:action:keyEquivalent:", string(command.label(config.english)) => Id, sel(c"bsMenuAction:") => Id, string("") => Id; Id);
            msg!(entry, c"setTarget:", target.id() => Id; ());
            msg!(entry, c"setTag:", i as isize => isize; ());
        }
        let bar = msg!(class(c"NSStatusBar"), c"systemStatusBar"; Id);
        let item = msg!(bar, c"statusItemWithLength:", -1.0 => f64; Id);
        let item = Owned::take(msg!(item, c"retain"; Id)).ok_or(FAILED)?;
        let id = target.id() as usize;
        let status = Status {
            item,
            _target: target,
            callback,
        };
        let button = msg!(status.item.id(), c"button"; Id);
        if button.is_null() {
            return Ok(None);
        }
        msg!(button, c"setImage:", icon.id() => Id; ());
        msg!(button, c"setToolTip:", string(&config.tooltip) => Id; ());
        msg!(status.item.id(), c"setMenu:", menu.id() => Id; ());
        ACTIVE.with_borrow_mut(|map| map.insert(id, status));
        Ok(Some(Box::new(Tray(id))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tray_setup_on_a_worker_never_initializes_appkit() {
        std::thread::spawn(|| {
            let config = TrayConfig {
                tooltip: String::new(),
                icon_rgba: vec![],
                icon_width: 0,
                icon_height: 0,
                icon_png: vec![],
                icon_ico: vec![],
                english: false,
            };
            assert!(start_tray(config, Arc::new(|_| {})).unwrap().is_none());
        })
        .join()
        .unwrap();
    }
}
