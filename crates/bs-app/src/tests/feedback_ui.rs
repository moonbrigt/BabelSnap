use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, ModelRc, Rgba8Pixel, SharedPixelBuffer, Window,
    platform::{
        self, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::MinimalSoftwareWindow,
    },
};

use crate::{MainWindow, OcrResultWindow, OcrRow, SelectionPopup, UiPage};

struct TestClock(Rc<Cell<u64>>);

impl Platform for TestClock {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(Default::default()))
    }
    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.0.get())
    }
}

impl TestClock {
    fn install() -> Self {
        let time = Rc::new(Cell::new(0));
        platform::set_platform(Box::new(Self(time.clone()))).unwrap();
        Self(time)
    }
    fn advance(&self, ms: u64) {
        platform::update_timers_and_animations();
        self.0.set(self.0.get() + ms);
        platform::update_timers_and_animations();
    }
}

fn show(ui: &impl ComponentHandle) {
    ui.show().unwrap();
    ui.window().set_size(LogicalSize::new(1040., 600.));
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
}

fn click(window: &Window, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    for event in [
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
}

fn key(window: &Window, key: Key) {
    window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn pixels(
    frame: &SharedPixelBuffer<Rgba8Pixel>,
    rgb: [u8; 3],
    x_range: std::ops::Range<usize>,
    y_range: std::ops::Range<usize>,
) -> usize {
    frame
        .as_slice()
        .chunks_exact(frame.width() as usize)
        .skip(y_range.start)
        .take(y_range.len())
        .flat_map(|row| &row[x_range.clone()])
        .filter(|p| [p.r, p.g, p.b] == rgb)
        .count()
}

#[test]
fn recorder_clears_only_unmodified_delete_and_backspace() {
    slint::slint! {
        #[edition = "1.19"]
        import { HotkeyRecorder } from "ui/views/hotkey_recorder.slint";
        export component RecorderTestWindow inherits Window {
            callback recorded(string);
            in-out property <bool> recording <=> recorder.recording;
            recorder := HotkeyRecorder {
                x: 0px;
                y: 0px;
                width: 220px;
                height: 40px;
                shortcut: "Ctrl+Alt+P";
                can-clear: true;
                recorded(text) => { root.recorded(text); }
            }
        }
    }

    let clock = TestClock::install();
    let ui = RecorderTestWindow::new().unwrap();
    show(&ui);
    clock.advance(150);
    let received = Rc::new(RefCell::new(Vec::new()));
    ui.on_recorded({
        let received = received.clone();
        move |text| {
            received
                .borrow_mut()
                .push(crate::hotkey_recorder::shortcut(&text).unwrap())
        }
    });
    let window = ui.window();
    for (pressed, modifier, expected) in [
        (Key::Delete, None, ""),
        (Key::Backspace, None, ""),
        (Key::Delete, Some(Key::Control), "Ctrl+Delete"),
        (Key::Backspace, Some(Key::Alt), "Alt+Backspace"),
        (Key::Delete, Some(Key::Shift), "Shift+Delete"),
        (Key::Backspace, Some(Key::Meta), "Win+Backspace"),
    ] {
        click(window, 30., 14.);
        assert!(ui.get_recording());
        if let Some(modifier) = modifier {
            window.dispatch_event(WindowEvent::KeyPressed {
                text: modifier.into(),
            });
        }
        key(window, pressed);
        if let Some(modifier) = modifier {
            window.dispatch_event(WindowEvent::KeyReleased {
                text: modifier.into(),
            });
        }
        assert!(!ui.get_recording());
        assert_eq!(received.borrow_mut().pop().as_deref(), Some(expected));
    }
    click(window, 30., 14.);
    key(window, Key::Escape);
    assert!(!ui.get_recording());
    assert!(received.borrow().is_empty());
}

#[test]
fn reused_selection_popup_moves_from_the_new_sessions_target() {
    let clock = TestClock::install();
    let popup = SelectionPopup::new().unwrap();
    let selected = Rc::new(Cell::new(-1));
    let value = selected.clone();
    popup.on_target(move |index| value.set(index));
    popup.set_target_index(2);
    show(&popup);
    let window = popup.window();
    clock.advance(10);
    key(window, Key::Tab);
    key(window, Key::DownArrow);
    assert_eq!(selected.get(), 3, "English to Japanese");
    popup.set_target_index(0);
    popup.invoke_reset_session();
    clock.advance(10);
    key(window, Key::DownArrow);
    assert_eq!(
        selected.get(),
        1,
        "new session starts at Simplified Chinese"
    );
}

#[test]
fn reused_selection_popup_resets_copy_feedback_and_starts_a_fresh_timer() {
    let clock = TestClock::install();
    let popup = SelectionPopup::new().unwrap();
    popup.set_translated("First translation".into());
    popup.on_copy(|| true);
    popup.show().unwrap();
    let window = popup.window();
    window.set_size(LogicalSize::new(480., 410.));
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    let confirmed = || {
        let frame = window.take_snapshot().unwrap();
        pixels(&frame, [232, 245, 236], 355..440, 9..35) > 100
    };
    assert!(!confirmed());
    click(window, 402., 22.);
    let _ = confirmed();
    clock.advance(150);
    assert!(confirmed(), "first copy must show its confirmation");

    popup.hide().unwrap();
    popup.set_translated("Next translation".into());
    popup.invoke_reset_session();
    popup.show().unwrap();
    let _ = confirmed();
    clock.advance(150);
    assert!(
        !confirmed(),
        "the reused popup still shows the old confirmation"
    );

    click(window, 402., 22.);
    let _ = confirmed();
    clock.advance(1150);
    assert!(confirmed(), "the old timeout cleared the new confirmation");
    clock.advance(400);
    let _ = confirmed();
    clock.advance(150);
    assert!(!confirmed(), "the new confirmation did not expire");
}

#[test]
fn portable_rollback_displays_a_localized_warning() {
    TestClock::install();
    let ui = MainWindow::new().unwrap();
    let mut state = crate::ui_bridge::UiState::default();
    for (english, expected) in [
        (false, "便携版更新失败。"),
        (true, "The portable update failed."),
    ] {
        ui.global::<crate::I18n>().set_english(english);
        crate::ui_events::on_event(
            &ui,
            &mut state,
            crate::commands::Event::Error(crate::controller::AppError::Message("update-rollback")),
        );
        assert!(ui.get_toast().starts_with(expected));
        assert!(ui.get_toast_warning());
    }
}

#[test]
fn toast_preserves_header_and_restarts_only_for_transient_notices() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_active_page(UiPage::Capture);
    let weak = ui.as_weak();
    ui.on_dismiss_toast(move || weak.unwrap().set_toast("".into()));
    show(&ui);
    clock.advance(250);
    let before = ui.window().take_snapshot().unwrap();
    ui.set_toast("Settings saved".into());
    clock.advance(2000);
    let after = ui.window().take_snapshot().unwrap();
    assert_eq!(
        &before.as_bytes()[..1040 * 80 * 4],
        &after.as_bytes()[..1040 * 80 * 4]
    );
    assert_ne!(
        &before.as_bytes()[1040 * 500 * 4..],
        &after.as_bytes()[1040 * 500 * 4..]
    );
    ui.set_toast("Another notice".into());
    clock.advance(1000);
    assert_eq!(ui.get_toast(), "Another notice");
    clock.advance(1700);
    assert_eq!(ui.get_toast(), "");
    ui.set_toast_warning(true);
    ui.set_toast("Shortcut conflict".into());
    clock.advance(5000);
    assert_eq!(ui.get_toast(), "Shortcut conflict");
    ui.invoke_dismiss_toast();
    assert_eq!(ui.get_toast(), "");
}

#[test]
fn tab_focus_and_pointer_focus_paint_different_switch_rings() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_active_page(UiPage::Capture);
    ui.set_settings(crate::GeneralState {
        hide_on_capture: true,
        ..Default::default()
    });
    show(&ui);
    clock.advance(250);
    let window = ui.window();
    let snapshot = window.take_snapshot().unwrap();
    let index = snapshot
        .as_slice()
        .iter()
        .position(|p| [p.r, p.g, p.b] == [37, 99, 235])
        .expect("checked track");
    let x = index % 1040;
    let y = index / 1040;
    let ring = || {
        pixels(
            &window.take_snapshot().unwrap(),
            [23, 60, 145],
            x.saturating_sub(20)..(x + 40).min(1040),
            y.saturating_sub(5)..y + 30,
        )
    };
    let mut focused = false;
    for _ in 0..24 {
        key(window, Key::Tab);
        if ring() > 0 {
            focused = true;
            break;
        }
    }
    assert!(focused, "Tab must reach the switch and paint its ring");
    click(window, x as f32 + 2., y as f32 + 8.);
    clock.advance(200);
    assert_eq!(ring(), 0);
}

