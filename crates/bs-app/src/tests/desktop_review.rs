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
    let fixture = isolated_desktop();
    let log_path = fixture.paths.data_root.join("logs").join("diagnostics.log");
    let (ui, _connection, dir) = open_window(&fixture);
    let saved = Rc::new(Cell::new(0));
    let frames = saved.clone();
    let weak = ui.as_weak();
    let timer = Timer::default();
    let deadline = Instant::now() + Duration::from_secs(25);
    timer.start(
        TimerMode::Repeated,
        Duration::from_millis(1050),
        move || {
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
                        if let Err(error) =
                            save_visible(&ui, &dir.join("01-labs-renamed-and-copy.png"))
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
                        if let Err(error) =
                            save_visible(&ui, &dir.join("02-developer-env-renamed.png"))
                        {
                            eprintln!("{error}");
                            slint::quit_event_loop().unwrap();
                            return;
                        }
                    }
                    3..=9 => {
                        let pages = [
                            (UiPage::Io, "io"),
                            (UiPage::Selection, "selection"),
                            (UiPage::Capture, "capture"),
                            (UiPage::Capture, "capture-shortcuts"),
                            (UiPage::History, "history"),
                            (UiPage::General, "general"),
                        ];
                        let index = frames.get() - 3;
                        if index > 0 {
                            let (page, name) = pages[index - 1];
                            assert_eq!(ui.get_active_page(), page);
                            if let Err(error) = save_visible(&ui, &dir.join(format!("{name}.png")))
                            {
                                eprintln!("{error}");
                                slint::quit_event_loop().unwrap();
                                return;
                            }
                        }
                        if pages
                            .get(index)
                            .is_some_and(|(_, name)| *name == "capture-shortcuts")
                        {
                            use slint::platform::{PointerEventButton, WindowEvent};
                            let window = ui.window();
                            let width = window.size().width as f32 / window.scale_factor();
                            let position = slint::LogicalPosition::new(width - 65., 184.);
                            for event in [
                                WindowEvent::PointerMoved { position },
                                WindowEvent::PointerPressed {
                                    position,
                                    button: PointerEventButton::Left,
                                },
                                WindowEvent::PointerReleased {
                                    position,
                                    button: PointerEventButton::Left,
                                },
                            ] {
                                window.dispatch_event(event);
                            }
                        } else if let Some((page, _)) = pages.get(index) {
                            ui.invoke_navigate(*page);
                        } else {
                            slint::quit_event_loop().unwrap();
                        }
                    }
                    _ => unreachable!(),
                }
                frames.set(frames.get() + 1);
            }
        },
    );
    slint::run_event_loop_until_quit().unwrap();
    ui.hide().unwrap();
    assert_eq!(saved.get(), 10);
}

