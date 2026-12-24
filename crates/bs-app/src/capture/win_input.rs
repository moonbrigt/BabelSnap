//! Capture startup and annotation focus. Mouse events never leave the current
//! capture. No keyboard hook, SendInput or content inspection is involved.
use super::Mode;
use crate::commands::Command;
use bs_capture::overlay_ui::{Layout, Options, SourceKind, px};
use bs_core::{IntPoint, IntRect};
use std::{
    cell::RefCell,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};

struct FocusState {
    controller: UnboundedSender<Command>,
    edit: Option<HWND>,
}

impl FocusState {
    fn suspend(&self, active: bool) -> bool {
        let (reply, rx) = mpsc::channel();
        self.controller
            .send(Command::AnnotationFocus(active, reply))
            .is_ok()
            && rx.recv_timeout(Duration::from_millis(300)) == Ok(true)
    }

    fn update(&mut self, edit: HWND, active: bool) -> bool {
        if active {
            if self.edit == Some(edit) {
                return true;
            }
            self.edit = Some(edit);
            if !self.suspend(true) {
                // The controller may be busy and receive the request late.
                // Queue the matching release on this same ordered channel.
                self.update(edit, false);
                return false;
            }
        } else if self.edit == Some(edit) {
            self.edit = None;
            return self.suspend(false);
        }
        true
    }
}

thread_local! {
    static FOCUS: RefCell<Option<FocusState>> = const { RefCell::new(None) };
}

/// Only present on our native capture/editor thread. The controller releases
/// RegisterHotKey ownership before EDIT starts receiving text and restores it
/// on loss of focus, including destruction or an abnormal session exit.
pub(super) struct AnnotationFocus(Option<FocusState>);

impl AnnotationFocus {
    pub fn bind(controller: UnboundedSender<Command>) -> Self {
        Self(FOCUS.replace(Some(FocusState {
            controller,
            edit: None,
        })))
    }

    pub fn update(edit: HWND, active: bool) -> bool {
        FOCUS.with_borrow_mut(|owner| {
            owner
                .as_mut()
                .is_none_or(|state| state.update(edit, active))
        })
    }
}

impl Drop for AnnotationFocus {
    fn drop(&mut self) {
        if let Some(mut state) = FOCUS.replace(self.0.take())
            && let Some(edit) = state.edit
        {
            state.update(edit, false);
        }
    }
}

const LIMIT: Duration = Duration::from_millis(450);
const STOP: u32 = WM_APP + 124;
const MEASURE_SELECTION: u32 = WM_APP + 125;
static PENDING: AtomicBool = AtomicBool::new(false);

pub(super) struct AlreadyPending;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pointer {
    pub message: u32,
    pub point: IntPoint,
}

pub(super) fn drag_started(start: IntPoint, point: IntPoint) -> bool {
    start
        .x
        .abs_diff(point.x)
        .saturating_add(start.y.abs_diff(point.y))
        > 4
}

pub(super) fn border_tolerance(scale: f32) -> i32 {
    px(4., scale)
}

/// No window candidates or toolbar have been built yet. A snapped or edited
/// area stays with the overlay until it resolves the actual geometry.
#[derive(Default)]
enum Selection {
    #[default]
    Empty,
    Manual(IntRect),
    Measured {
        bounds: IntRect,
        toolbar: IntRect,
    },
    Unresolved,
}

impl Selection {
    fn release(&mut self, start: IntPoint, end: IntPoint, crossed: bool) {
        let rect = IntRect::from_points(start, end);
        *self = match self {
            Self::Empty if !crossed && !drag_started(start, end) => Self::Unresolved,
            Self::Unresolved | Self::Manual(_) => Self::Unresolved,
            Self::Measured { bounds, toolbar }
                if bounds.contains(start) || toolbar.contains(start) =>
            {
                Self::Unresolved
            }
            _ if rect.is_empty() => Self::Empty,
            _ => Self::Manual(rect),
        };
    }

    fn measured(r: IntRect, monitor: IntRect, scale: f32) -> Self {
        // Startup input must still protect the larger resize handles.
        let pad = px(7., scale);
        let bounds = IntRect::new(
            r.x - pad,
            r.y - pad,
            r.width + 2 * pad + 1,
            r.height + 2 * pad + 1,
        );
        let toolbar = Layout::new(
            r,
            monitor,
            scale,
            Options {
                source: SourceKind::Desktop,
                tool: None,
                can_undo: false,
                marked: false,
                filled: false,
            },
        )
        .main;
        Self::Measured { bounds, toolbar }
    }
}

