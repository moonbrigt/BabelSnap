use crate::SelectionPopup;
use slint::{ComponentHandle, Weak, winit_030::WinitWindowAccessor};
use std::{
    cell::{Cell, RefCell},
    io,
    ptr::null_mut,
    sync::mpsc,
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

pub(super) const MESSAGE: u32 = WM_APP + 46;

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
    static SERIAL: Cell<usize> = const { Cell::new(0) };
    // The Win32 callbacks run on their own message loop, even while the UI is busy.
    static DISPATCH: Cell<Option<Dispatch>> = const { Cell::new(None) };
    static DISMISS_QUEUED: Cell<bool> = const { Cell::new(false) };
}

struct Watch {
    popup: Weak<SelectionPopup>,
    hwnd: HWND,
    serial: usize,
    _listener: Listener,
}

#[derive(Clone, Copy)]
struct Dispatch {
    hwnd: usize,
    serial: usize,
}

struct Listener {
    tid: u32,
    worker: Option<thread::JoinHandle<()>>,
}

impl Listener {
    fn start(dispatch: Dispatch) -> io::Result<Self> {
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("selection-popup-dismiss".into())
            .spawn(move || unsafe {
                let mut message = MSG::default();
                PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
                DISPATCH.set(Some(dispatch));
                let mouse =
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), GetModuleHandleW(null_mut()), 0);
                let foreground = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    null_mut(),
                    Some(foreground),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let ok = !mouse.is_null() && !foreground.is_null();
                if ready.send(ok.then(|| GetCurrentThreadId())).is_ok() && ok {
                    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
                DISPATCH.set(None);
                if !mouse.is_null() {
                    UnhookWindowsHookEx(mouse);
                }
                if !foreground.is_null() {
                    UnhookWinEvent(foreground);
                }
            })?;
        match started.recv() {
            Ok(Some(tid)) => Ok(Self {
                tid,
                worker: Some(worker),
            }),
            _ => {
                let _ = worker.join();
                Err(io::Error::other(
                    "could not install popup dismissal listeners",
                ))
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.tid, WM_QUIT, 0, 0) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) fn refresh(popup: &SelectionPopup) {
    popup.window().with_winit_window(|native| {
        if let Some(hwnd) = super::windows::native_hwnd(native) {
            if popup.window().is_visible() && !popup.get_pinned() {
                start(popup, hwnd);
            } else {
                stop(hwnd);
            }
        }
    });
}

fn start(popup: &SelectionPopup, hwnd: HWND) {
    if WATCH.with_borrow(|watch| watch.as_ref().is_some_and(|watch| watch.hwnd == hwnd)) {
        return;
    }
    drop(WATCH.take());
    let serial = SERIAL.get().wrapping_add(1);
    SERIAL.set(serial);
    let Ok(listener) = Listener::start(Dispatch {
        hwnd: hwnd as usize,
        serial,
    }) else {
        bs_platform::selection_diag::Timer::start().finish("popup_dismiss", "monitor_failed");
        return;
    };
    WATCH.set(Some(Watch {
        popup: popup.as_weak(),
        hwnd,
        serial,
        _listener: listener,
    }));
}

pub(super) fn stop(hwnd: HWND) {
    let stopped = WATCH.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|watch| watch.hwnd == hwnd) {
            slot.take()
        } else {
            None
        }
    });
    drop(stopped);
}

pub(super) fn stop_for(popup: &SelectionPopup) {
    popup.window().with_winit_window(|native| {
        if let Some(hwnd) = super::windows::native_hwnd(native) {
            stop(hwnd);
        }
    });
}

impl Dispatch {
    fn post_dismiss(self) -> bool {
        unsafe { PostMessageW(self.hwnd as HWND, MESSAGE, self.serial, 0) != 0 }
    }

    fn outside(self, point: POINT) -> bool {
        let mut rect = RECT::default();
        (unsafe { GetWindowRect(self.hwnd as HWND, &mut rect) != 0 })
            && !(rect.left <= point.x
                && point.x < rect.right
                && rect.top <= point.y
                && point.y < rect.bottom)
    }

    fn foreground_changed(self, hwnd: HWND) -> bool {
        hwnd as usize != self.hwnd && !hwnd.is_null()
    }
}

fn notify_if(reason: impl FnOnce(Dispatch) -> bool) {
    if let Some(target) = DISPATCH.get()
        && !DISMISS_QUEUED.get()
        && reason(target)
        && target.post_dismiss()
    {
        DISMISS_QUEUED.set(true);
    }
}

unsafe extern "system" fn mouse(code: i32, message: usize, data: isize) -> isize {
    if code == HC_ACTION as i32
        && matches!(
            message as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        let event = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        notify_if(|target| target.outside(event.pt));
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn foreground(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    notify_if(|target| target.foreground_changed(hwnd));
}

pub(super) fn dispatch(hwnd: HWND, serial: usize) {
    // Run Slint callbacks outside the native window procedure. A pending message
    // from a closed, pinned, or replaced session cannot dismiss its successor.
    let hwnd = hwnd as usize;
    slint::Timer::single_shot(Duration::ZERO, move || {
        let popup = WATCH.with_borrow(|slot| {
            slot.as_ref()
                .filter(|watch| watch.hwnd as usize == hwnd && watch.serial == serial)
                .and_then(|watch| watch.popup.upgrade())
        });
        if let Some(popup) = popup
            && popup.window().is_visible()
            && !popup.get_pinned()
        {
            popup.invoke_dismiss();
        }
    });
}

#[cfg(test)]
pub(super) mod test_events {
    use super::*;

    pub fn active() -> bool {
        WATCH.with_borrow(Option::is_some)
    }

    pub fn click(x: i32, y: i32) {
        notify(|target| target.outside(POINT { x, y }));
    }

    pub fn switch_to(hwnd: HWND) {
        notify(|target| target.foreground_changed(hwnd));
    }

    fn notify(reason: impl FnOnce(Dispatch) -> bool) {
        WATCH.with_borrow(|watch| {
            if let Some(watch) = watch {
                let target = Dispatch {
                    hwnd: watch.hwnd as usize,
                    serial: watch.serial,
                };
                if reason(target) {
                    assert!(target.post_dismiss());
                }
            }
        });
    }
}