#[test]
fn ocr_row_confirms_success_restarts_on_repeat_and_reverts() {
    let clock = TestClock::install();
    let ui = OcrResultWindow::new().unwrap();
    ui.set_rows(ModelRc::from([OcrRow {
        text: "edited row".into(),
        ..Default::default()
    }]));
    let received = Rc::new(RefCell::new(Vec::new()));
    let write_ok = Rc::new(Cell::new(true));
    let (sink, ok) = (received.clone(), write_ok.clone());
    ui.on_copy_line(move |line| {
        sink.borrow_mut().push(line.to_string());
        ok.get()
    });
    show(&ui);
    let window = ui.window();
    let green = || {
        pixels(
            &window.take_snapshot().unwrap(),
            [232, 245, 236],
            940..1030,
            48..125,
        )
    };
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(710., 78.),
    });
    assert_eq!(ui.get_active_line(), 0);
    click(window, 1000., 78.);
    clock.advance(150);
    assert_eq!(&*received.borrow(), &["edited row"]);
    assert!(green() > 0);
    clock.advance(900);
    click(window, 1000., 78.);
    clock.advance(1000);
    assert!(green() > 0);
    clock.advance(600);
    clock.advance(150);
    assert_eq!(green(), 0);
    write_ok.set(false);
    click(window, 1000., 78.);
    clock.advance(150);
    assert_eq!(received.borrow().len(), 3);
    assert_eq!(green(), 0);
}

