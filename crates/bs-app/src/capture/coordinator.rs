#[cfg(not(windows))]
use super::CaptureWork;
#[cfg(not(windows))]
use super::image::Source;
use super::{Mode, Result, ocr_window, pin_window};
#[cfg(windows)]
use super::{
    image,
    overlay_jobs::ReadyText,
    win_overlay::{self, Action, Export},
    win_scroll_host,
};
use crate::{
    MainWindow,
    commands::Command,
    ui_bridge::{Bridge, toast},
};
use bs_platform::CapturedFrame;
#[cfg(not(windows))]
use bs_platform::{PlatformBundle, ScreenCapturer};
use slint::ComponentHandle;
#[cfg(windows)]
use slint::winit_030::{
    WinitWindowAccessor,
    winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
};
use std::{cell::Cell, future::Future, path::PathBuf, rc::Rc};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

pub(super) enum Output {
    Cancelled,
    Notice(String),
    Pin {
        frame: CapturedFrame,
        translated: Option<(CapturedFrame, bool)>,
        #[cfg(windows)]
        review: Option<ReadyText>,
        origin: bs_core::IntPoint,
    },
    SilentOcr(
        CapturedFrame,
        bs_core::IntRect,
        super::silent_ocr::ConfirmedClipboard,
    ),
    #[cfg(windows)]
    Recognized(CapturedFrame, ReadyText, bs_core::IntPoint),
    #[cfg(not(windows))]
    Ocr(CapturedFrame),
    #[cfg(not(windows))]
    Translate(CapturedFrame),
}
#[cfg(windows)]
fn capture(
    launch: Launch,
    hiding: bool,
    directory: PathBuf,
    sender: UnboundedSender<Command>,
    mode: Mode,
    english: bool,
    bindings: crate::shortcuts::Bindings,
) -> Result<Output> {
    let session = launch.guard(mode);
    if !session.is_current() {
        return Ok(Output::Cancelled);
    }
    let _typing = super::win_input::AnnotationFocus::bind(sender.clone());
    bs_capture::overlay_ui::OverlayPainter::prepare_fonts();
    if hiding {
        bs_platform::CaptureHideGuard::wait_until_hidden();
        if let Some(input) = &launch.early {
            input.hidden();
        }
    }
    if let Some(input) = &launch.early
        && !input.source_active()?
    {
        return Ok(Output::Cancelled);
    }
    let desktop = super::painting::Canvas::grab(launch.trace)?;
    if let Some(input) = &launch.early
        && !input.source_active()?
    {
        return Ok(Output::Cancelled);
    }
    let bounds = desktop.0.bounds;
    let mut notice = String::new();
    let mut recognized = None;
    let mut silent_clipboard = None;
    let Some((action, mut selected)) = win_overlay::run(
        desktop,
        launch,
        mode,
        english,
        bindings,
        sender,
        |action, image, text| {
            if !session.is_current() {
                return Ok(Export::Done);
            }
            recognized = text;
            notice = match action {
                Action::Save => {
                    let Some(message) = super::native::save_png_as(&directory, |out| {
                        session.check()?;
                        image.write(out)?;
                        session.check()
                    })?
                    else {
                        return Ok(Export::Cancelled);
                    };
                    message
                }
                Action::Copy => {
                    let ready = image.materialize()?;
                    session.check()?;
                    image::copy(&ready)?;
                    crate::view_model::tr(english, "已复制截图", "Screenshot copied").into()
                }
                Action::SilentOcr => {
                    // The overlay still owns focus. The user can copy in another window
                    // as soon as session() restores it, even while we crop a large frame.
                    silent_clipboard = Some(super::silent_ocr::ConfirmedClipboard::capture());
                    return Ok(Export::Done);
                }
                _ => return Ok(Export::Done),
            };
            Ok(Export::Done)
        },
    )?
    else {
        return Ok(Output::Cancelled);
    };
    let origin = bs_core::IntPoint::new(bounds.x + selected.rect.x, bounds.y + selected.rect.y);
    match action {
        Action::Scroll => {
            let region = bs_core::IntRect::new(
                origin.x,
                origin.y,
                selected.rect.width,
                selected.rect.height,
            );
            drop(selected);
            match win_scroll_host::run(bounds, region, &directory, english, session)? {
                win_scroll_host::Outcome::Cancelled => Ok(Output::Cancelled),
                win_scroll_host::Outcome::Notice(message) => Ok(Output::Notice(message)),
                #[cfg(test)]
                win_scroll_host::Outcome::Complete(_) => unreachable!("test-only export"),
            }
        }
        Action::Save | Action::Copy => Ok(Output::Notice(notice)),
        Action::Pin => {
            let translated = selected.translated.take();
            Ok(Output::Pin {
                frame: selected.materialize()?,
                translated,
                review: recognized,
                origin,
            })
        }
        Action::SilentOcr => Ok(Output::SilentOcr(
            selected.materialize()?,
            bs_core::IntRect::new(
                origin.x,
                origin.y,
                selected.rect.width,
                selected.rect.height,
            ),
            silent_clipboard.ok_or(crate::view_model::tr(
                english,
                "选区已失效，请重新识别",
                "Selection expired. Run OCR again.",
            ))?,
        )),
        Action::Ocr => Ok(Output::Recognized(
            selected.materialize()?,
            recognized.ok_or("识别结果已失效")?,
            origin,
        )),
        Action::Translate => Err("截图翻译结果已失效".into()),
    }
}
pub(super) async fn receive<T>(
    rx: oneshot::Receiver<crate::controller::AppResult<T>>,
    english: bool,
) -> Result<T> {
    rx.await
        .map_err(|_| {
            crate::view_model::tr(
                english,
                "截图服务已关闭，请重启应用",
                "Capture service stopped. Restart the app.",
            )
        })?
        .map_err(|e| crate::feedback::error(&e, english))
}
async fn present(
    output: Output,
    ui: &MainWindow,
    sender: UnboundedSender<Command>,
    directory: PathBuf,
) -> Result<()> {
    let english = crate::ui_bridge::english(ui);
    match output {
        Output::Cancelled => Ok(()),
        Output::Notice(message) => {
            toast(ui, message, false);
            Ok(())
        }
        Output::Pin {
            frame,
            translated,
            #[cfg(windows)]
            review,
            origin,
        } => {
            #[cfg(windows)]
            let hint = review.as_ref().map_or("", |r| r.hint(english));
            let pin = pin_window::open_for(
                bs_core::ModuleId::Capture,
                frame,
                translated,
                #[cfg(windows)]
                review,
                origin,
                directory,
                sender,
            )?;
            pin.global::<crate::I18n>().set_english(english);
            #[cfg(windows)]
            if pin.get_is_translated() {
                pin.set_message(hint.into());
            }
            Ok(())
        }
        Output::SilentOcr(frame, region, clipboard) => {
            // Recognition can outlive the overlay and overlap a later capture.
            #[cfg(windows)]
            let _recognition = RecognitionGuard::start();
            super::silent_ocr::present(ui, sender, frame, region, clipboard).await;
            Ok(())
        }
        #[cfg(windows)]
        Output::Recognized(frame, ready, origin) => {
            ocr_window::open_with_pin(frame, ready, origin, directory, sender, english).map(|_| ())
        }
        #[cfg(not(windows))]
        Output::Ocr(frame) => {
            let frame = std::sync::Arc::new(frame);
            toast(
                ui,
                crate::view_model::tr(english, "正在识别截图…", "Recognizing text…").into(),
                false,
            );
            let (tx, rx) = oneshot::channel();
            sender
                .send(Command::CaptureWork(CaptureWork::Recognize(
                    bs_core::ModuleId::Capture,
                    frame.clone(),
                    tx,
                    Default::default(),
                )))
                .map_err(|_| "截图服务已关闭")?;
            let text = receive(rx, english).await?;
            ocr_window::open(std::sync::Arc::unwrap_or_clone(frame), text, sender)?
                .global::<crate::I18n>()
                .set_english(english);
            toast(
                ui,
                crate::view_model::tr(english, "截图识别完成", "Text recognized").into(),
                false,
            );
            Ok(())
        }
        #[cfg(not(windows))]
        Output::Translate(frame) => {
            let frame = std::sync::Arc::new(frame);
            let trace = bs_platform::diagnostics::Trace::start();
            toast(
                ui,
                crate::view_model::tr(english, "正在翻译截图…", "Translating…").into(),
                false,
            );
            let (tx, rx) = oneshot::channel();
            sender
                .send(Command::CaptureWork(CaptureWork::Translate(
                    bs_core::ModuleId::Capture,
                    frame.clone(),
                    tx,
                    Default::default(),
                )))
                .map_err(|_| "截图服务已关闭")?;
            match receive(rx, english).await?.for_display(trace, &frame) {
                super::CaptureTranslation::Image(image) => ocr_window::translated(*image, english)?,
                super::CaptureTranslation::Text(text) => {
                    ocr_window::open(std::sync::Arc::unwrap_or_clone(frame), text, sender)?
                        .global::<crate::I18n>()
                        .set_english(english);
                }
            }
            trace.step(bs_platform::diagnostics::Stage::ImageDelivered);
            toast(
                ui,
                crate::view_model::tr(english, "截图翻译完成", "Screenshot translated").into(),
                false,
            );
            Ok(())
        }
    }
}

