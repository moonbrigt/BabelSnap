use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use bs_core::APP_NAME;
use bs_platform::{TrayCommand, TrayConfig, TrayHandle};
use slint::{
    CloseRequestResponse, ComponentHandle, Timer, Weak,
    winit_030::{WinitWindowAccessor, winit},
};
use tokio::sync::mpsc::UnboundedSender;

use crate::{MainWindow, commands::Command, ui_bridge};

#[cfg(windows)]
mod win;

#[cfg(windows)]
thread_local! {
    static AUXILIARY_WINDOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Slint calls the attributes hook synchronously while creating a window adapter.
pub(crate) fn auxiliary_window<T>(create: impl FnOnce() -> T) -> T {
    #[cfg(windows)]
    let previous = AUXILIARY_WINDOW.replace(true);
    let window = create();
    #[cfg(windows)]
    AUXILIARY_WINDOW.set(previous);
    window
}

#[cfg(windows)]
pub(crate) fn auxiliary_attributes(
    attrs: winit::window::WindowAttributes,
) -> winit::window::WindowAttributes {
    use winit::platform::windows::WindowAttributesExtWindows;
    attrs.with_skip_taskbar(AUXILIARY_WINDOW.get())
}

#[derive(Default)]
pub(crate) struct TrayState {
    handle: Option<Box<dyn TrayHandle>>,
    english: bool,
    pub initialized: bool,
}

impl TrayState {
    fn needs_startup_window(&self, started_hidden: bool) -> bool {
        started_hidden && self.initialized && !self.is_supported()
    }

    pub fn is_supported(&self) -> bool {
        self.handle.as_ref().is_some_and(|tray| tray.is_supported())
    }

    pub fn set_language(&mut self, english: bool) {
        if self.english != english {
            self.english = english;
            if let Some(tray) = &self.handle {
                let _ = tray.set_language(english);
            }
        }
    }

    pub fn take_handle(&mut self) -> Option<Box<dyn TrayHandle>> {
        self.handle.take()
    }
}

pub(crate) type SharedTray = Arc<Mutex<TrayState>>;

#[test]
fn hidden_start_waits_for_registration_and_recovers_without_an_active_icon() {
    struct Tray(bool);
    impl TrayHandle for Tray {
        fn set_tooltip(&self, _: &str) -> Result<(), bs_platform::PlatformError> {
            Ok(())
        }
        fn set_language(&self, _: bool) -> Result<(), bs_platform::PlatformError> {
            Ok(())
        }
        fn is_supported(&self) -> bool {
            self.0
        }
    }
    let mut state = TrayState::default();
    assert!(!state.needs_startup_window(true));
    state.initialized = true;
    assert!(state.needs_startup_window(true));
    assert!(!state.needs_startup_window(false));
    state.handle = Some(Box::new(Tray(true)));
    assert!(!state.needs_startup_window(true));
    state.handle = Some(Box::new(Tray(false)));
    assert!(state.needs_startup_window(true));
    assert!(!state.needs_startup_window(false));
}

pub(crate) fn bind_close(window: &MainWindow, tray: SharedTray, quitting: Arc<AtomicBool>) {
    let weak = window.as_weak();
    window.window().on_close_requested(move || {
        if let Some(window) = weak.upgrade()
            && window.get_ready()
            && window.get_settings().close_to_tray
            && tray.lock().expect("tray state poisoned").is_supported()
            && !quitting.load(Ordering::Acquire)
        {
            let weak = window.as_weak();
            // Slint applies HideWindow after the callback returns.
            Timer::single_shot(Duration::ZERO, move || {
                if weak.upgrade().is_some_and(|ui| !ui.window().is_visible()) {
                    bs_platform::trim_working_set();
                }
            });
        } else {
            quit(&quitting);
        }
        CloseRequestResponse::HideWindow
    });
}

pub(crate) fn start_tray(
    window: &MainWindow,
    tray: SharedTray,
    quitting: Arc<AtomicBool>,
    sender: UnboundedSender<Command>,
) -> io::Result<Option<JoinHandle<()>>> {
    let started_hidden = !window.window().is_visible();
    let weak = window.as_weak();
    let callback = Arc::new(move |command| match command {
        TrayCommand::OpenWindow => wake(&weak, &quitting),
        TrayCommand::UnloadLocalModel => {
            let _ = sender.send(Command::UnloadLocalRuntime);
        }
        #[cfg(target_os = "macos")]
        TrayCommand::Capture => {
            let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_capture_now());
        }
        #[cfg(target_os = "macos")]
        TrayCommand::ToggleSelection => {
            let _ = weak
                .upgrade_in_event_loop(|ui| ui.invoke_selection_pause(!ui.get_selection_paused()));
        }
        TrayCommand::Quit => {
            let quitting = quitting.clone();
            let _ = slint::invoke_from_event_loop(move || quit(&quitting));
        }
    });
    let english = ui_bridge::english(window);
    let setup = move || {
        let result = tray_config(english).and_then(|config| {
            bs_platform::start_tray(config, callback.clone()).map_err(io::Error::other)
        });
        let mut state = tray.lock().expect("tray state poisoned");
        if let Ok(Some(handle)) = result {
            let _ = handle.set_language(state.english);
            state.handle = Some(handle);
        } else if let Err(error) = result {
            eprintln!("{APP_NAME}: {error}");
        }
        state.initialized = true;
        // Make the decision once, at registration. Later temporary hides
        // (for example while capturing on Linux) are unrelated to startup.
        if state.needs_startup_window(started_hidden) {
            drop(state);
            callback(TrayCommand::OpenWindow);
        }
    };
    #[cfg(target_os = "macos")]
    {
        setup();
        Ok(None)
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::thread::Builder::new()
            .name("babelsnap-tray-setup".into())
            .spawn(setup)
            .map(Some)
    }
}