#[derive(Default)]
struct Queue {
    mode: Mode,
    events: Vec<Pointer>,
    left: Option<IntPoint>,
    last_move: Option<Pointer>,
    crossed: bool,
    selection: Selection,
    cancelled: bool,
    cancelled_left: bool,
    right_held: bool,
}

impl Queue {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            // Reserve for the bounded press queue, final crossing and release
            // before installing the hook. No allocation on high-rate movement.
            events: Vec::with_capacity(36),
            ..Default::default()
        }
    }

    fn finish(mut self) -> Vec<Pointer> {
        // Sampling the live cursor after the hook has stopped would put a
        // later movement before a release already queued for the overlay.
        if let Some(last) = self.last_move {
            self.events.push(last);
        }
        self.events
    }

    fn push(&mut self, event: Pointer) -> bool {
        // Each consumed press owns precisely one release, even across a
        // reset. A cancelled drag must never see that release in the editor.
        if event.message == WM_RBUTTONUP {
            return std::mem::take(&mut self.right_held);
        }
        if event.message == WM_LBUTTONUP && std::mem::take(&mut self.cancelled_left) {
            return true;
        }
        if self.cancelled {
            return false;
        }
        let point = event.point;
        match event.message {
            WM_LBUTTONDOWN
                if self.left.is_none() && !self.cancelled_left && self.events.len() < 32 =>
            {
                self.left = Some(point);
                self.crossed = false;
            }
            WM_LBUTTONUP => {
                let Some(start) = self.left.take() else {
                    return false;
                };
                self.last_move = None;
                self.selection.release(start, point, self.crossed);
            }
            WM_MOUSEMOVE => {
                let Some(start) = self.left else { return false };
                // Preserve the first threshold crossing even if the user doubles
                // back before the first frame. Never swallow ordinary movement.
                if !self.crossed && drag_started(start, point) {
                    self.crossed = true;
                    self.events.push(event);
                    self.last_move = None;
                } else {
                    self.last_move = Some(event);
                }
                return false;
            }
            WM_RBUTTONDOWN if !self.right_held => {
                // Match the overlay: cancel a drag (restoring the previous
                // selection), then clear the selection, then exit. Silent
                // OCR has no reselection step.
                let dragging = self.left.take().is_some();
                self.cancelled_left |= dragging;
                self.last_move = None;
                self.right_held = true;
                if self.mode == Mode::SilentOcr {
                    self.cancelled = true;
                } else if !dragging {
                    // Consume a reset here. There is no visible selection or
                    // tool yet. Never let replay reinterpret the reset as an
                    // exit and discard the following press.
                    self.events.clear();
                    self.cancelled = matches!(self.selection, Selection::Empty);
                    self.selection = Selection::Empty;
                    if !self.cancelled {
                        return true;
                    }
                }
            }
            _ => return false,
        }
        self.events.push(event);
        true
    }
}

struct Foreground {
    window: AtomicUsize,
    hiding: AtomicUsize,
    overlay: AtomicUsize,
    shown: AtomicBool,
    lost: AtomicBool,
}

impl Foreground {
    fn new(window: usize) -> Self {
        Self {
            window: AtomicUsize::new(window),
            hiding: AtomicUsize::new(0),
            overlay: AtomicUsize::new(0),
            shown: AtomicBool::new(false),
            lost: AtomicBool::new(false),
        }
    }

    fn accepts(&self, current: usize, hidden: impl FnOnce(usize) -> bool) -> bool {
        let old = self.window.load(Ordering::Acquire);
        if current == old {
            return true;
        }
        // Hiding BabelSnap changes the foreground before DWM flush completes.
        // Allow that one transition only, and only during our own hide call.
        if current == 0 || self.hiding.load(Ordering::Acquire) != old || !hidden(old) {
            return false;
        }
        match self
            .window
            .compare_exchange(old, current, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => true,
            Err(actual) => actual == current,
        }
    }

    fn intercepts(&self, current: usize, button: bool, hidden: impl FnOnce(usize) -> bool) -> bool {
        if self.lost.load(Ordering::Acquire) {
            return false;
        }
        // Once our overlay takes over, native messages belong to its own
        // queue. Returning to the old foreground cannot revive this gesture.
        let overlay = self.overlay.load(Ordering::Acquire);
        // A visibility change can briefly have no foreground. Ignore motion
        // there, but a button transition with no owner breaks the gesture.
        if current == 0 && !button && (overlay != 0 || self.hiding.load(Ordering::Acquire) != 0) {
            return false;
        }
        if current != 0 && current == overlay {
            self.window.store(current, Ordering::Release);
            return false;
        }
        if self.accepts(current, hidden) {
            return !self.shown.load(Ordering::Acquire);
        }
        self.lost.store(true, Ordering::Release);
        false
    }