use std::sync::atomic::{AtomicBool, Ordering};
static ACTIVE: AtomicBool = AtomicBool::new(false);

// One desktop overlay can outlive the Slint window that launched it. Keep the
// two features independent, including disable followed by an immediate enable.
#[cfg(windows)]
mod sessions {
    use std::sync::atomic::{AtomicU64, Ordering};
    static OVERLAY: AtomicU64 = AtomicU64::new(0);
    static SILENT: AtomicU64 = AtomicU64::new(0);

    #[derive(Clone, Copy)]
    pub(crate) struct SessionGuard {
        generation: &'static AtomicU64,
        id: u64,
    }
    impl Default for SessionGuard {
        fn default() -> Self {
            Self::capture(&OVERLAY)
        }
    }
    impl SessionGuard {
        fn capture(generation: &'static AtomicU64) -> Self {
            Self {
                generation,
                id: generation.load(Ordering::Acquire),
            }
        }
        #[cfg(test)]
        pub(crate) fn expired() -> Self {
            static CLOSED: AtomicU64 = AtomicU64::new(1);
            Self {
                generation: &CLOSED,
                id: 0,
            }
        }
        pub(super) fn silent() -> Self {
            Self::capture(&SILENT)
        }
        pub(crate) fn check(self) -> super::Result<()> {
            if self.is_current() {
                Ok(())
            } else {
                Err("截图已关闭".into())
            }
        }
        pub(crate) fn is_current(self) -> bool {
            self.id == self.generation.load(Ordering::Acquire)
        }
    }
    pub(crate) fn cancel_session(module: bs_core::ModuleId) {
        let counter = match module {
            bs_core::ModuleId::Capture => &OVERLAY,
            bs_core::ModuleId::SilentOcr => &SILENT,
            _ => return,
        };
        counter.fetch_add(1, Ordering::AcqRel);
    }
    #[test]
    fn a_later_launch_does_not_revive_a_disabled_overlay() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let old = SessionGuard::capture(&COUNTER);
        COUNTER.fetch_add(1, Ordering::AcqRel);
        assert!(SessionGuard::capture(&COUNTER).is_current());
        assert!(!old.is_current());
    }
}
#[cfg(windows)]
pub(crate) use sessions::{SessionGuard, cancel_session};

