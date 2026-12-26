//! The session lease allows one active overlay. A zero-capacity handoff
//! reuses only an idle thread, never queues a capture or blocks the UI.
use std::{
    cell::Cell,
    io,
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub(super) struct OverlayThread(Cell<Option<SyncSender<Job>>>);

impl OverlayThread {
    pub(super) fn start(&self, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let mut job: Job = Box::new(job);
        if let Some(idle) = self.0.take() {
            match idle.try_send(job) {
                Ok(()) => {
                    self.0.set(Some(idle));
                    return Ok(());
                }
                // The thread may be unwinding or crossing its idle deadline.
                // The returned job still belongs to the caller in both cases.
                Err(TrySendError::Full(task) | TrySendError::Disconnected(task)) => job = task,
            }
        }
        let (offer, take) = mpsc::sync_channel::<Job>(0);
        thread::Builder::new()
            .name("capture-overlay".into())
            .spawn(move || {
                job();
                while let Some(next) = wait_for_session(&take) {
                    next();
                }
            })?;
        self.0.set(Some(offer));
        Ok(())
    }
}

// Release the native thread before the idle tray trim. PeekMessage also
// processes synchronous messages to Windows-owned helper windows.
fn wait_for_session(inbox: &Receiver<Job>) -> Option<Job> {
    let idle = Instant::now();
    while idle.elapsed() < Duration::from_secs(2) && queue_empty() {
        match inbox.recv_timeout(Duration::from_millis(50)) {
            Ok(task) => return Some(task),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    None
}

// Do not reuse a message queue with a pending quit, timer or input event.
// All session-owned windows and the annotation focus guard are gone here.
fn queue_empty() -> bool {
    let mut message = MSG::default();
    unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::PostQuitMessage;

    thread_local! {
        static LIFETIME: Cell<Option<mpsc::Sender<()>>> = const { Cell::new(None) };
    }

    fn observe_thread(worker: &OverlayThread, quit: bool) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        worker
            .start(move || {
                assert!(queue_empty());
                if quit {
                    unsafe { PostQuitMessage(0) };
                }
                tx.send(()).unwrap();
                LIFETIME.set(Some(tx));
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        rx
    }

    #[test]
    fn pending_quit_retires_the_queue_and_the_next_capture_starts_clean() {
        let worker = OverlayThread::default();
        let quitting = observe_thread(&worker, true);
        assert_eq!(
            quitting.recv_timeout(Duration::from_secs(1)),
            Err(RecvTimeoutError::Disconnected)
        );
        let active = observe_thread(&worker, false);
        drop(worker);
        assert_eq!(
            active.recv_timeout(Duration::from_secs(1)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn idle_thread_releases_and_a_later_request_is_not_lost() {
        let worker = OverlayThread::default();
        let done = observe_thread(&worker, false);
        assert_eq!(
            done.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected)
        );
        let _next = observe_thread(&worker, false);
    }
}