    fn begin_hide(&self, main: usize, current: usize) -> bool {
        // A switch while the hook was installing predates our own hide.
        if !self.intercepts(current, false, |_| false) {
            return false;
        }
        self.hiding.store(main, Ordering::Release);
        true
    }

    fn current(&self, button: bool) -> bool {
        self.intercepts(
            unsafe { GetForegroundWindow() } as usize,
            button,
            |old| unsafe { IsWindowVisible(old as HWND) == 0 },
        )
    }
}

/// Windows can keep the source in the foreground until the first real
/// click. A window that never activated will not get WM_ACTIVATEAPP on
/// loss, so check the source until the overlay actually takes over.
#[derive(Default)]
pub(super) struct Activation(Option<usize>);

impl Activation {
    fn observe(&mut self, current: usize, overlay: usize) -> bool {
        if current == 0 {
            return false;
        }
        if current == overlay {
            self.0 = None;
            return true;
        }
        self.0 == Some(current)
    }

    pub fn valid(&mut self, hwnd: HWND) -> bool {
        self.0.is_none() || self.observe(unsafe { GetForegroundWindow() } as usize, hwnd as usize)
    }
}

struct Pending {
    foreground: Arc<Foreground>,
    started: Instant,
    queue: Queue,
}

impl Pending {
    fn handle(&mut self, event: Pointer, current: impl FnOnce(&Foreground, bool) -> bool) -> bool {
        if self.started.elapsed() >= LIMIT {
            return false;
        }
        let button = event.message != WM_MOUSEMOVE;
        if !button
            && self.queue.events.is_empty()
            && !self.queue.right_held
            && !self.queue.cancelled_left
        {
            // Unowned motion is never consumed or replayed. Button events and
            // each capture boundary still verify foreground ownership.
            return false;
        }
        current(&self.foreground, button) && self.queue.push(event)
    }
}
thread_local! {
    static INPUT: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

// Run after the hook returns. Until geometry is known, another press could
// hit a resize handle or an unseen toolbar, so keep it within this session.
fn measure_selection() {
    let rect = INPUT.with_borrow(|slot| match slot.as_ref()?.queue.selection {
        Selection::Manual(rect) => Some(rect),
        _ => None,
    });
    let Some(r) = rect else { return };
    let point = POINT {
        x: r.x + r.width / 2,
        y: r.bottom() - 1,
    };
    let monitor =
        super::native::monitor_bounds(IntRect::new(point.x, point.y, 1, 1), IntRect::default());
    if monitor.is_empty() {
        return;
    }
    let measured = Selection::measured(r, monitor, super::native::monitor_scale(point));
    INPUT.with_borrow_mut(|slot| {
        if let Some(state) = slot
            && matches!(state.queue.selection, Selection::Manual(rect) if rect == r)
        {
            state.queue.selection = measured;
        }
    });
}

unsafe extern "system" fn listener(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    let message = w as u32;
    if code == HC_ACTION as i32
        && l != 0
        && matches!(
            message,
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        )
    {
        let m = unsafe { &*(l as *const MSLLHOOKSTRUCT) };
        if m.flags & LLMHF_INJECTED == 0 {
            let handled = INPUT.with_borrow_mut(|slot| {
                let Some(state) = slot else { return false };
                let owned = state.handle(
                    Pointer {
                        message,
                        point: IntPoint::new(m.pt.x, m.pt.y),
                    },
                    Foreground::current,
                );
                if owned
                    && message == WM_LBUTTONUP
                    && state.queue.mode == Mode::Normal
                    && matches!(state.queue.selection, Selection::Manual(_))
                {
                    unsafe {
                        PostThreadMessageW(GetCurrentThreadId(), MEASURE_SELECTION, 0, 0);
                    }
                }
                owned
            });
            if handled {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

struct Hook(HHOOK);
impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            UnhookWindowsHookEx(self.0);
        }
    }
}

fn listen(
    started: Instant,
    mode: Mode,
    foreground: Arc<Foreground>,
    ready: mpsc::SyncSender<u32>,
) -> Option<Queue> {
    let mut msg = MSG::default();
    unsafe {
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
    }
    INPUT.set(Some(Pending {
        started,
        foreground: foreground.clone(),
        queue: Queue::new(mode),
    }));
    if started.elapsed() >= LIMIT || foreground.lost.load(Ordering::Acquire) {
        return None;
    }
    let hook = unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(listener),
            GetModuleHandleW(std::ptr::null()),
            0,
        )
    };
    let _guard = (!hook.is_null()).then(|| Hook(hook));
    ready.send(unsafe { GetCurrentThreadId() }).ok()?;
    if foreground.lost.load(Ordering::Acquire) {
        return None;
    }
    if hook.is_null() {
        // Native overlay input still works without early replay. Retain the
        // original deadline and foreground checks through handoff.
        return Some(Queue::new(mode));
    }
    loop {
        let remaining = LIMIT.checked_sub(started.elapsed())?;
        unsafe {
            MsgWaitForMultipleObjects(
                0,
                std::ptr::null(),
                0,
                remaining.as_millis() as u32,
                QS_ALLINPUT,
            );
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if started.elapsed() >= LIMIT {
                    return None;
                }
                if msg.message == STOP {
                    return INPUT.take().map(|state| state.queue);
                }
                if msg.message == MEASURE_SELECTION {
                    measure_selection();
                }
                if msg.message == WM_QUIT {
                    return None;
                }
            }
        }
    }
}