pub(crate) struct Launch {
    #[cfg(windows)]
    normal: SessionGuard,
    #[cfg(windows)]
    silent: SessionGuard,
    #[cfg(windows)]
    pub(super) trace: bs_platform::diagnostics::Trace,
    #[cfg(windows)]
    pub(super) early: Option<super::win_input::EarlyInput>,
}

impl Default for Launch {
    fn default() -> Self {
        Self {
            #[cfg(windows)]
            normal: SessionGuard::default(),
            #[cfg(windows)]
            silent: SessionGuard::silent(),
            #[cfg(windows)]
            trace: bs_platform::diagnostics::Trace::start(),
            #[cfg(windows)]
            early: None,
        }
    }
}

impl Launch {
    #[cfg(windows)]
    pub(super) fn guard(&self, mode: Mode) -> SessionGuard {
        match mode {
            Mode::Normal => self.normal,
            Mode::SilentOcr => self.silent,
        }
    }

    pub(crate) fn start(hotkey: Option<Mode>) -> Option<Self> {
        let launch = Self::default();
        #[cfg(not(windows))]
        let _ = hotkey;
        #[cfg(windows)]
        if let Some(mode) = hotkey {
            if ACTIVE.load(Ordering::Acquire) {
                return None;
            }
            // A second hotkey must not overtake the first while its hook is
            // installing. An unavailable hook still allows native-only input.
            let early = super::win_input::EarlyInput::arm(mode).ok()?;
            return Some(Self { early, ..launch });
        }
        Some(launch)
    }
}