#[tokio::test]
async fn target_language_reaches_the_request_and_stays_independent_per_module() {
    use super::{
        Fixture, configure_mock,
        mock::{accept_request_body, reply},
        next,
    };
    use crate::{
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use bs_core::ModuleId;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&fixture, &server);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    bridge.bind_translation_history(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    for (page, module, index, language) in [
        (UiPage::Capture, ModuleId::Capture, 3, "ja"),
        (UiPage::Selection, ModuleId::SelectionTranslate, 4, "ko"),
        (UiPage::Io, ModuleId::IoTranslate, 5, "fr"),
    ] {
        ui.invoke_navigate(page);
        if page == UiPage::Io {
            ui.invoke_io_target(index);
        } else {
            ui.invoke_module_target(index);
        }
        reflect(
            next(&mut events, |e| {
                matches!(e, Event::Snapshot(s)
            if s.pool.bindings()[&module].target_language == language)
            })
            .await,
        );
        assert_eq!(ui.get_binding().target_index, index);
    }
    ui.set_source_text("hello".into());
    ui.invoke_io_translate();
    let (mut stream, body) = accept_request_body(&server).await;
    assert!(body.contains("to fr."));
    reply(&mut stream, "bonjour").await;
    reflect(next(&mut events, |e| matches!(e, Event::Translation(_, _))).await);
    assert_eq!(ui.get_translated_text().as_str(), "bonjour");
    ui.invoke_io_source(4);
    ui.invoke_io_swap();
    assert_eq!((ui.get_source_index(), ui.get_target_index()), (6, 3));
    reflect(next(&mut events, |e| {
        matches!(e, Event::Snapshot(s) if s.pool.bindings()[&ModuleId::IoTranslate].target_language == "ja")
    }).await);
    assert_eq!((ui.get_source_index(), ui.get_target_index()), (6, 3));
    ui.invoke_navigate(UiPage::Selection);
    assert_eq!(ui.get_binding().target_index, 4);
    ui.invoke_navigate(UiPage::Capture);
    assert_eq!(ui.get_binding().target_index, 3);
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn developer_mode_connects_labs_logging_and_sanitized_copy() {
    use std::{
        fs,
        sync::{Arc, Mutex},
        time::Instant,
    };

    use bs_core::{ModelKind, ModuleId};
    use bs_platform::{
        diagnostics::{self, Event as DiagnosticEvent},
        selection_diag,
    };
    use slint::Model;

    use super::{Fixture, KEY, accept_request, draft, next, reply, request};
    use crate::{
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use tokio::net::TcpListener;

    let clock = TestClock::install();
    let fixture = Fixture::new(false);
    let _session = diagnostics::start(&fixture.paths.data_root).unwrap();
    let path = diagnostics::path().unwrap();
    diagnostics::record(|| panic!("disabled diagnostics evaluated its event"));
    assert!(!path.parent().unwrap().exists());

    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let mut translation = draft("openai-compatible", "openai-compatible", &endpoint, KEY);
    translation.name = "diagnostic-fixture-private-model-label".into();
    translation.model_or_region = "diagnostic-fixture-private-remote-name".into();
    fixture.service.save_model(translation).unwrap();
    let mut vision = draft("cloud-vision-ocr", "cloud-vision-ocr", &endpoint, KEY);
    vision.kind = ModelKind::Ocr;
    fixture.service.save_model(vision).unwrap();
    let mut binding = fixture.service.binding(ModuleId::IoTranslate).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    binding.ocr_model_id = Some("cloud-vision-ocr".into());
    fixture
        .service
        .select_module_binding(binding, true)
        .unwrap();

    let ui = MainWindow::new().unwrap();
    ui.set_is_isolated(true);
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    let copied = Rc::new(RefCell::new(String::new()));
    let clipboard = copied.clone();
    bridge.bind_developer(
        &ui,
        diagnostics::log_path(&fixture.paths.data_root),
        move |_, _, summary| {
            clipboard.replace(summary.into());
            true
        },
    );
    show(&ui);

    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    let visible = || {
        ui.get_navigation()
            .iter()
            .any(|item| item.page == UiPage::Developer)
    };
    assert_eq!(ui.get_diagnostic_path().as_str(), path.to_str().unwrap());
    assert!(ui.get_diagnostic_logs().is_empty());
    assert!(!path.exists());
    reflect(next(&mut events, |event| matches!(event, Event::Snapshot(_))).await);
    assert!(!visible());
    ui.invoke_navigate(UiPage::Developer);
    assert_eq!(ui.get_active_page(), UiPage::Labs);

    ui.invoke_toggle_lab(UiPage::Developer, true);
    reflect(
        next(
            &mut events,
            |event| matches!(event, Event::Snapshot(s) if s.labs.is_enabled(ModuleId::Developer)),
        )
        .await,
    );
    assert!(visible() && diagnostics::enabled());
    ui.invoke_navigate(UiPage::Developer);
    assert_eq!(ui.get_active_page(), UiPage::Developer);
    assert_eq!(ui.get_diagnostic_path().as_str(), path.to_str().unwrap());
    assert!(
        ui.get_diagnostic_rows()
            .iter()
            .any(|row| row.value.contains("openai-compatible"))
    );

    let selection_row = || {
        ui.get_diagnostic_rows()
            .iter()
            .find(|row| row.label == "划词翻译" || row.label == "Selection translation")
    };
    let selection = selection_row().expect("selection enabled by default");
    let count = ui.get_diagnostic_rows().row_count();
    for enabled in [false, true] {
        ui.invoke_toggle_lab(UiPage::Selection, enabled);
        reflect(next(&mut events, |event| {
            matches!(event, Event::Snapshot(s) if s.labs.is_enabled(ModuleId::SelectionTranslate) == enabled)
        }).await);
        assert_eq!(ui.get_active_page(), UiPage::Developer);
        assert_eq!(selection_row().is_some(), enabled);
        assert_eq!(
            ui.get_diagnostic_rows().row_count(),
            count - usize::from(!enabled)
        );
        assert!(ui.invoke_copy_diagnostics());
        assert_eq!(
            copied
                .take()
                .lines()
                .any(|line| line == format!("{}: {}", selection.label, selection.value)),
            enabled
        );
    }

    // Instantiate the conditional page and its refresh timer on the software backend.
    ui.window().take_snapshot().unwrap();
    selection_diag::record("gesture", "selection_hover_icon", Instant::now());
    selection_diag::record(
        "diagnostic-fixture-private-clipboard",
        "diagnostic-fixture-private-clipboard",
        Instant::now(),
    );
    diagnostics::record(|| DiagnosticEvent::frames(15, 8000, Ok(11000), 12500));

    let network = fixture.service.network().unwrap();
    let request = request("diagnostic-fixture-private-source");
    let serve = async {
        let mut stream = accept_request(&server, "diagnostic-fixture-private-source").await;
        reply(&mut stream, "diagnostic-fixture-private-translation").await;
    };
    let (result, ()) = tokio::join!(network.router.translate(&request), serve);
    assert_eq!(
        result.unwrap().translated_text,
        "diagnostic-fixture-private-translation"
    );

    let image =
        bs_docs::InPlaceImageRenderer::encode_rgba(32, 32, [255; 32 * 32 * 4].to_vec()).unwrap();
    let serve = async {
        let mut stream = accept_request(&server, "data:image/png;base64,").await;
        reply(&mut stream, "diagnostic-fixture-private-ocr").await;
    };
    let (result, ()) = tokio::join!(network.ocr.recognize(ModuleId::IoTranslate, &image), serve);
    assert!(
        result
            .unwrap()
            .full_text
            .contains("diagnostic-fixture-private-ocr")
    );

    let serve = async {
        use tokio::io::AsyncWriteExt;
        let mut stream = accept_request(&server, "diagnostic-fixture-private-source").await;
        let body = "diagnostic-fixture-private-vendor-error";
        let response = format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let (result, ()) = tokio::join!(network.router.translate(&request), serve);
    assert!(result.is_err());

    let expected = [
        "stage=gesture",
        "stage=overlay_frames count=15",
        "module=io-translate engine=cloud-vision-ocr lines=1",
        "module=io-translate engine=openai-compatible chunks=1",
        "outcome=upstream",
    ];
    let refreshed = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            clock.advance(300);
            if expected
                .iter()
                .all(|marker| ui.get_diagnostic_logs().contains(marker))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        refreshed.is_ok(),
        "disk-ring markers: {:?}; UI markers: {:?}",
        expected.map(|marker| diagnostics::recent().contains(marker)),
        expected.map(|marker| ui.get_diagnostic_logs().contains(marker))
    );

    assert!(ui.invoke_copy_diagnostics());
    let copied = copied.take();
    assert!(copied.contains(&format!("Version: v{}", bs_core::APP_VERSION)));
    assert!(copied.contains("Mode: Isolated"));
    assert!(copied.contains("RSS: "));
    assert!(!copied.contains(&*path.to_string_lossy()));
    for output in [fs::read_to_string(path).unwrap().as_str(), &copied] {
        assert!(expected.iter().all(|marker| output.contains(marker)));
        assert!(!output.contains("diagnostic-fixture-private"));
        assert!(!output.contains(KEY));
        assert!(!output.contains(&endpoint));
    }

    ui.invoke_clear_diagnostics();
    assert_eq!(ui.get_diagnostic_logs(), "");
    assert!(fs::read(path).unwrap().is_empty());
    ui.invoke_toggle_lab(UiPage::Developer, false);
    reflect(
        next(
            &mut events,
            |event| matches!(event, Event::Snapshot(s) if !s.labs.is_enabled(ModuleId::Developer)),
        )
        .await,
    );
    assert!(!visible() && !diagnostics::enabled());
    assert_eq!(ui.get_active_page(), UiPage::Labs);
    // Parallel capture tests can log between Clear and the Labs toggle.
    // Disabling diagnostics joins the writer, so the bytes are stable here.
    let disabled_log = fs::read(path).unwrap();
    diagnostics::record(|| panic!("disabled diagnostics evaluated its event"));
    selection_diag::gesture_miss(
        bs_core::selection::GestureMiss::MissingStart,
        Instant::now(),
    );
    assert_eq!(fs::read(path).unwrap(), disabled_log);
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}
