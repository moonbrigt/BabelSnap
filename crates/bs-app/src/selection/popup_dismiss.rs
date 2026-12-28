use super::windows::PopupTrace;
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
    static DISPATCH: RefCell<Option<Dispatch>> = const { RefCell::new(None) };
    #[cfg(test)]
    static TEST_FOREGROUND: Cell<Option<usize>> = const { Cell::new(None) };
}

struct Watch {
    popup: Weak<SelectionPopup>,
    dispatch: Dispatch,
    _listener: Listener,
}

#[derive(Clone)]
struct Dispatch {
    trace: PopupTrace,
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
                DISPATCH.replace(Some(dispatch));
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
                DISPATCH.replace(None);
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

pub(super) fn refresh(popup: &SelectionPopup, trace: &PopupTrace) {
    popup.window().with_winit_window(|native| {
        if let Some(hwnd) = super::windows::native_hwnd(native) {
            if popup.window().is_visible() && !popup.get_pinned() {
                start(popup, hwnd, trace);
            } else {
                stop(hwnd);
            }
        }
    });
}

fn start(popup: &SelectionPopup, hwnd: HWND, trace: &PopupTrace) {
    if WATCH.with_borrow(|watch| {
        watch
            .as_ref()
            .is_some_and(|watch| watch.dispatch.hwnd == hwnd as usize)
    }) {
        return;
    }
    drop(WATCH.take());
    let serial = SERIAL.get().wrapping_add(1);
    SERIAL.set(serial);
    let dispatch = Dispatch {
        trace: trace.clone(),
        hwnd: hwnd as usize,
        serial,
    };
    let Ok(listener) = Listener::start(dispatch.clone()) else {
        trace.dismiss("monitor_failed");
        return;
    };
    WATCH.set(Some(Watch {
        popup: popup.as_weak(),
        dispatch,
        _listener: listener,
    }));
}

pub(super) fn stop(hwnd: HWND) {
    let stopped = WATCH.with_borrow_mut(|slot| {
        if slot
            .as_ref()
            .is_some_and(|watch| watch.dispatch.hwnd == hwnd as usize)
        {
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

pub(super) fn monitoring() -> bool {
    WATCH.with_borrow(Option::is_some)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    OutsideClick,
    Foreground(usize),
}

fn current_foreground() -> usize {
    #[cfg(test)]
    if let Some(hwnd) = TEST_FOREGROUND.get() {
        return hwnd;
    }
    unsafe { GetForegroundWindow() as usize }
}

impl Reason {
    fn from_message(param: isize) -> Self {
        if param == 0 {
            Self::OutsideClick
        } else {
            Self::Foreground(param as usize)
        }
    }

    fn param(self) -> isize {
        match self {
            Self::OutsideClick => 0,
            Self::Foreground(hwnd) => hwnd as isize,
        }
    }

    fn valid(self, popup: usize) -> bool {
        match self {
            Self::OutsideClick => true,
            Self::Foreground(hwnd) => hwnd != 0 && hwnd != popup && current_foreground() == hwnd,
        }
    }
}

impl Dispatch {
    fn post_dismiss(&self, reason: Reason) -> bool {
        unsafe { PostMessageW(self.hwnd as HWND, MESSAGE, self.serial, reason.param()) != 0 }
    }

    fn outside(&self, point: POINT) -> bool {
        let mut rect = RECT::default();
        (unsafe { GetWindowRect(self.hwnd as HWND, &mut rect) != 0 })
            && !(rect.left <= point.x
                && point.x < rect.right
                && rect.top <= point.y
                && point.y < rect.bottom)
    }

    fn notify(&self, reason: Reason) {
        // A queued foreground event can expire. It must never suppress a
        // subsequent click or a switch to another foreground window.
        if reason.valid(self.hwnd) && !self.post_dismiss(reason) {
            self.trace.dismiss("monitor_failed");
        }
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
        DISPATCH.with_borrow(|dispatch| {
            if let Some(target) = dispatch
                && target.outside(event.pt)
            {
                target.notify(Reason::OutsideClick);
            }
        });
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
    // Out-of-context events can arrive after the foreground already changed back.
    DISPATCH.with_borrow(|dispatch| {
        if let Some(target) = dispatch {
            target.notify(Reason::Foreground(hwnd as usize));
        }
    });
}

pub(super) fn dispatch(hwnd: HWND, serial: usize, param: isize) {
    let reason = Reason::from_message(param);
    // Run Slint callbacks outside the native window procedure. A pending message
    // from a closed, pinned, or replaced session cannot dismiss its successor.
    let hwnd = hwnd as usize;
    slint::Timer::single_shot(Duration::ZERO, move || {
        let popup = WATCH.with_borrow(|slot| {
            slot.as_ref()
                .filter(|watch| watch.dispatch.hwnd == hwnd && watch.dispatch.serial == serial)
                .and_then(|watch| watch.popup.upgrade())
        });
        if let Some(popup) = popup
            && popup.window().is_visible()
            && !popup.get_pinned()
            && reason.valid(hwnd)
        {
            popup.invoke_dismiss();
        }
    });
}

#[cfg(test)]
pub(super) mod test_events {
    use super::*;

    pub fn active() -> bool {
        monitoring()
    }

    pub fn click(x: i32, y: i32) {
        notify(|target| {
            if target.outside(POINT { x, y }) {
                target.notify(Reason::OutsideClick);
            }
        });
    }

    pub fn switch_to(hwnd: HWND) {
        TEST_FOREGROUND.set(Some(hwnd as usize));
        notify(|target| target.notify(Reason::Foreground(hwnd as usize)));
    }

    fn notify(send: impl FnOnce(&Dispatch)) {
        WATCH.with_borrow(|watch| {
            if let Some(watch) = watch {
                send(&watch.dispatch);
            }
        });
    }
}

#[test]
fn developer_selection_dismiss_listener_follows_popup_retries() {
    use bs_platform::diagnostics::{self, Stage, Trace};
    if !crate::tests::in_diagnostics_process() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _session = diagnostics::start(dir.path()).unwrap();
    diagnostics::set_developer(dir.path(), true).unwrap();
    let popup = PopupTrace::default();
    popup.set(Trace::start());
    let listener = Dispatch {
        trace: popup.clone(),
        hwnd: 0,
        serial: 1,
    };
    let retry = Trace::start();
    retry.step(Stage::SelectionQueue);
    popup.set(retry);
    thread::spawn(move || listener.trace.dismiss("monitor_failed"))
        .join()
        .unwrap();
    let logs = diagnostics::archive().unwrap().logs;
    let id = logs
        .lines()
        .find(|line| line.contains("stage=SelectionQueue "))
        .unwrap()
        .split_ascii_whitespace()
        .find(|field| field.starts_with("id="))
        .unwrap();
    assert!(
        logs.lines()
            .any(|line| line.contains("stage=popup_dismiss ")
                && line.ends_with("outcome=monitor_failed")
                && line.split_ascii_whitespace().any(|field| field == id))
    );
}

#[test]
fn delayed_dispatch_rechecks_the_original_foreground_but_preserves_outside_clicks() {
    let popup = 1;
    TEST_FOREGROUND.set(Some(2));
    let switch = Reason::Foreground(2);
    assert!(switch.valid(popup));
    let posted = switch.param();
    let click = Reason::OutsideClick.param();
    for next in [1, 3, 0] {
        TEST_FOREGROUND.set(Some(next));
        assert!(!Reason::from_message(posted).valid(popup));
        assert!(Reason::from_message(click).valid(popup));
    }
    TEST_FOREGROUND.set(Some(3));
    assert!(Reason::Foreground(3).valid(popup));
    assert!(!Reason::Foreground(2).valid(popup));
    TEST_FOREGROUND.set(None);
}