thread_local! {
    static HOTKEY: Cell<Option<Launch>> = const { Cell::new(None) };
    #[cfg(windows)]
    static IDLE: slint::Timer = slint::Timer::default();
    #[cfg(windows)]
    static RECOGNIZING: Cell<usize> = const { Cell::new(0) };
}

#[cfg(windows)]
struct RecognitionGuard;

#[cfg(windows)]
impl RecognitionGuard {
    fn start() -> Self {
        RECOGNIZING.set(RECOGNIZING.get() + 1);
        Self
    }
}

#[cfg(windows)]
impl Drop for RecognitionGuard {
    fn drop(&mut self) {
        RECOGNIZING.set(RECOGNIZING.get() - 1);
        if RECOGNIZING.get() == 0 {
            schedule_tray_trim();
        }
    }
}

#[cfg(windows)]
pub(crate) fn schedule_tray_trim() {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{
            EnumThreadWindows, GWL_EXSTYLE, GetWindowLongW, IsWindowVisible, WS_EX_NOACTIVATE,
            WS_EX_TRANSPARENT,
        },
    };
    unsafe extern "system" fn idle_window(hwnd: HWND, _: LPARAM) -> i32 {
        // Winit's transparent, non-activating event target stays WS_VISIBLE
        // even when all application windows have been hidden.
        const PASSIVE: u32 = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        unsafe {
            i32::from(
                IsWindowVisible(hwnd) == 0
                    || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & PASSIVE == PASSIVE,
            )
        }
    }

    // The worker has dropped the snapshot and DIB. GDI can still have the
    // desktop mapped. Debounce bursts and leave visible pins/editors alone.
    IDLE.with(|timer| {
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(2500),
            || {
                if RECOGNIZING.get() == 0
                    && !ACTIVE.load(Ordering::Acquire)
                    && unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(idle_window), 0) } != 0
                {
                    bs_platform::trim_working_set();
                }
            },
        );
    });
}

/// Slint callbacks are synchronous. Scope the hotkey timestamp to this one invocation.
pub(crate) fn trigger(ui: &MainWindow, mode: Mode, launch: Launch) {
    #[cfg(windows)]
    let mut launch = launch;
    #[cfg(windows)]
    if let Some(input) = &mut launch.early {
        match input.ready() {
            Ok(true) => {}
            Ok(false) => {
                // Never hide the main window before the hook owns early presses.
                // Let Slint service messages until registration completes.
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::from_millis(1), move || {
                    if let Some(ui) = weak.upgrade()
                        && launch.guard(mode).is_current()
                    {
                        trigger(&ui, mode, launch);
                    }
                });
                return;
            }
            Err(error) => {
                toast(ui, error, true);
                return;
            }
        }
    }
    let previous = HOTKEY.replace(Some(launch));
    ui.invoke_launch_capture(match mode {
        Mode::Normal => crate::CaptureMode::Normal,
        Mode::SilentOcr => crate::CaptureMode::SilentOcr,
    });
    HOTKEY.set(previous);
}
pub(super) struct SessionLease;
impl SessionLease {
    pub fn acquire() -> Option<Self> {
        if ACTIVE.swap(true, Ordering::AcqRel) {
            None
        } else {
            Some(Self)
        }
    }

