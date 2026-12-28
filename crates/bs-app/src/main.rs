#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod capture;
mod commands;
mod controller;
mod desktop;
mod developer;
mod feedback;
mod history_work;
mod hotkey_recorder;
mod io_ui;
mod io_work;
mod jobs;
mod labels;
mod model_files;
mod model_view;
mod models;
mod pool_ui;
#[cfg(windows)]
mod save_dialog;
mod selection;
mod shortcuts;
mod translation_ui;
mod ui_bridge;
mod ui_events;
mod update;
mod update_ui;
mod view_model;

#[cfg(test)]
mod tests;
#[cfg(all(test, windows))]
mod update_review;

use std::{
    cell::Cell,
    fmt, io,
    io::Write,
    process::ExitCode,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock, atomic::AtomicBool},
    time::{Duration, Instant},
};

use bs_core::{APP_NAME, APP_VERSION, CliOptions, parse_cli_args};
use bs_platform::{
    PlatformId, SingleInstanceOutcome, acquire_single_instance, current_platform,
    current_process_rss_bytes, platform_label,
};
use bs_storage::AppDataPaths;
use slint::{BackendSelector, ComponentHandle, SharedString, Timer, TimerMode, Weak};

slint::include_modules!();

fn main() -> ExitCode {
    let started = Instant::now();
    bs_platform::enable_per_monitor_dpi_awareness();
    match parse_cli_args(std::env::args_os().skip(1)) {
        Ok(CliOptions::Help) => {
            attach_cli_console(false);
            let result = write_cli(
                io::stdout().lock(),
                format_args!(
                    "{APP_NAME} {APP_VERSION}\n\
                 Usage: bs-app [--autostart] [--isolated] [--data-root <path>] [--smoke-exit-ms <ms> | --smoke-tray-exit-ms <ms>]\n\
                 --autostart                Start hidden if the system tray is available\n\
                 --isolated                 Require an explicit data directory\n\
                 --data-root <path>         Override the data directory\n\
                 --smoke-exit-ms <ms>       Report startup and RSS, then exit after the delay\n\
                 --smoke-tray-exit-ms <ms>  Report foreground and tray RSS, then exit\n\
                 -h, --help                Show this help\n\
                 -V, --version             Show the version"
                ),
            );
            result.map_or(ExitCode::FAILURE, |()| ExitCode::SUCCESS)
        }
        Ok(CliOptions::Version) => {
            attach_cli_console(false);
            write_cli(
                io::stdout().lock(),
                format_args!("{APP_NAME} {APP_VERSION}"),
            )
            .map_or(ExitCode::FAILURE, |()| ExitCode::SUCCESS)
        }
        Ok(CliOptions::Run {
            autostart,
            startup,
            smoke_exit_ms,
            smoke_tray_exit_ms,
        }) => match AppDataPaths::resolve(&startup) {
            Ok(paths) => {
                match run_app(paths, autostart, smoke_exit_ms, smoke_tray_exit_ms, started) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        let _ = write_cli(io::stderr().lock(), format_args!("{APP_NAME}: {error}"));
                        ExitCode::FAILURE
                    }
                }
            }
            Err(error) => argument_error(&error.to_string()),
        },
        Err(error) => argument_error(&error),
    }
}

fn argument_error(error: &str) -> ExitCode {
    attach_cli_console(true);
    write_cli(
        io::stderr().lock(),
        format_args!("{APP_NAME}: {error}\nTry --help for usage."),
    )
    .map_or(ExitCode::FAILURE, |()| ExitCode::from(2))
}