#[test]
#[ignore = "isolated, local-only native model settings review on a visible Windows desktop"]
fn capture_modes_on_desktop() {
    let fixture = isolated_desktop();
    let service = &fixture.service;
    service
        .register_local_model(
            "http://127.0.0.1:1",
            "本机样例 · 仅验证界面",
            Zeroizing::default(),
            ModelKind::Translation,
            true,
        )
        .unwrap();
    let asset = service
        .settings
        .pool()
        .unwrap()
        .assets()
        .iter()
        .find(|a| !a.is_built_in)
        .unwrap()
        .clone();
    let selected = asset.id.clone();
    let id = selected.clone();
    assert_eq!(asset.image_input, Some(true));
    let (ui, _connection, dir) = open_window(&fixture);
    let count = Rc::new(Cell::new(0));
    let step = count.clone();
    let weak = ui.as_weak();
    let timer = Timer::default();
    let deadline = Instant::now() + Duration::from_secs(35);
    timer.start(TimerMode::Repeated, Duration::from_millis(900), move || {
        let ui = weak.upgrade().unwrap();
        if Instant::now() > deadline {
            slint::quit_event_loop().unwrap();
            return;
        }
        if !ui.get_ready() {
            return;
        }
        let save = |name: &str| save_visible(&ui, &dir.join(format!("{name}.png"))).unwrap();
        match step.get() {
            0 => {
                ui.window()
                    .with_winit_window(|window| window.set_window_level(WindowLevel::AlwaysOnTop));
                ui.invoke_navigate(UiPage::Capture);
            }
            1 => {
                assert!(!ui.get_binding().vision);
                ui.invoke_capture_vision(true);
            }
            2 => {
                assert!(ui.get_binding().vision);
                assert!(ui.get_binding().translation.is_empty());
                save("vision-empty");
                ui.invoke_open_pool(crate::PoolKind::Translation, true);
            }
            3 => {
                assert!(ui.get_pool_open() && !ui.get_pool_show_ocr());
                let mut eligible = Vec::new();
                for group in ui.get_pool_groups().iter() {
                    for row in group.rows.iter() {
                        assert!(!row.reason.is_empty());
                        if row.selectable {
                            eligible.push(row.id.to_string());
                        }
                    }
                }
                assert_eq!(eligible.as_slice(), std::slice::from_ref(&id));
                save("vision-pool");
                ui.invoke_configure_model(id.clone().into());
            }
            4 => {
                let editor = ui.get_editor_state();
                assert!(editor.offer_image && editor.image_known && editor.image_input);
                save("vision-editor");
                ui.invoke_pool_back();
                ui.invoke_choose_model(id.clone().into());
                assert!(ui.get_pool_saving());
                ui.invoke_choose_model("should-not-be-dispatched".into());
                assert!(ui.get_pool_open());
            }
            5 => {
                assert!(!ui.get_pool_open());
                assert!(ui.get_binding().translation.contains("本机样例"));
                save("vision-bound");
                ui.invoke_capture_vision(false);
            }
            6 => {
                assert!(!ui.get_binding().vision);
                assert!(!ui.get_binding().translation.contains("本机样例"));
                ui.invoke_open_pool(crate::PoolKind::Translation, false);
            }
            7 => {
                assert!(!ui.get_pool_can_bind());
                save("model-pool");
                ui.invoke_create_model();
                ui.invoke_change_provider("openai-compatible".into());
            }
            8 => {
                let editor = ui.get_editor_state();
                assert!(editor.offer_image && editor.image_known && !editor.image_input);
                save("model-new");
                slint::quit_event_loop().unwrap();
            }
            _ => unreachable!(),
        }
        step.set(step.get() + 1);
    });
    slint::run_event_loop_until_quit().unwrap();
    ui.hide().unwrap();
    assert_eq!(count.get(), 9);
    let restored = open(&fixture.paths).binding(ModuleId::Capture).unwrap();
    assert_eq!(restored.capture_mode, bs_core::CaptureTranslationMode::Ocr);
    assert_eq!(restored.vision_model_id, Some(selected));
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

fn isolated_desktop() -> Fixture {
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

    fixture
}

fn open_window(fixture: &Fixture) -> (MainWindow, Connection, std::path::PathBuf) {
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

    (ui, connection, dir)
}

#[test]
#[ignore = "uses a local HY-MT model and takes a screenshot of the translation window"]
fn translate_and_export_locally_on_desktop() {
    use bs_core::catalog::HY_MT as MODEL;
    use std::path::PathBuf;
    const TEXT: &str = "Do not disconnect the cable until the update is complete.";
    let fixture = isolated_desktop();
    let service = &fixture.service;
    let model = PathBuf::from(std::env::var_os("BABELSNAP_HYMT").expect("isolated HY-MT file"));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(service.set_model_file(MODEL, &model))
        .unwrap();
    let mut binding = service.binding(MODULE).unwrap();
    binding.translation_model_id = Some(MODEL.into());
    binding.source_language = "en".into();
    binding.target_language = "zh-Hans".into();
    service.select_module_binding(binding, true).unwrap();
    let _diagnostics = bs_platform::diagnostics::start(&fixture.paths.data_root).unwrap();
    let (ui, _connection, dir) = open_window(&fixture);
    let step = Rc::new(Cell::new(0));
    let progress = step.clone();
    let weak = ui.as_weak();
    let results = fixture.paths.results_dir.clone();
    let timer = Timer::default();
    let deadline = Instant::now() + Duration::from_secs(100);
    timer.start(TimerMode::Repeated, Duration::from_millis(600), move || {
        let ui = weak.upgrade().unwrap();
        if Instant::now() >= deadline {
            slint::quit_event_loop().unwrap();
            return;
        }
        if !ui.get_ready() {
            return;
        }
        match progress.get() {
            0 => {
                ui.window()
                    .with_winit_window(|w| w.set_window_level(WindowLevel::AlwaysOnTop));
                ui.invoke_navigate(UiPage::Io);
            }
            1 => {
                assert_eq!(ui.get_active_page(), UiPage::Io);
                assert!(ui.get_binding().translation.contains("HY-MT"));
                assert_eq!(ui.get_target_index(), 0);
                ui.set_source_text(TEXT.into());
                ui.invoke_source_edited(TEXT.into());
                ui.invoke_io_translate();
            }
            2 if ui.get_translation_busy() => return,
            2 => assert!(
                !ui.get_translated_text().is_empty(),
                "local inference failed"
            ),
            3 => {
                save_visible(&ui, &dir.join("local-translation.png")).unwrap();
                ui.invoke_io_save();
            }
            4 => {
                let Some(file) = fs::read_dir(&results).ok().and_then(|files| {
                    files
                        .flatten()
                        .find(|e| e.path().extension().is_some_and(|x| x == "md"))
                }) else {
                    return;
                };
                let saved = fs::read_to_string(file.path()).unwrap();
                assert!(saved.contains(TEXT) && saved.contains(ui.get_translated_text().as_str()));
                ui.invoke_navigate(UiPage::History);
            }
            5 if ui.get_history_detail().translation.is_empty() => return,
            5 => {
                assert_eq!(
                    ui.get_history_detail().translation,
                    ui.get_translated_text()
                );
                ui.invoke_navigate(UiPage::Io);
                ui.set_source_text("Open file".into());
                ui.invoke_source_edited("Open file".into());
                assert!(ui.get_translated_text().is_empty());
                slint::quit_event_loop().unwrap();
            }
            _ => unreachable!(),
        }
        progress.set(progress.get() + 1);
    });
    slint::run_event_loop_until_quit().unwrap();
    ui.hide().unwrap();
    assert_eq!(step.get(), 6);
    print_timings();
}

#[tokio::test]
#[ignore = "requires generated OCR fixtures, Windows English OCR and a verified local HY-MT model"]
async fn capture_to_local_translation_and_history() {
    use crate::capture::CaptureWork;
    use bs_core::catalog::{HY_MT, WINDOWS_NATIVE_OCR};
    use bs_platform::CapturedFrame;
    use std::path::PathBuf;
    let path = |name| PathBuf::from(std::env::var_os(name).expect("missing evaluation path"));
    let inputs = path("BABELSNAP_OCR_FIXTURES");
    let out = path("BABELSNAP_DESKTOP_REVIEW_DIR");
    fs::create_dir_all(&out).unwrap();
    let fixture = isolated_desktop();
    let _diagnostics = bs_platform::diagnostics::start(&fixture.paths.data_root).unwrap();
    let service = &fixture.service;
    service
        .set_model_file(HY_MT, &path("BABELSNAP_HYMT"))
        .await
        .unwrap();
    let mut binding = service.binding(ModuleId::Capture).unwrap();
    binding.translation_model_id = Some(HY_MT.into());
    binding.ocr_model_id = Some(WINDOWS_NATIVE_OCR.into());
    binding.source_language = "en".into();
    binding.target_language = "zh-Hans".into();
    service.select_module_binding(binding, true).unwrap();
    for module in [ModuleId::SelectionTranslate, ModuleId::IoTranslate] {
        let mut binding = service.binding(module).unwrap();
        binding.translation_model_id = Some(HY_MT.into());
        service.select_module_binding(binding, true).unwrap();
    }
    let reopened = open(&fixture.paths);
    for module in [
        ModuleId::Capture,
        ModuleId::SelectionTranslate,
        ModuleId::IoTranslate,
    ] {
        assert_eq!(
            reopened
                .binding(module)
                .unwrap()
                .translation_model_id
                .as_deref(),
            Some(HY_MT)
        );
    }
    let (bus, mut events, controller) = fixture.start();
    for (ticket, name) in [(1, "I01"), (2, "I06")] {
        let image = slint::Image::load_from_path(&inputs.join(format!("{name}.png"))).unwrap();
        let pixels = image.to_rgba8().unwrap();
        let frame = CapturedFrame {
            width: pixels.width(),
            height: pixels.height(),
            rgba: pixels.as_bytes().to_vec(),
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        bus.send(Command::CaptureWork(CaptureWork::Translate(
            ModuleId::Capture,
            frame.into(),
            tx,
            Default::default(),
        )))
        .unwrap();
        let result = timeout(Duration::from_secs(180), rx)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let crate::capture::CaptureTranslation::Image(result) = result else {
            panic!("expected an OCR image")
        };
        assert_eq!(result.source_lines.len(), 2);
        let paragraphs: Vec<_> = result
            .translated_text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if name == "I06" {
            assert_eq!(paragraphs.len(), 2, "both menu items must survive");
        } else {
            assert_eq!(
                paragraphs.len(),
                1,
                "the split condition must be translated together"
            );
            assert!(paragraphs[0].contains("更新") && paragraphs[0].contains("完成"));
            assert!(paragraphs[0].contains('勿') || paragraphs[0].contains('不'));
        }
        let saved = out.join(format!("{name}-in-place.png"));
        fs::write(&saved, &result.translated_png).unwrap();
        let reopened = slint::Image::load_from_path(&saved).unwrap();
        assert_eq!(reopened.size(), image.size());
        assert_ne!(reopened.to_rgba8().unwrap().as_bytes(), pixels.as_bytes());
        bus.send(Command::History(ticket, HistoryQuery::default()))
            .unwrap();
        let Event::History(_, Ok(rows)) = next(
            &mut events,
            |e| matches!(e, Event::History(n, _) if *n == ticket),
        )
        .await
        else {
            panic!("could not read capture history");
        };
        assert_eq!(rows.len(), ticket as usize);
        assert!(
            rows.iter()
                .any(|r| r.content.source_kind == HistorySourceKind::Capture
                    && r.content.target_language == "zh-Hans"
                    && r.content.source_text == result.source_text
                    && r.content.translated_text == result.translated_text)
        );
        eprintln!(
            "{name} lines={} ms={}",
            result.source_lines.len(),
            result.latency_ms
        );
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    print_timings();
    // A local-only preview can reuse this isolated binding fixture without copying secrets.
    fs::copy(
        fixture.paths.settings_dir.join("model-pool.json"),
        out.join("local-bindings.json"),
    )
    .unwrap();
}

fn print_timings() {
    for line in bs_platform::diagnostics::recent()
        .lines()
        .filter(|line| line.starts_with("timing "))
    {
        eprintln!("{line}");
    }
}