    async fn run_overlay<T>(self, overlay: impl Future<Output = T>) -> T {
        let output = overlay.await;
        drop(self);
        output
    }
}
impl Drop for SessionLease {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
        // A pin can close while its editor still holds this lease.
        #[cfg(windows)]
        schedule_tray_trim();
    }
}
pub fn bind(bridge: &Rc<Bridge>, ui: &MainWindow) {
    #[cfg(windows)]
    let worker = super::overlay_thread::OverlayThread::default();
    ui.on_launch_capture(bridge.listen(move |b, ui, mode: crate::CaptureMode| {
        #[cfg(windows)]
        let launch = HOTKEY.take().unwrap_or_default();
        let mode = match mode {
            crate::CaptureMode::Normal => Mode::Normal,
            crate::CaptureMode::SilentOcr => Mode::SilentOcr,
        };
        #[cfg(windows)]
        let session = launch.guard(mode);
        let Some(lease) = SessionLease::acquire() else {
            return;
        };
        let (hide, directory, bindings) = {
            let state = b.state.lock().expect("UI state poisoned");
            let Some(s) = &state.snapshot else { return };
            if !s.labs.is_enabled(mode.module()) {
                return;
            }
            (
                s.capture.hide_main_window_on_capture && mode != Mode::SilentOcr,
                s.general.results_directory.clone(),
                crate::shortcuts::Bindings::for_snapshot(s),
            )
        };
        #[cfg(windows)]
        let handle = ui
            .window()
            .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
                _ => None,
            })
            .flatten();
        #[cfg(windows)]
        let guard = if hide && ui.window().is_visible() {
            let Some(h) = handle else {
                toast(ui, "无法获取主窗口句柄".into(), true);
                return;
            };
            if launch
                .early
                .as_ref()
                .is_some_and(|input| !input.begin_hide(h))
            {
                return;
            }
            Some(bs_platform::CaptureHideGuard::hide(h))
        } else {
            None
        };
        #[cfg(not(windows))]
        let restore = hide && ui.window().is_visible();
        #[cfg(not(windows))]
        if restore && let Err(e) = ui.hide() {
            toast(ui, e.to_string(), true);
            return;
        }
        let (tx, rx) = oneshot::channel();
        #[cfg(windows)]
        let dest = directory.clone();
        #[cfg(windows)]
        let capture_sender = b.sender.clone();
        #[cfg(windows)]
        let hiding = guard.is_some();
        let english = crate::ui_bridge::english(ui);
        let run = move || {
            #[cfg(windows)]
            {
                launch
                    .trace
                    .step(bs_platform::diagnostics::Stage::CaptureDispatch);
                let _ = tx.send(capture(
                    launch,
                    hiding,
                    dest,
                    capture_sender,
                    mode,
                    english,
                    bindings,
                ));
            }
            #[cfg(not(windows))]
            let _ = bindings;
            #[cfg(not(windows))]
            let _ = tx.send(
                PlatformBundle
                    .capture_virtual_desktop_rgba()
                    .map_err(|e| e.to_string()),
            );
        };
        #[cfg(windows)]
        let launched = worker.start(run);
        #[cfg(not(windows))]
        let launched = std::thread::Builder::new()
            .name("capture-overlay".into())
            .spawn(run);
        if launched.is_err() {
            #[cfg(not(windows))]
            if restore {
                let _ = ui.show();
            }
            toast(ui, "无法启动截图线程".into(), true);
            return;
        }

        let weak = ui.as_weak();
        let sender = b.sender.clone();
        #[cfg(windows)]
        IDLE.with(slint::Timer::stop);
        let _ = slint::spawn_local(async move {
            let output = lease
                .run_overlay(async {
                    let output = rx.await.unwrap_or_else(|_| Err("截图线程已停止".into()));
                    #[cfg(windows)]
                    {
                        drop(guard);
                        output
                    }
                    #[cfg(not(windows))]
                    match output {
                        Ok(snapshot) => {
                            super::slint_overlay::capture(
                                Source::Desktop(snapshot),
                                &directory,
                                mode,
                                english,
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    }
                })
                .await;
            if let Some(ui) = weak.upgrade() {
                #[cfg(not(windows))]
                if restore {
                    let _ = ui.show();
                }
                #[cfg(windows)]
                if !session.is_current() {
                    return;
                }
                let result = match output {
                    Ok(o) => present(o, &ui, sender, directory).await,
                    Err(e) => Err(e),
                };
                if let Err(error) = result {
                    toast(&ui, error, true);
                }
            }
        });
    }));
}

