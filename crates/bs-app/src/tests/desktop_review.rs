use super::*;
use crate::{MainWindow, UiPage, ui_bridge::Connection};
use bs_core::{APP_VERSION, IntPoint, IntRect};
use bs_platform::{PlatformBundle, ScreenCapturer};
use slint::{
    BackendSelector, ComponentHandle, Model, Timer, TimerMode,
    winit_030::{
        WinitWindowAccessor,
        winit::{
            event_loop::EventLoop, platform::windows::EventLoopBuilderExtWindows,
            window::WindowLevel,
        },
    },
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{OnceLock, atomic::AtomicBool},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::POINT,
    Graphics::Dwm::DwmFlush,
    UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint},
};

#[test]
#[ignore = "takes screenshots on the existing Windows desktop"]
fn labs_and_diagnostics_on_desktop() {
    bs_platform::enable_per_monitor_dpi_awareness();
    let fixture = Fixture::new(false);
    let settings = &fixture.service.settings;
    let mut general = settings.general().unwrap();
    general.auto_check_updates = false;
    settings.save_general(&general).unwrap();
    let mut selection = settings.selection().unwrap();
    selection.enabled = false;
    settings.save_selection(&selection).unwrap();
    let mut capture = settings.capture().unwrap();
    capture.hotkey.clear();
    settings.save_capture(&capture).unwrap();
    // Preserve a legacy module key while enabling the diagnostics view for review.
    fs::write(fixture.paths.settings_dir.join("labs.json"),
        r#"{"enabled_by_feature":{"capture":true,"io-translate":true,"selection-translate":true,"history":true,"developer":true}}"#
    ).unwrap();

    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(crate::selection::window_attributes)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let ui = MainWindow::new().unwrap();
    ui.set_cjk_font_family("Microsoft YaHei UI".into());
    ui.set_app_version(APP_VERSION.into());
    ui.set_architecture(format!("Windows · {}", std::env::consts::ARCH).into());
    ui.set_is_isolated(true);
    let log_path = fixture.paths.data_root.join("logs").join("diagnostics.log");
    let connection = Connection::start(fixture.paths.clone()).unwrap();
    connection.attach(
        &ui,
        Instant::now(),
        Arc::new(OnceLock::new()),
        Default::default(),
        Arc::new(AtomicBool::new(false)),
    );
    let work = bs_platform::popup_work_area(IntPoint::new(0, 0)).unwrap();
    ui.window()
        .set_position(slint::PhysicalPosition::new(work.x + 20, work.y + 20));
    ui.window().set_size(slint::PhysicalSize::new(
        1080.min(work.width - 40) as u32,
        780.min(work.height - 40) as u32,
    ));
    ui.show().unwrap();
    let dir = std::env::var_os("BABELSNAP_DESKTOP_REVIEW_DIR").map_or_else(
        || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/verify-087"),
        std::path::PathBuf::from,
    );
    fs::create_dir_all(&dir).unwrap();

    let saved = Rc::new(Cell::new(0));
    let frames = saved.clone();
    let weak = ui.as_weak();
    let timer = Timer::default();
    let deadline = Instant::now() + Duration::from_secs(8);
    timer.start(TimerMode::Repeated, Duration::from_millis(350), move || {
        let ui = weak.upgrade().unwrap();
        if Instant::now() >= deadline {
            slint::quit_event_loop().unwrap();
        } else if ui.get_ready() {
            match frames.get() {
                0 => {
                    assert!(
                        ui.get_navigation()
                            .iter()
                            .any(|item| item.page == UiPage::Io && item.title == "窗口翻译")
                    );
                    ui.window().with_winit_window(|window| {
                        window.set_window_level(WindowLevel::AlwaysOnTop)
                    });
                    ui.invoke_navigate(UiPage::Labs);
                }
                1 => {
                    assert_eq!(ui.get_active_page(), UiPage::Labs);
                    if let Err(error) = save_visible(&ui, &dir.join("01-labs-renamed-and-copy.png"))
                    {
                        eprintln!("{error}");
                        slint::quit_event_loop().unwrap();
                        return;
                    }
                    ui.invoke_navigate(UiPage::Developer);
                }
                2 => {
                    assert_eq!(ui.get_active_page(), UiPage::Developer);
                    assert_eq!(
                        ui.get_diagnostic_path().as_str(),
                        log_path.to_str().unwrap()
                    );
                    assert!(ui.get_diagnostic_logs().is_empty());
                    assert!(!log_path.exists());
                    assert!(
                        ui.get_diagnostic_rows()
                            .iter()
                            .any(|item| item.label == "窗口翻译")
                    );
                    if let Err(error) = save_visible(&ui, &dir.join("02-developer-env-renamed.png"))
                    {
                        eprintln!("{error}");
                        slint::quit_event_loop().unwrap();
                        return;
                    }
                    slint::quit_event_loop().unwrap();
                }
                _ => unreachable!(),
            }
            frames.set(frames.get() + 1);
        }
    });
    slint::run_event_loop_until_quit().unwrap();
    ui.hide().unwrap();
    assert_eq!(saved.get(), 3);
}

fn save_visible(ui: &MainWindow, path: &std::path::Path) -> Result<(), String> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let (hwnd, rect) = ui
        .window()
        .with_winit_window(|window| {
            let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
                return None;
            };
            let position = window.inner_position().ok()?;
            let size = window.inner_size();
            Some((
                handle.hwnd.get() as _,
                IntRect::new(
                    position.x,
                    position.y,
                    size.width as i32,
                    size.height as i32,
                ),
            ))
        })
        .flatten()
        .ok_or("no visible Win32 workbench")?;
    if unsafe { DwmFlush() } != 0 {
        return Err("could not synchronize with the Windows compositor".into());
    }
    // Check window ownership before grabbing real desktop pixels. Slint's offscreen
    // snapshot uses a different pixel format and can paint a newer animation frame.
    for y in (rect.y + 8..rect.bottom()).step_by(16) {
        for x in (rect.x + 8..rect.right()).step_by(16) {
            if unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) } != hwnd {
                return Err("another window overlaps the workbench".into());
            }
        }
    }
    let screen = PlatformBundle
        .capture_region_rgba(rect)
        .map_err(|error| error.to_string())?;
    let file = fs::File::create(path).map_err(|error| error.to_string())?;
    bs_capture::TallPngEncoder::encode(file, screen.width, screen.height, |rows| {
        rows.write_band(&screen.rgba)
    })
    .map_err(|error| error.to_string())
}