fn tray_config(english: bool) -> io::Result<TrayConfig> {
    let pixels = slint::Image::load_from_data(include_bytes!("../assets/icon.png"), Some("png"))
        .ok()
        .and_then(|image| image.to_rgba8())
        .ok_or_else(|| io::Error::other("could not decode the embedded tray icon"))?;
    Ok(TrayConfig {
        tooltip: APP_NAME.into(),
        icon_rgba: pixels.as_bytes().into(),
        icon_width: pixels.width(),
        icon_height: pixels.height(),
        #[cfg(target_os = "macos")]
        icon_png: include_bytes!("../assets/icon.png").to_vec(),
        icon_ico: include_bytes!("../assets/icon.ico").to_vec(),
        english,
    })
}

pub(crate) fn quit(quitting: &AtomicBool) {
    if !quitting.swap(true, Ordering::AcqRel)
        && let Err(error) = slint::quit_event_loop()
    {
        eprintln!("{APP_NAME}: {error}");
    }
}

pub(crate) fn wake(window: &Weak<MainWindow>, quitting: &Arc<AtomicBool>) {
    use bs_platform::diagnostics::{Stage, Trace};
    let trace = Trace::start();
    let quitting = quitting.clone();
    let _ = window.upgrade_in_event_loop(move |window| {
        trace.step(Stage::WindowShow);
        if !quitting.load(Ordering::Acquire)
            && let Err(error) = show(&window, true, &quitting)
        {
            eprintln!("{APP_NAME}: {error}");
        } else if window.get_ready() && window.window().is_visible() {
            trace.step(Stage::WindowReady);
        }
    });
}

pub(crate) fn show(
    window: &MainWindow,
    focus: bool,
    quitting: &Arc<AtomicBool>,
) -> Result<(), slint::PlatformError> {
    // Winit has no measured size before the first native window. After a hide
    // Slint retains the user's size and position, even when the HWND is gone.
    let first_show = cfg!(windows) && window.window().size().width == 0;
    #[cfg(target_os = "windows")]
    if !window.window().is_visible() {
        // Slint retains the last outer position when it destroys a hidden native window.
        let position = window.window().position();
        let size = window.window().size();
        if size.width > 0
            && size.height > 0
            && let Some((x, y)) =
                bs_platform::clamp_window_position(position.x, position.y, size.width, size.height)
        {
            window
                .window()
                .set_position(slint::PhysicalPosition::new(x, y));
        }
    }
    window.show()?;
    if (focus || cfg!(target_os = "windows"))
        && window
            .window()
            .with_winit_window(|native| prepare_native_window(native, first_show, focus, quitting))
            .transpose()?
            .is_none()
    {
        let weak = window.as_weak();
        let quitting = quitting.clone();
        // Slint may defer native window creation until the event loop's next resume.
        slint::spawn_local(async move {
            if let Some(window) = weak.upgrade()
                && let Ok(native) = window.window().winit_window().await
                && window.window().is_visible()
                && let Err(error) = prepare_native_window(&native, first_show, focus, &quitting)
            {
                eprintln!("{APP_NAME}: {error}");
                quit(&quitting);
            }
        })
        .map_err(|error| slint::PlatformError::OtherError(Box::new(error)))?;
    }
    Ok(())
}

fn prepare_native_window(
    native: &winit::window::Window,
    first_show: bool,
    focus: bool,
    quitting: &Arc<AtomicBool>,
) -> Result<(), slint::PlatformError> {
    #[cfg(not(windows))]
    let _ = (first_show, quitting);
    if focus && native.is_minimized() == Some(true) {
        native.set_minimized(false);
    }
    #[cfg(target_os = "windows")]
    {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = native.window_handle()
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            let hwnd = handle.hwnd.get() as _;
            win::bind_session_shutdown(hwnd, quitting)
                .map_err(|error| slint::PlatformError::OtherError(Box::new(error)))?;
            crate::capture::set_brand_icon(hwnd);
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(position) = native.outer_position() {
        let size = native.outer_size();
        let origin = bs_core::IntPoint::new(position.x, position.y);
        let adjusted = if first_show && let Some(work) = bs_platform::popup_work_area(origin) {
            // On a high-DPI display even the default *client* size can
            // fill the work area. Include the measured frame and title bar.
            let inner = native.inner_size();
            let available = |outside: u32, inside: u32, limit: i32| {
                inside
                    .saturating_sub(outside.saturating_sub(limit.max(1) as u32))
                    .max(1)
            };
            let fit = winit::dpi::PhysicalSize::new(
                available(size.width, inner.width, work.width),
                available(size.height, inner.height, work.height),
            );
            if fit != inner {
                let _ = native.request_inner_size(fit);
            }
            let target = bs_platform::clamp_to_work_area(origin, size.width, size.height, work);
            (origin != target).then_some((target.x, target.y))
        } else {
            bs_platform::clamp_window_position(position.x, position.y, size.width, size.height)
        };
        if let Some((x, y)) = adjusted {
            native.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
    }
    if focus {
        native.focus_window();
    }
    Ok(())
}