fn write_cli(mut output: impl Write, args: fmt::Arguments<'_>) -> io::Result<()> {
    match writeln!(output, "{args}").and_then(|()| output.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

fn attach_cli_console(_stderr: bool) {
    #[cfg(all(windows, not(debug_assertions)))]
    {
        use windows_sys::Win32::{
            Foundation::GetHandleInformation,
            System::Console::{
                ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
                STD_OUTPUT_HANDLE,
            },
        };
        let stream = if _stderr {
            STD_ERROR_HANDLE
        } else {
            STD_OUTPUT_HANDLE
        };
        // A redirected pipe or file already works without attaching to a console.
        unsafe {
            let mut flags = 0;
            if GetHandleInformation(GetStdHandle(stream), &mut flags) == 0 {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}

#[derive(Default)]
struct PrimaryWindow {
    window: Option<Weak<MainWindow>>,
    wake_pending: bool,
}

impl PrimaryWindow {
    fn request_wake(&mut self) -> Option<Weak<MainWindow>> {
        self.wake_pending = self.window.is_none();
        self.window.clone()
    }

    fn show_initially(&self, autostart: bool) -> bool {
        !autostart || self.wake_pending
    }
}

fn run_app(
    paths: AppDataPaths,
    autostart: bool,
    smoke_exit_ms: Option<u64>,
    smoke_tray_exit_ms: Option<u64>,
    started: Instant,
) -> Result<(), Box<dyn std::error::Error>> {
    let quitting = Arc::new(AtomicBool::new(false));
    let primary_window = Arc::new(Mutex::new(PrimaryWindow::default()));
    let wake_window = primary_window.clone();
    let wake_quitting = quitting.clone();
    let outcome = acquire_single_instance(
        &paths.data_root,
        Arc::new(move || {
            let window = wake_window
                .lock()
                .expect("primary window poisoned")
                .request_wake();
            if let Some(window) = window {
                desktop::wake(&window, &wake_quitting);
            }
        }),
    )?;
    let SingleInstanceOutcome::Primary(_instance) = outcome else {
        return Ok(());
    };

    let _diagnostics = bs_platform::diagnostics::start(&paths.data_root)?;
    let connection = ui_bridge::Connection::start(paths.clone())?;
    let mut backend =
        BackendSelector::new().with_winit_window_attributes_hook(selection::window_attributes);
    #[cfg(all(test, windows))]
    if autostart || update_review::active(&paths.data_root) {
        backend = update_review::test_backend(backend);
    }
    if std::env::var_os("SLINT_BACKEND").is_none() {
        backend = backend.renderer_name("software".into());
    }
    backend.select()?;
    let window = MainWindow::new()?;
    window.set_app_version(APP_VERSION.into());
    window.set_architecture(format!("{} · {}", platform_label(), std::env::consts::ARCH).into());
    window.set_data_root(paths.data_root.to_string_lossy().as_ref().into());
    window.set_is_isolated(paths.is_isolated);
    window.set_cjk_font_family(
        match current_platform() {
            PlatformId::Windows => "Microsoft YaHei UI",
            PlatformId::Linux => "Noto Sans CJK SC",
            PlatformId::MacOs => "PingFang SC",
            PlatformId::Other => "",
        }
        .into(),
    );

    let ready_at = Arc::new(OnceLock::new());
    let tray = desktop::SharedTray::default();
    connection.attach(
        &window,
        started,
        ready_at.clone(),
        tray.clone(),
        quitting.clone(),
    );
    desktop::bind_close(&window, tray.clone(), quitting.clone());
    // Publish the window and consume early second-instance requests atomically.
    let show = {
        let mut primary = primary_window.lock().expect("primary window poisoned");
        primary.window = Some(window.as_weak());
        primary.show_initially(autostart)
    };
    if show {
        desktop::show(&window, true, &quitting)?;
    }
    #[cfg(windows)]
    if !show {
        capture::schedule_tray_trim();
    }
    #[cfg(all(test, windows))]
    let _update_review = update_review::attach(&window, &paths.data_root);
    let startup_ms = started.elapsed().as_millis();
    let tray_setup =
        match desktop::start_tray(&window, tray.clone(), quitting.clone(), connection.sender()) {
            Ok(worker) => worker,
            Err(error) => {
                use bs_platform::diagnostics::{ErrorCode, Stage, Trace};
                Trace::start().outcome(Stage::Tray, ErrorCode::Unavailable);
                eprintln!("{APP_NAME}: {error}");
                tray.lock().expect("tray state poisoned").initialized = true;
                if !show {
                    desktop::show(&window, true, &quitting)?;
                }
                None
            }
        };
    let _rss_timer = rss_timer(&window);
    let smoke = Rc::new(Cell::new(Ok(())));
    let _tray_smoke = if let Some(delay) = smoke_tray_exit_ms {
        smoke.set(Err("tray smoke did not finish"));
        Some(tray_smoke(
            &window,
            tray.clone(),
            quitting,
            startup_ms,
            delay,
            smoke.clone(),
        ))
    } else {
        if let Some(delay) = smoke_exit_ms {
            smoke.set(Err("could not measure workbench startup and RSS"));
            let smoke = smoke.clone();
            Timer::single_shot(Duration::from_millis(delay), move || {
                if let (Some(ready_ms), Some(rss_mb)) = (ready_at.get(), rss_megabytes()) {
                    smoke.set(write_cli(io::stdout().lock(), format_args!(
                        "BABELSNAP_SMOKE platform={} startup_ms={startup_ms} rss_mb={rss_mb} ready_ms={ready_ms}",
                        platform_label()
                    )).map_err(|_| "could not write workbench smoke output"));
                }
                desktop::quit(&quitting);
            });
        }
        None
    };
    let result = slint::run_event_loop_until_quit();
    #[cfg(all(test, windows))]
    if autostart && smoke_exit_ms.is_some() {
        let tray = tray.lock().unwrap();
        assert!(tray.initialized && window.get_ready());
        assert_eq!(window.window().is_visible(), !tray.is_supported());
        eprintln!(
            "tray={} visible={}",
            tray.is_supported(),
            window.window().is_visible()
        );
    }
    let hide = window.hide();
    drop(connection);
    if let Some(worker) = tray_setup {
        let _ = worker.join();
    }
    let handle = tray.lock().expect("tray state poisoned").take_handle();
    drop(handle);
    result?;
    hide?;
    smoke.get().map_err(io::Error::other)?;
    Ok(())
}

fn rss_timer(window: &MainWindow) -> Timer {
    let weak = window.as_weak();
    let rss_timer = Timer::default();
    rss_timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(window) = weak.upgrade()
            && window.window().is_visible()
            && window.get_active_page() == UiPage::General
            && !window.get_pool_open()
        {
            window.set_rss_label(rss_label());
        }
    });
    rss_timer
}

#[test]
fn only_autostart_without_a_pending_wake_defers_the_window() {
    let mut primary = PrimaryWindow::default();
    assert!(primary.show_initially(false));
    assert!(!primary.show_initially(true));
    assert!(primary.request_wake().is_none());
    assert!(primary.show_initially(true));
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "runs the native controller and tray with an isolated profile"]
fn autostart_initializes_services_and_only_shows_without_a_tray() {
    let root = tempfile::tempdir().unwrap();
    let paths = AppDataPaths::resolve(&bs_core::StartupOptions {
        isolated: true,
        data_root: Some(root.path().into()),
    })
    .unwrap();
    run_app(paths, true, Some(1500), None, Instant::now()).unwrap();
}

fn tray_smoke(
    window: &MainWindow,
    tray: desktop::SharedTray,
    quitting: Arc<AtomicBool>,
    startup_ms: u128,
    delay: u64,
    smoke: Rc<Cell<Result<(), &'static str>>>,
) -> Rc<Timer> {
    let window = window.as_weak();
    let timer = Rc::new(Timer::default());
    let weak_timer = Rc::downgrade(&timer);
    // Let the native window render and wait for tray registration before measuring.
    timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        let supported = {
            let tray = tray.lock().expect("tray state poisoned");
            if !tray.initialized {
                return;
            }
            tray.is_supported()
        };
        if let Some(timer) = weak_timer.upgrade() {
            timer.stop();
        }
        if !supported {
            smoke.set(Err("tray smoke requires an active system tray"));
            desktop::quit(&quitting);
            return;
        }
        let Some((window, fg_rss_mb)) = window.upgrade().zip(rss_megabytes()) else {
            smoke.set(Err("tray smoke could not measure foreground RSS"));
            desktop::quit(&quitting);
            return;
        };
        if window.hide().is_err() {
            smoke.set(Err("tray smoke could not hide the main window"));
            desktop::quit(&quitting);
            return;
        }
        bs_platform::trim_working_set();
        let quitting = quitting.clone();
        let smoke = smoke.clone();
        Timer::single_shot(Duration::from_millis(delay), move || {
            if let Some(bg_rss_mb) = rss_megabytes() {
                smoke.set(write_cli(io::stdout().lock(), format_args!(
                    "BABELSNAP_TRAY_SMOKE platform={} startup_ms={startup_ms} fg_rss_mb={fg_rss_mb} bg_rss_mb={bg_rss_mb}",
                    platform_label()
                )).map_err(|_| "could not write tray smoke output"));
            } else {
                smoke.set(Err("tray smoke could not measure background RSS"));
            }
            desktop::quit(&quitting);
        });
    });
    timer
}

fn rss_megabytes() -> Option<String> {
    let bytes = current_process_rss_bytes()?;
    Some(format!("{:.2}", bytes as f64 / 1_000_000.0))
}

fn rss_label() -> SharedString {
    rss_megabytes()
        .map(|mb| format!("{mb} MB").into())
        .unwrap_or_default()
}