#[cfg(test)]
#[tokio::test]
async fn silent_ocr_background_work_does_not_hold_the_overlay_lease() {
    use std::task::{Context, Poll, Waker};

    let (overlay_closed, overlay) = oneshot::channel();
    let (ocr_finished, ocr) = oneshot::channel();
    let lease = SessionLease::acquire().unwrap();
    let mut session = std::pin::pin!(async {
        lease.run_overlay(overlay).await.unwrap();
        ocr.await.unwrap();
    });
    let mut context = Context::from_waker(Waker::noop());
    assert!(session.as_mut().poll(&mut context).is_pending());
    assert!(SessionLease::acquire().is_none(), "overlay is still open");

    overlay_closed.send(()).unwrap();
    assert!(session.as_mut().poll(&mut context).is_pending());
    // Normal Capture and Silent OCR enter through this same lease.
    let next_overlay = SessionLease::acquire().expect("OCR is pending but the overlay is closed");
    ocr_finished.send(()).unwrap();
    assert_eq!(session.as_mut().poll(&mut context), Poll::Ready(()));
    assert!(
        SessionLease::acquire().is_none(),
        "the next overlay still owns the lease"
    );
    #[cfg(windows)]
    IDLE.with(slint::Timer::stop);
    drop(next_overlay);
    #[cfg(windows)]
    assert!(IDLE.with(slint::Timer::running));
    assert!(SessionLease::acquire().is_some());
}

#[cfg(all(windows, test))]
#[test]
fn cancelling_the_last_silent_ocr_rearms_tray_trim() {
    use std::task::{Context, Waker};

    let first = RecognitionGuard::start();
    let mut pending = Box::pin(async {
        let _recognition = RecognitionGuard::start();
        std::future::pending::<()>().await;
    });
    let mut context = Context::from_waker(Waker::noop());
    assert!(pending.as_mut().poll(&mut context).is_pending());
    assert_eq!(RECOGNIZING.get(), 2);
    // Simulate the overlay's single-shot timer expiring while OCR is busy.
    IDLE.with(slint::Timer::stop);
    drop(first);
    assert_eq!(RECOGNIZING.get(), 1);
    assert!(!IDLE.with(slint::Timer::running));
    drop(pending);
    assert_eq!(RECOGNIZING.get(), 0);
    assert!(IDLE.with(slint::Timer::running));
}

#[cfg(all(windows, test))]
#[test]
fn failed_export_does_not_truncate_a_previous_screenshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("截图.png");
    std::fs::write(&path, b"previous").unwrap();
    let result = super::native::write_png(&path, |out| {
        out.write_all(b"incomplete").unwrap();
        Err("encode failed".into())
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"previous");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[cfg(all(windows, test))]
#[test]
fn scroll_completion_exports_the_stitched_pixels() {
    use bs_core::{FrameView, ScrollSession};
    let directory = tempfile::tempdir().unwrap();
    let rgba = (0_u8..80)
        .flat_map(|y| {
            (0_u8..64).flat_map(move |x| {
                [
                    x.wrapping_mul(17) ^ y.wrapping_mul(53),
                    y.wrapping_mul(73),
                    x ^ y,
                    255,
                ]
            })
        })
        .collect::<Vec<_>>();
    let session = || {
        let mut s =
            ScrollSession::new(FrameView::rgba(64, 64, &rgba[..64 * 64 * 4]), 200, false).unwrap();
        s.append_frame(FrameView::rgba(64, 64, &rgba[16 * 64 * 4..]))
            .unwrap();
        assert_eq!(s.total_height(), 80);
        s
    };
    let path = directory.path().join("滚动选区.png");
    let (retained, failed) = win_scroll_host::export_scroll(
        session(),
        Some(directory.path()),
        false,
        SessionGuard::default(),
    );
    assert!(failed.is_err());
    assert_eq!(retained.total_height(), 80);
    win_scroll_host::export_scroll(retained, Some(&path), false, SessionGuard::default())
        .1
        .unwrap();
    let files = std::fs::read_dir(directory.path())
        .unwrap()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path(), path);
    let png = slint::Image::load_from_path(&files[0].path()).unwrap();
    let pixels = png.to_rgba8().unwrap();
    assert_eq!((pixels.width(), pixels.height()), (64, 80));
    assert_eq!(pixels.as_bytes(), rgba.as_slice());

    // Only the private window station has a clipboard reserved for this test.
    if std::env::var_os("BABELSNAP_PRIVATE_CLIPBOARD_REVIEW").is_some() {
        win_scroll_host::export_scroll(session(), None, false, SessionGuard::default())
            .1
            .unwrap();
        let copied = crate::ui_bridge::with_clipboard(|c| c.get_image()).unwrap();
        assert_eq!((copied.width, copied.height), (64, 80));
        assert_eq!(copied.bytes.as_ref(), rgba.as_slice());
    }
}