/// The worker always unhooks on the installing thread. A stalled dispatcher or
/// lost command cannot keep intercepting input beyond LIMIT.
pub(super) struct EarlyInput {
    tid: u32,
    ready: Option<mpsc::Receiver<u32>>,
    started: Instant,
    foreground: Arc<Foreground>,
    worker: Option<thread::JoinHandle<Option<Queue>>>,
}

impl EarlyInput {
    #[cfg(test)]
    pub fn replay(events: Vec<Pointer>) -> Self {
        Self::replay_for(Mode::Normal, events)
    }
    #[cfg(test)]
    pub fn replay_for(mode: Mode, events: Vec<Pointer>) -> Self {
        let mut queue = Queue::new(mode);
        for event in events {
            queue.push(event);
        }
        Self {
            tid: 0,
            ready: None,
            started: Instant::now(),
            foreground: Arc::new(Foreground::new(0)),
            worker: Some(thread::spawn(move || Some(queue))),
        }
    }
    pub fn arm(mode: Mode) -> Result<Option<Self>, AlreadyPending> {
        if PENDING.swap(true, Ordering::AcqRel) {
            return Err(AlreadyPending);
        }
        let foreground = unsafe { GetForegroundWindow() } as usize;
        if foreground == 0 {
            PENDING.store(false, Ordering::Release);
            return Ok(None);
        }
        let foreground = Arc::new(Foreground::new(foreground));
        let mut input = Self {
            tid: 0,
            ready: None,
            started: Instant::now(),
            foreground: foreground.clone(),
            worker: None,
        };
        let started = input.started;
        let (ready, rx) = mpsc::sync_channel(1);
        let Ok(worker) = thread::Builder::new()
            .name("capture-start".into())
            .spawn(move || listen(started, mode, foreground, ready))
        else {
            return Ok(None);
        };
        input.worker = Some(worker);
        // Registration overlaps controller and UI dispatch.
        input.ready = Some(rx);
        Ok(Some(input))
    }
    pub fn ready(&mut self) -> super::Result<bool> {
        Self::check_age(self.started.elapsed())?;
        let Some(ready) = &self.ready else {
            return Ok(true);
        };
        match ready.try_recv() {
            Ok(tid) => {
                self.tid = tid;
                self.ready = None;
                Ok(true)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err("截图输入线程已停止".into()),
        }
    }
    fn check_age(elapsed: Duration) -> super::Result<()> {
        if elapsed >= LIMIT {
            return Err("截图启动超时，请重试".into());
        }
        Ok(())
    }

    pub fn source_active(&self) -> super::Result<bool> {
        Self::check_age(self.started.elapsed())?;
        Ok(self.foreground.current(false))
    }

    pub fn prepare(&self, hwnd: HWND) -> super::Result<bool> {
        if !self.source_active()? {
            return Ok(false);
        }
        self.foreground
            .overlay
            .store(hwnd as usize, Ordering::Release);
        Ok(true)
    }
    pub fn shown(&self) {
        // Visibility ends interception, even when activation is deferred.
        self.foreground.shown.store(true, Ordering::Release);
        self.foreground.current(false);
    }
    pub fn begin_hide(&self, main: isize) -> bool {
        self.foreground
            .begin_hide(main as usize, unsafe { GetForegroundWindow() } as usize)
    }
    pub fn hidden(&self) {
        self.foreground.current(false);
        self.foreground.hiding.store(0, Ordering::Release);
    }
    fn request_stop(&mut self) -> Option<thread::JoinHandle<Option<Queue>>> {
        let worker = self.worker.take()?;
        if let Some(ready) = self.ready.take() {
            // An unfinished installer sees either a closed receiver or the
            // cancellation flag immediately after publishing its thread ID.
            self.tid = ready.try_recv().ok()?;
        }
        if self.tid != 0 && !worker.is_finished() {
            unsafe {
                PostThreadMessageW(self.tid, STOP, 0, 0);
            }
        }
        Some(worker)
    }
    pub fn finish(mut self, hwnd: HWND) -> super::Result<Option<(Vec<Pointer>, Activation)>> {
        let queue = self
            .request_stop()
            .and_then(|worker| worker.join().ok().flatten());
        Self::check_age(self.started.elapsed())?;
        let mut activation =
            Activation((self.tid != 0).then(|| self.foreground.window.load(Ordering::Acquire)));
        if self.foreground.lost.load(Ordering::Acquire) || !activation.valid(hwnd) {
            return Ok(None);
        }
        queue
            .map(|q| Some((q.finish(), activation)))
            .ok_or_else(|| "截图启动超时，请重试".into())
    }
}
impl Drop for EarlyInput {
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.foreground.lost.store(true, Ordering::Release);
            // Cancellation can run on the hotkey, controller or UI thread.
            // Only the overlay's successful handoff needs the returned queue.
            self.request_stop();
        }
        if self.foreground.window.load(Ordering::Acquire) != 0 {
            PENDING.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_hotkey_cannot_bypass_an_installation_in_progress() {
        assert!(!PENDING.swap(true, Ordering::AcqRel));
        let normal = crate::capture::Launch::start(Some(Mode::Normal));
        let silent = crate::capture::Launch::start(Some(Mode::SilentOcr));
        assert!(PENDING.swap(false, Ordering::AcqRel));
        assert!(normal.is_none() && silent.is_none());
    }

    #[test]
    fn free_motion_bypasses_window_queries_but_owned_input_checks_focus() {
        let mut state = Pending {
            started: Instant::now(),
            foreground: Arc::new(Foreground::new(10)),
            queue: Queue::new(Mode::Normal),
        };
        let motion = Pointer {
            message: WM_MOUSEMOVE,
            point: IntPoint::new(-200, 30),
        };
        for _ in 0..1000 {
            assert!(!state.handle(motion, |_, _| panic!("idle motion queried the desktop")));
        }
        assert!(state.handle(
            Pointer {
                message: WM_LBUTTONDOWN,
                ..motion
            },
            |fg, button| fg.intercepts(10, button, |_| false)
        ));
        assert!(!state.handle(motion, |fg, button| fg.intercepts(11, button, |_| false)));
        assert!(!state.handle(
            Pointer {
                message: WM_LBUTTONUP,
                ..motion
            },
            |fg, button| fg.intercepts(10, button, |_| false)
        ));
        assert!(state.foreground.lost.load(Ordering::Acquire));
    }

    #[test]
    fn pending_hook_never_blocks_dispatch_or_cancel_and_obeys_deadline() {
        let mut input = EarlyInput::replay(vec![]);
        let (tx, rx) = mpsc::sync_channel(1);
        input.ready = Some(rx);
        assert!(!input.ready().unwrap());
        input.started = Instant::now() - LIMIT;
        assert!(input.ready().is_err());
        let fg = input.foreground.clone();
        drop(input);
        assert!(fg.lost.load(Ordering::Acquire));
        assert!(tx.send(123).is_err());
    }

    #[test]
    fn installer_must_publish_readiness_before_capture_can_hide_the_main_window() {
        let mut input = EarlyInput::replay(vec![]);
        let (tx, rx) = mpsc::sync_channel(1);
        input.ready = Some(rx);
        assert!(!input.ready().unwrap());
        tx.send(0).unwrap();
        assert!(input.ready().unwrap());
        assert!(input.ready().unwrap());
        assert!(input.finish(null_mut()).unwrap().is_some());
    }
    #[test]
    fn rejected_or_aborted_editor_focus_always_balances_the_global_pause() {
        let (sender, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let worker = thread::spawn(move || {
            let mut changes = Vec::new();
            while let Some(Command::AnnotationFocus(active, reply)) = rx.blocking_recv() {
                changes.push(active);
                let _ = reply.send(changes.len() != 1);
            }
            changes
        });
        {
            let _scope = AnnotationFocus::bind(sender);
            let child = 3usize as HWND;
            assert!(!AnnotationFocus::update(child, true));
            assert!(AnnotationFocus::update(child, true));
            assert!(AnnotationFocus::update(child, true));
            assert!(AnnotationFocus::update(4usize as HWND, false));
            // Simulate an error exit without another WM_KILLFOCUS.
        }
        assert_eq!(worker.join().unwrap(), [true, false, true, false]);
    }

    #[test]
    fn cancel_consumes_only_the_releases_of_owned_presses() {
        for order in [[WM_LBUTTONUP, WM_RBUTTONUP], [WM_RBUTTONUP, WM_LBUTTONUP]] {
            // In a one-step capture right-click always exits, even mid-drag.
            let mut queue = Queue::new(Mode::SilentOcr);
            let mut send = |message| {
                queue.push(Pointer {
                    message,
                    point: IntPoint::new(4, 5),
                })
            };
            for message in [WM_LBUTTONDOWN, WM_RBUTTONDOWN, order[0], order[1]] {
                assert!(send(message));
            }
            for message in [WM_RBUTTONDOWN, WM_RBUTTONUP, WM_LBUTTONDOWN, WM_LBUTTONUP] {
                assert!(!send(message));
            }
            assert_eq!(queue.events.len(), 2);
        }
        let mut queue = Queue::default();
        for (message, owned) in [
            (WM_RBUTTONDOWN, true),
            (WM_LBUTTONUP, false),
            (WM_RBUTTONUP, true),
            (WM_RBUTTONDOWN, false),
            (WM_RBUTTONUP, false),
        ] {
            assert_eq!(
                queue.push(Pointer {
                    message,
                    point: IntPoint::new(4, 5)
                }),
                owned
            );
        }
    }
    #[test]
    fn normal_reset_keeps_the_next_press_and_release_but_exit_passes_both() {
        for order in [[WM_LBUTTONUP, WM_RBUTTONUP], [WM_RBUTTONUP, WM_LBUTTONUP]] {
            let mut queue = Queue::new(Mode::Normal);
            let mut send = |message| {
                queue.push(Pointer {
                    message,
                    point: IntPoint::new(4, 5),
                })
            };
            for message in [
                WM_LBUTTONDOWN,
                WM_RBUTTONDOWN,
                order[0],
                order[1],
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_RBUTTONDOWN,
                WM_RBUTTONUP,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_RBUTTONDOWN,
                WM_RBUTTONUP,
                WM_RBUTTONDOWN,
                WM_RBUTTONUP,
            ] {
                assert!(send(message));
            }
            for message in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP] {
                assert!(!send(message));
            }
        }
    }

    #[test]
    fn startup_handoff_never_revives_an_observed_focus_loss() {
        let fg = Foreground::new(10);
        assert!(fg.intercepts(10, true, |_| false));
        assert!(!fg.intercepts(11, true, |_| false));
        assert!(!fg.intercepts(10, true, |_| false));
        assert!(fg.lost.load(Ordering::Acquire));

        let fg = Foreground::new(10);
        fg.hiding.store(10, Ordering::Release);
        assert!(!fg.intercepts(0, false, |_| true));
        assert!(fg.intercepts(11, true, |old| old == 10));
        fg.hiding.store(0, Ordering::Release);
        fg.overlay.store(12, Ordering::Release);
        assert!(fg.intercepts(11, true, |_| false));
        assert!(!fg.intercepts(0, false, |_| false));
        assert!(!fg.intercepts(12, true, |_| false));
        assert!(!fg.lost.load(Ordering::Acquire));
        assert!(!fg.intercepts(11, true, |_| false));
        assert!(fg.lost.load(Ordering::Acquire));

        let fg = Foreground::new(10);
        fg.overlay.store(12, Ordering::Release);
        assert!(!fg.intercepts(0, true, |_| false));
        assert!(fg.lost.load(Ordering::Acquire));
    }

    #[test]
    fn showing_does_not_intercept_or_mistake_an_unchanged_source_for_focus_loss() {
        let fg = Foreground::new(10);
        fg.overlay.store(12, Ordering::Release);
        fg.shown.store(true, Ordering::Release);
        assert!(!fg.intercepts(10, true, |_| false));
        assert!(!fg.lost.load(Ordering::Acquire));
        assert!(!fg.intercepts(11, true, |_| false));
        assert!(fg.lost.load(Ordering::Acquire));

        let mut pending = Activation(Some(10));
        assert!(pending.observe(10, 12));
        assert!(!pending.observe(11, 12));
        assert!(!pending.observe(0, 12));
        assert!(pending.observe(12, 12));
        assert!(pending.0.is_none());
        // If the hook saw activation, it already replaced the old source.
        assert!(!Activation(Some(12)).observe(10, 12));
    }

    #[test]
    fn startup_move_and_empty_replacement_have_different_right_click_ownership() {
        for (x, y, owned) in [
            (155, 178, true),
            (300, 210, true),
            (111, 160, true),
            (220, 230, true),
            (900, 550, false),
        ] {
            let mut queue = Queue::new(Mode::Normal);
            assert!(queue.push(Pointer {
                message: WM_LBUTTONDOWN,
                point: IntPoint::new(112, 110)
            }));
            assert!(queue.push(Pointer {
                message: WM_LBUTTONUP,
                point: IntPoint::new(300, 210)
            }));
            let Selection::Manual(area) = queue.selection else {
                panic!("expected manual selection")
            };
            queue.selection = Selection::measured(area, IntRect::new(0, 0, 1920, 1080), 1.);
            let mut send = |message, x, y| {
                queue.push(Pointer {
                    message,
                    point: IntPoint::new(x, y),
                })
            };
            assert!(send(WM_LBUTTONDOWN, x, y));
            assert!(send(WM_LBUTTONUP, if y == 230 { x } else { x + 50 }, y));
            assert!(send(WM_RBUTTONDOWN, x, y));
            assert!(send(WM_RBUTTONUP, x, y));
            assert_eq!(send(WM_LBUTTONDOWN, 66, 77), owned);
            assert_eq!(send(WM_LBUTTONUP, 400, 350), owned);
            let events = queue.finish();
            if owned {
                assert_eq!(events.len(), 2);
                assert_eq!(events[0].point, IntPoint::new(66, 77));
                assert_eq!(events[1].point, IntPoint::new(400, 350));
            } else {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].message, WM_RBUTTONDOWN);
            }
        }
    }

    #[test]
    #[ignore = "needs a Windows desktop for monitor bounds and scale"]
    fn startup_measurement_message_cannot_restore_a_cleared_selection() {
        // A private thread owns both the Windows message queue and INPUT.
        // Do not install a system hook or send events to the user's desktop.
        thread::spawn(|| {
            let mut msg = MSG::default();
            unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
            let tid = unsafe { GetCurrentThreadId() };
            for reset in [false, true] {
                let mut queue = Queue::new(Mode::Normal);
                for (message, x, y) in [(WM_LBUTTONDOWN, 112, 110), (WM_LBUTTONUP, 300, 210)] {
                    assert!(queue.push(Pointer {
                        message,
                        point: IntPoint::new(x, y),
                    }));
                }
                INPUT.set(Some(Pending {
                    started: Instant::now(),
                    foreground: Arc::new(Foreground::new(0)),
                    queue,
                }));
                assert_ne!(
                    unsafe { PostThreadMessageW(tid, MEASURE_SELECTION, 0, 0) },
                    0
                );
                if reset {
                    INPUT.with_borrow_mut(|slot| {
                        assert!(slot.as_mut().unwrap().queue.push(Pointer {
                            message: WM_RBUTTONDOWN,
                            point: IntPoint::new(180, 140),
                        }));
                    });
                }
                assert_ne!(
                    unsafe {
                        PeekMessageW(
                            &mut msg,
                            null_mut(),
                            MEASURE_SELECTION,
                            MEASURE_SELECTION,
                            PM_REMOVE,
                        )
                    },
                    0
                );
                assert!(msg.hwnd.is_null());
                assert_eq!(msg.message, MEASURE_SELECTION);
                measure_selection();
                match (reset, INPUT.take().unwrap().queue.selection) {
                    (true, Selection::Empty) => {}
                    (false, Selection::Measured { bounds, toolbar }) => {
                        assert!(bounds.contains(IntPoint::new(111, 160)));
                        assert!(!toolbar.is_empty());
                    }
                    _ => panic!("late measurement changed selection ownership"),
                }
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn startup_zero_area_drag_then_right_click_releases_the_next_click() {
        for (x, y) in [(80, 20), (20, 80), (20, 20)] {
            let mut queue = Queue::new(Mode::Normal);
            let mut send = |message, x, y| {
                queue.push(Pointer {
                    message,
                    point: IntPoint::new(x, y),
                })
            };
            assert!(send(WM_LBUTTONDOWN, 20, 20));
            assert!(!send(WM_MOUSEMOVE, 50, 50));
            assert!(send(WM_LBUTTONUP, x, y));
            assert!(send(WM_RBUTTONDOWN, x, y));
            assert!(send(WM_RBUTTONUP, x, y));
            assert!(!send(WM_LBUTTONDOWN, 100, 100));
            assert!(!send(WM_LBUTTONUP, 100, 100));
        }
    }

    #[test]
    fn startup_deadline_includes_the_stop_message_and_handoff() {
        assert!(EarlyInput::check_age(Duration::from_millis(449)).is_ok());
        for ms in [450, 451] {
            assert!(EarlyInput::check_age(Duration::from_millis(ms)).is_err());
        }
        let mut input = EarlyInput::replay(vec![]);
        input.started = Instant::now() - LIMIT;
        assert!(input.prepare(null_mut()).is_err());
        assert!(input.finish(null_mut()).is_err());
    }

    #[test]
    fn handoff_keeps_only_the_first_crossing_and_latest_held_motion() {
        let mut queue = Queue::new(Mode::Normal);
        let event = |message, x| Pointer {
            message,
            point: IntPoint::new(x, 10),
        };
        assert!(queue.push(event(WM_LBUTTONDOWN, 0)));
        for x in 1..=800 {
            assert!(!queue.push(event(WM_MOUSEMOVE, x)));
        }
        assert!(!queue.push(event(WM_MOUSEMOVE, 2)));
        assert_eq!(
            queue.finish(),
            [
                event(WM_LBUTTONDOWN, 0),
                event(WM_MOUSEMOVE, 5),
                event(WM_MOUSEMOVE, 2),
            ]
        );
    }

    #[test]
    fn foreground_can_only_change_once_as_our_main_window_hides() {
        let switched = Foreground::new(10);
        assert!(!switched.begin_hide(10, 11));
        assert!(!switched.intercepts(10, true, |_| true));
        let hiding = Foreground::new(10);
        assert!(hiding.begin_hide(10, 10));
        assert!(hiding.intercepts(11, false, |old| old == 10));
        assert!(!hiding.intercepts(12, false, |_| true));

        let fg = Foreground::new(10);
        assert!(fg.accepts(10, |_| false));
        assert!(!fg.accepts(11, |_| true));
        fg.hiding.store(9, Ordering::Release);
        assert!(!fg.accepts(11, |_| true));
        fg.hiding.store(10, Ordering::Release);
        assert!(!fg.accepts(11, |_| false));
        assert!(!fg.accepts(0, |_| true));
        assert!(fg.accepts(11, |old| old == 10));
        assert!(!fg.accepts(12, |_| true));
        fg.hiding.store(0, Ordering::Release);
        assert!(fg.accepts(11, |_| false));
        assert!(!fg.accepts(10, |_| true));
    }
    #[test]
    fn early_mouse_buffer_keeps_clicks_and_turnarounds_and_ignores_unowned_releases() {
        let mut queue = Queue::new(Mode::SilentOcr);
        let event = |message, x| Pointer {
            message,
            point: IntPoint::new(x, -150),
        };
        assert!(!queue.push(event(WM_LBUTTONUP, -300)));
        assert!(!queue.push(event(WM_MOUSEMOVE, -293)));
        assert!(queue.push(event(WM_LBUTTONDOWN, -290)));
        for x in -289..200 {
            assert!(!queue.push(event(WM_MOUSEMOVE, x)));
        }
        assert!(queue.push(event(WM_LBUTTONUP, -288)));
        assert!(queue.push(event(WM_LBUTTONDOWN, 500)));
        assert!(queue.push(event(WM_LBUTTONUP, 500)));
        assert!(queue.push(event(WM_RBUTTONDOWN, 500)));
        assert!(queue.push(event(WM_RBUTTONUP, 500)));
        assert!(!queue.push(event(WM_LBUTTONDOWN, 1)));
        assert_eq!(
            queue.events,
            [
                event(WM_LBUTTONDOWN, -290),
                event(WM_MOUSEMOVE, -285),
                event(WM_LBUTTONUP, -288),
                event(WM_LBUTTONDOWN, 500),
                event(WM_LBUTTONUP, 500),
                event(WM_RBUTTONDOWN, 500)
            ]
        );
    }
}
