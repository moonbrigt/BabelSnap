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

#[path = "overlay_shortcuts.rs"]
mod overlay_shortcuts;

const DARK_EDGE: [u8; 3] = [34, 40, 41];
const SWITCH_TRACK_OFF: [u8; 3] = [129, 138, 140];

struct TestClock(Rc<Cell<u64>>, Option<&'static str>);

impl Platform for TestClock {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(Default::default()))
    }
    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.0.get())
    }
    fn clipboard_text(&self, _: platform::Clipboard) -> Option<String> {
        self.1.map(str::to_owned)
    }
}

impl TestClock {
    fn install() -> Self {
        Self::with_clipboard(None)
    }
    fn with_clipboard(text: Option<&'static str>) -> Self {
        let time = Rc::new(Cell::new(0));
        platform::set_platform(Box::new(Self(time.clone(), text))).unwrap();
        Self(time, text)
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

fn control_keys(window: &Window, keys: &[&str]) {
    window.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    for &text in keys {
        window.dispatch_event(WindowEvent::KeyPressed { text: text.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: text.into() });
    }
    window.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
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
fn feature_search_opens_settings_without_switching_or_committing_a_draft() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_lab_categories(ModelRc::from(["All".into(), "Translation".into()]));
    let selection = crate::LabCardItem {
        page: UiPage::Selection,
        title: "Selection translation".into(),
        description: "Select text to translate.".into(),
        enabled: false,
        has_settings: true,
        ..Default::default()
    };
    ui.set_lab_cards(ModelRc::from([selection.clone()]));
    let toggled = Rc::new(Cell::new(false));
    let signal = toggled.clone();
    ui.on_toggle_lab(move |_, _| signal.set(true));
    let weak = ui.as_weak();
    ui.on_inspect_module(move |page| {
        let ui = weak.unwrap();
        ui.set_active_page(page);
        ui.set_inspecting_disabled(true);
    });
    let weak = ui.as_weak();
    ui.on_navigate(move |page| {
        let ui = weak.unwrap();
        ui.set_active_page(page);
        ui.set_inspecting_disabled(false);
    });
    let targets = Rc::new(RefCell::new(Vec::new()));
    let sink = targets.clone();
    ui.on_module_target(move |index| sink.borrow_mut().push(index));
    show(&ui);
    let window = ui.window();
    window.take_snapshot().unwrap();
    click(window, 794., 38.);
    window.dispatch_event(WindowEvent::KeyPressed {
        text: "划词".into(),
    });
    window.dispatch_event(WindowEvent::KeyReleased {
        text: "划词".into(),
    });
    assert_eq!(ui.get_lab_search(), "划词");
    key(window, Key::Return);
    clock.advance(1);
    assert!(ui.get_inspecting_disabled());
    assert_eq!(ui.get_active_page(), UiPage::Selection);
    click(window, 940., 432.);
    key(window, Key::DownArrow);
    assert!(targets.borrow().is_empty());
    click(window, 271., 35.);
    assert_eq!(ui.get_active_page(), UiPage::Labs);
    assert_eq!(ui.get_lab_search(), "划词");
    ui.set_lab_cards(ModelRc::from([crate::LabCardItem {
        enabled: true,
        ..selection
    }]));
    window.take_snapshot().unwrap();
    click(window, 860., 155.);
    assert_eq!(ui.get_active_page(), UiPage::Selection);
    assert!(!ui.get_inspecting_disabled());
    window.take_snapshot().unwrap();
    click(window, 940., 393.);
    key(window, Key::DownArrow);
    key(window, Key::DownArrow);
    key(window, Key::DownArrow);
    assert!(targets.borrow().is_empty());
    key(window, Key::Return);
    assert_eq!(&*targets.borrow(), &[3]);
    assert!(!toggled.get(), "browsing must never change the switch");
}

#[test]
fn popup_escape_dismisses_the_menu_before_the_window() {
    let clock = TestClock::install();
    let popup = SelectionPopup::new().unwrap();
    let dismissed = Rc::new(Cell::new(false));
    let flag = dismissed.clone();
    popup.on_dismiss(move || flag.set(true));
    show(&popup);
    clock.advance(1);
    let window = popup.window();
    key(window, Key::Tab);
    key(window, Key::Return);
    key(window, Key::DownArrow);
    key(window, Key::Escape);
    assert_eq!(popup.get_target_index(), 0);
    assert!(!dismissed.get(), "Esc must first discard the menu draft");
    key(window, Key::Escape);
    assert!(dismissed.get());
}

#[test]
fn pin_actions_keep_shortcuts_after_clicking_the_title_bar() {
    let clock = TestClock::install();
    let pin = crate::PinWindow::new().unwrap();
    pin.set_windows_chrome(true);
    let copies = Rc::new(Cell::new(0));
    let saves = Rc::new(Cell::new(0));
    let closes = Rc::new(Cell::new(0));
    let sink = copies.clone();
    pin.on_copy(move || {
        sink.set(sink.get() + 1);
        true
    });
    let sink = saves.clone();
    pin.on_save(move || sink.set(sink.get() + 1));
    let sink = closes.clone();
    pin.on_close_pin(move || sink.set(sink.get() + 1));
    show(&pin);
    let window = pin.window();
    window.set_size(LogicalSize::new(284., 180.));
    clock.advance(1);
    window.take_snapshot().unwrap();
    click(window, 17., 17.);
    assert!(!pin.get_pinned());
    control_keys(window, &["c", "s"]);
    key(window, Key::Escape);
    assert_eq!((copies.get(), saves.get(), closes.get()), (1, 1, 1));
    click(window, 270., 17.);
    assert_eq!(closes.get(), 2, "Close remains inside the narrow title bar");
}

#[test]
fn narrow_history_has_an_accessible_delete_and_reversible_clear_confirmation() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.global::<crate::I18n>().set_english(true);
    ui.set_ready(true);
    ui.set_active_page(UiPage::History);
    ui.set_history_rows(ModelRc::from([crate::HistoryRowItem {
        id: "1".into(),
        preview: "A long preview of a history entry".into(),
        ..Default::default()
    }]));
    ui.set_history_detail(crate::HistoryDetail {
        id: "1".into(),
        path: "sample.docx".into(),
        translation: "A sample".into(),
        ..Default::default()
    });
    let deleted = Rc::new(Cell::new(false));
    let flag = deleted.clone();
    ui.on_delete_history(move || flag.set(true));
    show(&ui);
    let window = ui.window();
    window.set_size(LogicalSize::new(820., 560.));
    clock.advance(1);
    let frame = window.take_snapshot().unwrap();
    // Follow the actual text position so this covers font and layout variations.
    let mut location = (0, 0, 0);
    for (i, p) in frame.as_slice().iter().enumerate() {
        let x = i % 820;
        let y = i / 820;
        if x > 500 && (145..300).contains(&y) && p.r > 130 && p.g < 100 && p.b < 100 {
            location = (location.0 + x, location.1 + y, location.2 + 1);
        }
    }
    let (x, y, count) = location;
    assert!(count > 0, "The Delete action is missing");
    assert!(x / count < 770, "Delete must fit inside the detail pane");
    click(window, (x / count) as f32, (y / count) as f32);
    assert!(deleted.get());
    click(window, 740., 38.);
    assert!(ui.get_confirm_clear());
    key(window, Key::Escape);
    assert!(!ui.get_confirm_clear());
    click(window, 740., 38.);
    assert!(ui.get_confirm_clear());
    ui.set_active_page(UiPage::General);
    clock.advance(1);
    assert!(
        !ui.get_confirm_clear(),
        "Leaving History expires the confirmation"
    );
}

#[test]
fn capture_overlay_keeps_escape_local_and_scopes_desktop_shortcuts() {
    let clock = TestClock::install();
    let overlay = crate::CaptureOverlay::new().unwrap();
    overlay.set_tool(0);
    overlay.set_pinned(true);
    overlay.set_sw(1.);
    overlay.set_sh(1.);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let sink = actions.clone();
    overlay.on_finish(move |action| sink.borrow_mut().push(action));
    let undo = Rc::new(Cell::new(0));
    let count = undo.clone();
    overlay.on_undo(move || count.set(count.get() + 1));
    show(&overlay);
    let window = overlay.window();
    clock.advance(1);
    window.take_snapshot().unwrap();
    // The first enabled control of this pinned-image fixture is the color menu.
    key(window, Key::Tab);
    key(window, Key::Return);
    key(window, Key::DownArrow);
    key(window, Key::Escape);
    assert_eq!(overlay.get_color_index(), 0);
    assert!(actions.borrow().is_empty());
    let commands = || control_keys(window, &["s", "t", "z"]);
    commands();
    assert_eq!(undo.get(), 0);
    assert!(
        actions.borrow().is_empty(),
        "Do not apply a pinned edit with desktop shortcuts"
    );
    overlay.set_pinned(false);
    overlay.set_can_undo(true);
    clock.advance(1);
    commands();
    assert_eq!(undo.get(), 1);
    assert_eq!(&*actions.borrow(), &[1, 2]);
    key(window, Key::Escape);
    assert_eq!(&*actions.borrow(), &[1, 2, -1]);
}

#[test]
fn monitoring_switch_waits_for_the_saved_setting_and_inverts_pause() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_active_page(UiPage::Selection);
    ui.set_selection_paused(true);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let sink = requests.clone();
    ui.on_selection_pause(move |pause| sink.borrow_mut().push(pause));
    show(&ui);
    let window = ui.window();
    clock.advance(1);
    let switch = || {
        let frame = window.take_snapshot().unwrap();
        pixels(&frame, DARK_EDGE, 940..1010, 198..247)
    };
    assert_eq!(switch(), 0);
    let off = || {
        let frame = window.take_snapshot().unwrap();
        pixels(&frame, SWITCH_TRACK_OFF, 940..1010, 198..247)
    };
    assert!(off() > 50);
    click(window, 976., 222.);
    assert_eq!(&*requests.borrow(), &[false], "Switch on requests a resume");
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(10., 10.),
    });
    assert_eq!(
        switch(),
        0,
        "Until an updated setting arrives, keep the saved state"
    );
    ui.set_selection_paused(false);
    clock.advance(1);
    assert!(switch() > 50);
    assert_eq!(off(), 0);
    key(window, Key::Space);
    assert_eq!(
        &*requests.borrow(),
        &[false, true],
        "Switch off requests a pause"
    );
}

#[test]
fn image_and_document_tabs_expose_ocr_scope_separately_from_translation() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.global::<crate::I18n>().set_english(true);
    ui.set_ready(true);
    ui.set_active_page(UiPage::Io);
    let requested = Rc::new(RefCell::new(Vec::new()));
    let sink = requested.clone();
    ui.on_open_pool(move |kind, bind| sink.borrow_mut().push((kind, bind)));
    show(&ui);
    let window = ui.window();
    window.set_size(LogicalSize::new(820., 560.));
    let ocr_heading = |scope: &str| {
        ui.set_binding(crate::ActiveBindingInfo {
            translation: "A translation service with a very long display name".into(),
            scope: "On device".into(),
            ocr: "A very long display name for the image recognition service".into(),
            ocr_scope: scope.into(),
            ..Default::default()
        });
        clock.advance(1);
        let frame = window.take_snapshot().unwrap();
        frame
            .as_slice()
            .as_chunks::<820>()
            .0
            .iter()
            .skip(112)
            .take(26)
            .flat_map(|row| row[530..735].iter().copied())
            .collect::<Vec<_>>()
    };
    for tab in [1, 2] {
        ui.set_io_tab(tab);
        let online = ocr_heading("Online");
        assert!(
            online != ocr_heading("On device"),
            "The OCR location must be visible despite the model name"
        );
        click(window, 764., 134.);
    }
    assert_eq!(
        &*requested.borrow(),
        &[(crate::PoolKind::Ocr, true), (crate::PoolKind::Ocr, true)]
    );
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
fn selection_popup_sizes_first_feedback_and_reused_content() {
    TestClock::install();
    let popup = SelectionPopup::new().unwrap();
    popup.set_source("Hello".into());
    popup.set_busy(true);
    assert!(
        popup.get_content_height() <= 210.,
        "first feedback is compact"
    );
    show(&popup);
    let window = popup.window();
    window.set_size(LogicalSize::new(480., popup.get_content_height()));
    popup.set_busy(false);
    popup.set_translated("你好".into());
    let compact = popup.get_content_height();
    assert!(compact <= 210.);
    popup.set_translated("这是较长的译文。".repeat(200).into());
    assert!((400.0..=430.0).contains(&popup.get_content_height()));
    popup.set_translated("再见".into());
    popup.invoke_reset_session();
    assert_eq!(popup.get_content_height(), compact);
}

#[test]
fn selection_popup_commits_only_the_confirmed_row_and_ignores_retired_models() {
    let clock = TestClock::install();
    let popup = SelectionPopup::new().unwrap();
    popup.set_translation_models(ModelRc::from(["One".into(), "Two".into()]));
    popup.set_model_index(1);
    let received = Rc::new(RefCell::new(Vec::new()));
    let sink = received.clone();
    popup.on_select_model(move |index| sink.borrow_mut().push(index));
    show(&popup);
    let window = popup.window();
    clock.advance(1);
    key(window, Key::Tab);
    key(window, Key::Return);
    key(window, Key::UpArrow);
    assert!(received.borrow().is_empty());
    key(window, Key::Escape);
    assert!(received.borrow().is_empty());
    key(window, Key::Return);
    key(window, Key::UpArrow);
    key(window, Key::Return);
    assert_eq!(&*received.borrow(), &[0]);
    popup.set_model_index(0);
    clock.advance(1);
    key(window, Key::Return);
    key(window, Key::DownArrow);
    popup.set_translation_models(ModelRc::from(["New".into()]));
    popup.set_model_index(-1);
    clock.advance(1);
    key(window, Key::Return);
    assert_eq!(&*received.borrow(), &[0], "old draft was discarded");
    assert_eq!(popup.get_model_index(), -1);
}

#[test]
fn popup_session_change_discards_an_open_language_menu_even_if_the_index_matches() {
    let clock = TestClock::install();
    let popup = SelectionPopup::new().unwrap();
    popup.set_target_index(2);
    let received = Rc::new(RefCell::new(Vec::new()));
    let sink = received.clone();
    popup.on_target(move |index| sink.borrow_mut().push(index));
    show(&popup);
    let window = popup.window();
    clock.advance(1);
    key(window, Key::Tab);
    key(window, Key::Return);
    key(window, Key::DownArrow);
    popup.invoke_reset_session();
    key(window, Key::Return);
    assert!(received.borrow().is_empty());
    key(window, Key::DownArrow);
    key(window, Key::Return);
    assert_eq!(&*received.borrow(), &[3]);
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
        .enumerate()
        .find(|(index, p)| {
            // Limit the sample to the settings form, excluding the sidebar.
            index % 1040 > 900 && index / 1040 > 120 && [p.r, p.g, p.b] == DARK_EDGE
        })
        .map(|(index, _)| index)
        .expect("checked track");
    let x = index % 1040;
    let y = index / 1040;
    let ring = || {
        pixels(
            &window.take_snapshot().unwrap(),
            [84, 86, 80],
            x.saturating_sub(20)..(x + 40).min(1040),
            y.saturating_sub(5)..y + 30,
        )
    };
    assert_eq!(ring(), 0);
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
fn unavailable_vision_model_explains_its_reason_by_keyboard_without_being_selected() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_pool_open(true);
    ui.set_pool_vision(true);
    ui.set_pool_can_bind(true);
    ui.set_pool_show_ocr(false);
    ui.set_pool_groups(ModelRc::from([crate::ModelGroup {
        title: "Local".into(),
        rows: ModelRc::from([crate::ModelRowItem {
            id: "text".into(),
            name: "Text engine".into(),
            ready: true,
            selectable: false,
            reason: "Only text input is supported".into(),
            ..Default::default()
        }]),
    }]));
    ui.on_choose_model(|_| panic!("a disabled row must never commit"));
    show(&ui);
    clock.advance(250);
    let window = ui.window();
    // The only focusable action in the row is the explanation button.
    let focused = (0..24).any(|_| {
        key(window, Key::Tab);
        let frame = window.take_snapshot().unwrap();
        pixels(&frame, [84, 86, 80], 780..1020, 174..320) > 50
    });
    assert!(focused, "the reason must be reachable with Tab");
    let before = window.take_snapshot().unwrap();
    key(window, Key::Return);
    clock.advance(150);
    let after = window.take_snapshot().unwrap();
    // Opening the explanation changes the summary above the model list.
    let band = 1040 * 98..1040 * 162;
    assert!(before.as_slice()[band.clone()] != after.as_slice()[band]);
    assert!(ui.get_pool_open());
}

#[test]
fn selection_errors_do_not_change_the_registered_shortcut() {
    use crate::{
        commands::Event,
        selection::{Display, Status},
        ui_bridge::UiState,
        ui_events::on_event,
    };
    let _clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    let mut state = UiState::default();
    let mut emit = |display| on_event(&ui, &mut state, Event::Selection(display));
    emit(Display::Status(Status::Notice("selection-hotkey")));
    for reason in ["selection-target", "selection-apps-failed"] {
        emit(Display::Notice(reason));
        assert!(ui.get_selection_registered());
        assert!(!ui.get_selection_registration_error());
    }
    emit(Display::Status(Status::Notice("selection-hotkey-failed")));
    assert!(!ui.get_selection_registered());
    assert!(ui.get_selection_registration_error());
    emit(Display::Status(Status::Notice("selection-paused")));
    assert!(!ui.get_selection_registration_error());
}

#[test]
fn ocr_keyboard_tracks_the_line_and_editing_cancels_pending_translation() {
    let clock = TestClock::install();
    let ui = OcrResultWindow::new().unwrap();
    ui.set_rows(ModelRc::from(["first", "second", "last"].map(|text| {
        OcrRow {
            text: text.into(),
            ..Default::default()
        }
    })));
    ui.set_source_text("first\nsecond\nlast".into());
    let copied = Rc::new(RefCell::new(String::new()));
    let sink = copied.clone();
    ui.on_copy_line(move |text| {
        sink.replace(text.to_string());
        true
    });
    show(&ui);
    let window = ui.window();
    click(window, 710., 78.);
    clock.advance(1);
    for (move_key, expected) in [
        (Key::DownArrow, 1),
        (Key::End, 2),
        (Key::UpArrow, 1),
        (Key::Home, 0),
        (Key::DownArrow, 1),
    ] {
        key(window, move_key);
        clock.advance(1);
        assert_eq!(ui.get_active_line(), expected);
    }
    key(window, Key::Return);
    assert_eq!(*copied.borrow(), "second");
    let cancelled = Rc::new(Cell::new(0));
    let signal = cancelled.clone();
    ui.on_cancel(move || signal.set(signal.get() + 1));
    ui.set_translated_text("stale".into());
    ui.set_can_pin_partial(true);
    ui.set_busy(true);
    click(window, 974., 38.);
    assert!(ui.get_editing());
    click(window, 710., 140.);
    key(window, Key::End);
    key(window, Key::Backspace);
    assert_eq!(cancelled.get(), 1);
    assert!(!ui.get_can_pin_partial());
    assert_eq!(ui.get_translated_text(), "");
    assert_eq!(ui.get_content(), ui.get_source_text());
    ui.set_can_pin_partial(true);
    ui.set_translated_text("draft!".into());
    ui.set_reading_translation(true);
    ui.set_busy(true);
    clock.advance(1);
    click(window, 710., 140.);
    key(window, Key::End);
    key(window, Key::Backspace);
    assert_eq!(cancelled.get(), 2);
    assert_eq!(ui.get_content(), "draft");
    assert!(!ui.get_can_pin_partial());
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

#[test]
fn window_text_shortcut_only_submits_from_the_ready_source_and_never_cancels() {
    use crate::{commands::Command, ui_bridge::Bridge};
    let clock = TestClock::with_clipboard(Some("first"));
    let ui = MainWindow::new().unwrap();
    let (bus, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, bus, Default::default());
    bridge.bind_translation_history(&ui);
    ui.set_ready(true);
    ui.set_active_page(UiPage::Io);
    show(&ui);
    let window = ui.window();
    clock.advance(1);
    window.take_snapshot().unwrap();
    click(window, 350., 243.);
    let submit = || control_keys(window, &["\n"]);
    submit();
    assert!(commands.try_recv().is_err());
    control_keys(window, &["v"]);
    key(window, Key::Return);
    assert_eq!(ui.get_source_text(), "first\n");
    window.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    key(window, Key::Return);
    window.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
    assert_eq!(ui.get_source_text(), "first\n\n");
    window.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    window.dispatch_event(WindowEvent::KeyPressRepeated {
        text: Key::Return.into(),
    });
    window.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    assert!(!ui.get_translation_busy() && commands.try_recv().is_err());

    // Slint's public WindowEvent has no composition variant. Set the preedit
    // property on the actual focused input and dispatch the normal shortcut.
    use slint::private_unstable_api::re_exports::{ItemRc, TextInput, WindowInner};
    use std::ops::ControlFlow;
    let input = ItemRc::new_root(WindowInner::from_pub(window).component())
        .visit_descendants(|item| {
            if let Some(field) = item.downcast::<TextInput>()
                && field.as_pin_ref().has_focus()
            {
                return ControlFlow::Break(field);
            }
            ControlFlow::Continue(())
        })
        .expect("source has focus");
    input.as_pin_ref().preedit_text.set("zhong".into());
    submit();
    assert!(!ui.get_translation_busy() && commands.try_recv().is_err());
    input.as_pin_ref().preedit_text.set("".into());
    let mut binding = ui.get_binding();
    binding.unconfirmed = true;
    ui.set_binding(binding.clone());
    submit();
    assert!(commands.try_recv().is_err());
    binding.unconfirmed = false;
    ui.set_binding(binding);
    submit();
    assert!(
        matches!(commands.try_recv(), Ok(Command::Translate(_, req)) if req.text == "first\n\n")
    );
    submit();
    assert!(ui.get_translation_busy() && commands.try_recv().is_err());
    control_keys(window, &["v"]);
    assert!(matches!(
        commands.try_recv(),
        Ok(Command::CancelTranslation)
    ));
    assert!(!ui.get_translation_busy());
    click(window, 814., 243.);
    submit();
    assert!(commands.try_recv().is_err());
}

#[test]
fn focused_translate_button_ignores_ctrl_enter_and_leaving_text_cancels_only_text() {
    use crate::{
        commands::{Command, Event},
        ui_bridge::Bridge,
        ui_events::on_event,
    };
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    let (bus, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, bus, Default::default());
    bridge.bind_translation_history(&ui);
    ui.set_ready(true);
    ui.set_active_page(UiPage::Io);
    bridge.bind_io_files(&ui, || Err(arboard::Error::ContentNotAvailable), |_| Ok(()));
    let files = ui.global::<crate::IoFiles>();
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("active.docx");
    std::fs::write(&doc, b"fixture").unwrap();
    files.invoke_choose_path(doc.to_str().unwrap().into(), false);
    use slint::Model;
    let job = files.get_documents().row_data(0).unwrap().ticket;
    files.invoke_submit_document(job);
    assert!(
        matches!(commands.try_recv(), Ok(Command::Io(crate::io_work::IoCommand::SubmitDocument(ticket, ..))) if job == ticket)
    );
    ui.set_source_text("draft".into());
    ui.invoke_source_edited("draft".into());
    show(&ui);
    let window = ui.window();
    clock.advance(1);
    window.take_snapshot().unwrap();
    use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc, WindowInner};
    let click_label = |label: &str| {
        let point = ItemRc::new_root(WindowInner::from_pub(window).component())
            .visit_descendants(|item| {
                if item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|text| text == label)
                {
                    return std::ops::ControlFlow::Break(
                        item.map_to_window(item.geometry().center()),
                    );
                }
                std::ops::ControlFlow::Continue(())
            })
            .unwrap_or_else(|| panic!("missing button {label}"));
        click(window, point.x, point.y);
    };
    click_label("翻译");
    assert!(matches!(commands.try_recv(), Ok(Command::Translate(..))));
    control_keys(window, &["\n"]);
    assert!(ui.get_translation_busy() && commands.try_recv().is_err());
    key(window, Key::Space);
    assert!(matches!(
        commands.try_recv(),
        Ok(Command::CancelTranslation)
    ));
    key(window, Key::Return);
    let Ok(Command::Translate(ticket, _)) = commands.try_recv() else {
        panic!("plain Enter should activate the focused button")
    };
    click_label("图片");
    assert_eq!(ui.get_io_tab(), 1);
    assert!(matches!(
        commands.try_recv(),
        Ok(Command::CancelTranslation)
    ));
    assert!(!ui.get_translation_busy() && commands.try_recv().is_err());
    let row = files.get_documents().row_data(0).unwrap();
    assert!(row.busy && !row.cancelling && row.ticket == job);
    assert_ne!(bridge.state.lock().unwrap().translation_ticket, ticket);
    on_event(
        &ui,
        &mut bridge.state.lock().unwrap(),
        Event::Translation(ticket, Ok(text_outcome())),
    );
    assert_eq!(ui.get_source_text(), "draft");
    assert!(ui.get_translated_text().is_empty() && ui.get_result_summary().is_empty());
}

fn text_outcome() -> crate::commands::TranslationOutcome {
    use bs_core::{HistorySourceKind, NewHistoryEntry};
    crate::commands::TranslationOutcome {
        trace: Default::default(),
        history_id: None,
        entry: NewHistoryEntry {
            source_kind: HistorySourceKind::IoText,
            source_app: None,
            source_language: "en".into(),
            target_language: "zh-Hans".into(),
            source_text: "hello".into(),
            translated_text: "你好".into(),
            translation_model: "fixture".into(),
            ocr_engine_name: None,
            latency_ms: 10,
            result_file_path: None,
        },
    }
}

#[test]
fn window_clear_edit_and_language_changes_reject_late_results() {
    use crate::{
        commands::{BindingChange, Command, Event},
        ui_bridge::Bridge,
        ui_events::on_event,
        view_model as vm,
    };
    let _clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    let (bus, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, bus, Default::default());
    bridge.bind_translation_history(&ui);
    ui.set_ready(true);
    ui.set_active_page(UiPage::Io);
    let target = vm::target_index("zh-Hans");
    ui.set_target_index(target);
    ui.invoke_io_swap();
    assert_eq!((ui.get_source_index(), ui.get_target_index()), (0, target));
    assert!(!ui.get_toast().is_empty() && commands.try_recv().is_err());
    let deliver = |ticket| {
        let result = text_outcome();
        on_event(
            &ui,
            &mut bridge.state.lock().unwrap(),
            Event::Translation(ticket, Ok(result)),
        );
    };
    for step in 0..3 {
        ui.set_source_text("hello".into());
        ui.invoke_source_edited("hello".into());
        ui.invoke_io_translate();
        let Ok(Command::Translate(ticket, _)) = commands.try_recv() else {
            panic!("missing request")
        };
        match step {
            0 => ui.invoke_io_clear(),
            1 => {
                ui.set_source_text("changed".into());
                ui.invoke_source_edited("changed".into());
            }
            _ => ui.invoke_io_source(vm::source_index("en")),
        }
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::CancelTranslation)
        ));
        deliver(ticket);
        assert_eq!(ui.get_source_text(), ["", "changed", "hello"][step]);
        assert!(!ui.get_translation_busy() && ui.get_translated_text().is_empty());
        assert!(
            ui.get_result_summary().is_empty() && bridge.state.lock().unwrap().result.is_none()
        );
    }
    assert!(matches!(
        commands.try_recv(),
        Ok(Command::Bind(_, BindingChange::Languages(..)))
    ));
}

#[test]
fn swap_during_an_earlier_save_does_not_relabel_the_previous_translation() {
    use crate::{
        commands::Event, io_work::IoEvent, ui_bridge::Bridge, ui_events::on_event, view_model as vm,
    };
    let _clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    let (bus, _commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, bus, Default::default());
    bridge.bind_translation_history(&ui);
    ui.set_source_text("hello".into());
    ui.set_target_index(vm::target_index("zh-Hans"));
    let reflect = |event| on_event(&ui, &mut bridge.state.lock().unwrap(), event);
    reflect(Event::Translation(0, Ok(text_outcome())));
    ui.invoke_io_target(vm::target_index("fr"));
    ui.invoke_io_swap();
    assert_eq!(ui.get_source_index(), vm::source_index("fr"));
    reflect(Event::RestoreIoLanguages("auto".into(), "fr".into()));
    reflect(Event::Io(IoEvent::LanguagesSaved(
        "fr".into(),
        "en".into(),
        true,
    )));
    assert_eq!(ui.get_source_text(), "hello");
}

#[test]
fn developer_actions_fit_and_export_accepts_tab_enter_and_click() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_active_page(UiPage::Developer);
    ui.set_diagnostic_path("C:\\fixture\\logs\\diagnostics.log".into());
    ui.set_diagnostic_rows(ModelRc::from(
        vec![
            crate::DiagnosticRow {
                label: "Selection translation".into(),
                value: "openai-compatible".into()
            };
            6
        ]
        .as_slice(),
    ));
    let count = Rc::new(Cell::new(0));
    let activated = count.clone();
    ui.on_export_diagnostics(move || activated.set(activated.get() + 1));
    show(&ui);
    let window = ui.window();
    for en in [false, true] {
        ui.global::<crate::I18n>().set_english(en);
        for width in [820, 1040] {
            window.set_size(LogicalSize::new(width as f32, 560.));
            ui.set_diagnostic_disk_write_failed(width == 820);
            clock.advance(300);
            let frame = window.take_snapshot().unwrap();
            assert_eq!(frame.width(), width as u32);
            let (x, y) = frame
                .as_slice()
                .iter()
                .enumerate()
                .find_map(|(index, p)| {
                    let (x, y) = (index % width, index / width);
                    (x > width - 150 && y < 95 && [p.r, p.g, p.b] == DARK_EDGE).then_some((x, y))
                })
                .expect("visible primary action in the header");
            assert!(pixels(&frame, DARK_EDGE, width - 150..width, 0..95) > 1100);
            let before = count.get();
            click(window, (x + 8) as f32, (y + 12) as f32);
            assert_eq!(count.get(), before + 1);
            ui.set_exporting_diagnostics(true);
            click(window, (x + 8) as f32, (y + 12) as f32);
            assert_eq!(count.get(), before + 1);
            ui.set_exporting_diagnostics(false);
            for _ in 0..24 {
                key(window, Key::Tab);
                key(window, Key::Return);
                if count.get() > before + 1 {
                    break;
                }
            }
            assert_eq!(count.get(), before + 2, "keyboard export");
        }
    }
}

#[tokio::test]
async fn auto_swap_commits_only_after_save_and_only_for_the_unedited_source() {
    use crate::{
        commands::{Command, Event},
        ui_bridge::Bridge,
        ui_events::on_event,
        view_model as vm,
    };
    let _clock = TestClock::install();
    for edit in [false, true] {
        let fixture = super::Fixture::new(false);
        let mut binding = fixture.service.binding(super::MODULE).unwrap();
        binding.source_language = "auto".into();
        binding.target_language = "zh-Hans".into();
        fixture
            .service
            .select_module_binding(binding, true)
            .unwrap();
        let ui = MainWindow::new().unwrap();
        let (bus, mut events, controller) = fixture.start();
        let bridge = Bridge::new(&ui, bus.clone(), Default::default());
        bridge.bind_translation_history(&ui);
        ui.set_active_page(UiPage::Io);
        let reflect = |event| on_event(&ui, &mut bridge.state.lock().unwrap(), event);
        reflect(super::next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
        ui.set_source_text("hello".into());
        ui.invoke_source_edited("hello".into());
        let ticket = bridge.state.lock().unwrap().translation_ticket;
        reflect(Event::Translation(ticket, Ok(text_outcome())));
        assert!(!ui.get_result_summary().is_empty());
        assert_eq!(ui.get_source_index(), 0);
        ui.invoke_io_swap();
        assert_eq!(ui.get_source_text(), "hello");
        assert_eq!(ui.get_translated_text(), "你好");
        if edit {
            ui.set_source_text("edited".into());
            ui.invoke_source_edited("edited".into());
        }
        reflect(
            super::next(&mut events, |event| {
                matches!(
                    event,
                    Event::Io(crate::io_work::IoEvent::LanguagesSaved(..))
                )
            })
            .await,
        );
        reflect(super::next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
        assert_eq!(ui.get_source_index(), vm::source_index("zh-Hans"));
        assert_eq!(ui.get_target_index(), vm::target_index("en"));
        let expected = if edit { "edited" } else { "你好" };
        assert_eq!(ui.get_source_text(), expected);
        assert_eq!(ui.get_char_count(), expected.chars().count() as i32);
        assert!(ui.get_translated_text().is_empty() && ui.get_result_summary().is_empty());
        bus.send(Command::Stop).unwrap();
        controller.await.unwrap();
    }
}

#[test]
fn document_picker_reserves_the_full_localized_label_at_minimum_width() {
    slint::slint! {
        #[edition = "1.19"]
        import { ActionButton } from "ui/theme.slint";
        export component NaturalAction inherits Window {
            in property <string> label;
            out property <length> required: button.min-width;
            button := ActionButton { label: root.label; primary: true; large: true; }
        }
    }

    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    let reference = NaturalAction::new().unwrap();
    ui.set_ready(true);
    ui.set_active_page(UiPage::Io);
    ui.set_io_tab(2);
    show(&ui);
    ui.window().set_size(LogicalSize::new(820., 560.));
    for (english, label) in [(true, "Choose document"), (false, "选择文档")] {
        ui.global::<crate::I18n>().set_english(english);
        reference.set_label(label.into());
        clock.advance(1);
        let frame = ui.window().take_snapshot().unwrap();
        // The empty drop area contains a single filled action. Measure its
        // uninterrupted background above/below the text, excluding navigation.
        let actual = (180..490)
            .map(|y| pixels(&frame, DARK_EDGE, 220..820, y..y + 1))
            .max()
            .unwrap();
        let required = reference.get_required().floor() as usize;
        assert!(
            required > 0 && actual >= required,
            "{label}: {actual} < {required}"
        );
    }
}

#[test]
fn window_file_actions_fit_both_locales() {
    use crate::IoFiles;
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_active_page(UiPage::Io);
    show(&ui);
    let window = ui.window();
    let files = ui.global::<IoFiles>();
    let frame = slint::Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
        &[34u8, 60, 180, 255].repeat(240 * 120),
        240,
        120,
    ));
    files.set_original_image(frame.clone());
    files.set_translated_image(frame);
    files.set_has_image(true);
    files.set_has_overflow(true);
    files.set_image_source("example".into());
    let cleared = Rc::new(Cell::new(false));
    let observed = cleared.clone();
    files.on_clear_image(move || observed.set(true));
    for en in [true, false] {
        ui.global::<crate::I18n>().set_english(en);
        for width in [820, 940, 1100] {
            window.set_size(LogicalSize::new(width as f32, 560.));
            ui.set_io_tab(1);
            files.set_image_selected(true);
            clock.advance(1);
            let snapshot = window.take_snapshot().unwrap();
            assert_eq!(snapshot.width(), width);
            if let Some(dir) = std::env::var_os("BS_IO_PREVIEW_DIR") {
                let png = bs_docs::InPlaceImageRenderer::encode_rgba(
                    width,
                    560,
                    snapshot.as_bytes().to_vec(),
                )
                .unwrap();
                std::fs::write(
                    std::path::PathBuf::from(dir).join(format!("image-{en}-{width}.png")),
                    png,
                )
                .unwrap();
            }
            cleared.set(false);
            for y in [206., 243.] {
                click(window, width as f32 - 54., y);
            }
            assert!(cleared.get(), "Clear unreachable, en={en}, width={width}");
        }
    }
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

    let clock = TestClock::with_clipboard(Some("hello"));
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&fixture, &server);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    let copied = Rc::new(RefCell::new(String::new()));
    let observed = copied.clone();
    bridge.bind_translation_with_copy(&ui, move |_, _, text| {
        observed.replace(text.to_owned());
        true
    });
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
    show(&ui);
    clock.advance(1);
    ui.window().take_snapshot().unwrap();
    click(ui.window(), 350., 243.);
    control_keys(ui.window(), &["v"]);
    assert_eq!(ui.get_source_text(), "hello");
    ui.invoke_io_translate();
    let (mut stream, body) = accept_request_body(&server).await;
    assert!(body.contains("to fr."));
    reply(&mut stream, "bonjour").await;
    reflect(next(&mut events, |e| matches!(e, Event::Translation(_, _))).await);
    assert_eq!(ui.get_translated_text().as_str(), "bonjour");

    clock.advance(1);
    ui.window().take_snapshot().unwrap();
    click(ui.window(), 904., 148.);
    assert_eq!(*copied.borrow(), "bonjour");
    ui.invoke_io_target(ui.get_target_index());
    assert_eq!(ui.get_translated_text().as_str(), "bonjour");
    assert!(state.lock().unwrap().result.is_some());
    ui.set_source_text("edited".into());
    ui.invoke_source_edited("edited".into());
    assert!(ui.get_translated_text().is_empty());
    assert!(state.lock().unwrap().result.is_none());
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
async fn changed_format_arguments_warn_without_rewriting_the_translation() {
    use super::{
        Fixture, configure_mock,
        mock::{accept_request, reply},
        next,
    };
    use crate::{
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use std::sync::{Arc, Mutex};
    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let server = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    configure_mock(&fixture, &server);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    bridge.bind_translation_history(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    ui.invoke_navigate(UiPage::Io);
    let source = "Processed %d rows in %.2f seconds.";
    for (answer, warning) in [
        ("在 %.2f 秒内处理了 %d 行。", true),
        ("处理了 %d 行，用时 %.2f 秒。", false),
    ] {
        ui.set_source_text(source.into());
        ui.invoke_source_edited(source.into());
        assert!(ui.get_result_summary().is_empty());
        ui.invoke_io_translate();
        reply(&mut accept_request(&server, source).await, answer).await;
        reflect(next(&mut events, |e| matches!(e, Event::Translation(..))).await);
        assert_eq!(ui.get_translated_text().as_str(), answer);
        assert_eq!(ui.get_result_summary().contains("占位符"), warning);
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn each_window_target_reaches_display_copy_history_and_export() {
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
    use std::sync::{Arc, Mutex};

    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let server = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    configure_mock(&fixture, &server);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    let copied = Rc::new(RefCell::new(String::new()));
    let observed = copied.clone();
    bridge.bind_translation_with_copy(&ui, move |_, _, text| {
        observed.replace(text.to_owned());
        true
    });
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    ui.invoke_navigate(UiPage::Io);

    for (index, &target) in bs_core::TRANSLATION_LANGUAGES[1..].iter().enumerate() {
        let text = format!("source {index}");
        let translated = format!("translation {target}");
        if ui.get_target_index() != index as i32 {
            ui.invoke_io_target(index as i32);
            reflect(next(&mut events, |e| matches!(e, Event::Snapshot(s) if s.pool.bindings()[&bs_core::ModuleId::IoTranslate].target_language == target)).await);
        }
        ui.set_source_text(text.clone().into());
        ui.invoke_source_edited(text.clone().into());
        ui.invoke_io_translate();
        let (mut stream, body) = accept_request_body(&server).await;
        assert!(body.contains(&format!("to {target}.")) && body.contains(&text));
        reply(&mut stream, &translated).await;
        reflect(next(&mut events, |e| matches!(e, Event::Translation(_, _))).await);
        assert_eq!(ui.get_translated_text().as_str(), translated);
        assert!(ui.invoke_io_copy());
        assert_eq!(*copied.borrow(), translated);
        ui.invoke_io_save();
        let Event::Exported(path) = next(&mut events, |e| matches!(e, Event::Exported(_))).await
        else {
            unreachable!()
        };
        assert!(path.starts_with(&fixture.paths.results_dir));
        let file = std::fs::read_to_string(path).unwrap();
        assert!(file.contains(&text) && file.contains(&translated));
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    let rows = fixture
        .service
        .search_history(&bs_core::HistoryQuery::default())
        .unwrap();
    assert_eq!(rows.len(), 9);
    for row in rows {
        assert_eq!(
            row.content.translated_text,
            format!("translation {}", row.content.target_language)
        );
    }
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
    diagnostics::record(|| {
        DiagnosticEvent::frames(Default::default(), 15, 8000, Ok(7200), Ok(11000), 12500)
    });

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
    assert!(!copied.contains("Displays: count="));
    assert!(!copied.contains(&*path.to_string_lossy()));
    for output in [fs::read_to_string(path).unwrap().as_str(), &copied] {
        assert!(expected.iter().all(|marker| output.contains(marker)));
        assert!(!output.contains("diagnostic-fixture-private"));
        assert!(!output.contains(KEY));
        assert!(!output.contains(&endpoint));
    }

    let failed_request = diagnostics::archive().unwrap();
    let response = failed_request
        .logs
        .lines()
        .find(|line| line.contains("http=503"))
        .unwrap();
    let id = response
        .split_ascii_whitespace()
        .find(|v| v.starts_with("id="))
        .unwrap();
    assert!(failed_request.errors.contains("http=503"));
    assert!(
        failed_request
            .logs
            .lines()
            .any(|line| line.starts_with("translate ")
                && line.contains("outcome=upstream")
                && line.split_ascii_whitespace().any(|v| v == id))
    );

    bridge.bind_export(&ui, |_, _| Ok(None));
    ui.invoke_export_diagnostics();
    assert_eq!(ui.get_toast(), "已取消导出日志");
    assert!(!ui.get_exporting_diagnostics());
    bridge.bind_export(&ui, |_, _| Err(3002));
    ui.invoke_export_diagnostics();
    assert!(ui.get_toast_warning());
    assert!(!ui.get_exporting_diagnostics());

    let bad_destination = path.join("invalid.txt");
    bridge.bind_export(&ui, move |_, _| Ok(Some(bad_destination.clone())));
    ui.invoke_export_diagnostics();
    assert!(ui.get_exporting_diagnostics());
    reflect(
        next(&mut events, |e| {
            matches!(e, Event::DiagnosticsExported(Err(())))
        })
        .await,
    );
    assert!(ui.get_toast_warning() && !ui.get_exporting_diagnostics());
    assert!(ui.get_toast().contains("无法导出日志"));

    // A closed log segment and a forged record must not bypass the writer's privacy boundary.
    let old = path.with_extension("log.1");
    fs::write(&old, concat!(
        "capture unix_ms=13 stage=enumerate_windows count=907 elapsed_ms=1\n",
        "translate unix_ms=42 stage=complete engine=diagnostic-fixture-private-name\n",
        "selection unix_ms=43 stage=gesture outcome=https://example.invalid/?token=diagnostic-fixture-private\n",
        "timing unix_ms=12 stage=WindowReady path=C:\\Users\\diagnostic-fixture-private\n",
    )).unwrap();
    #[cfg(windows)]
    let destination = fixture
        .paths
        .data_root
        .join("diagnostic-fixture-private-report.txt");
    #[cfg(not(windows))]
    let destination = fixture.paths.data_root.clone();
    bridge.bind_export(&ui, move |_, _| Ok(Some(destination.clone())));
    ui.invoke_export_diagnostics();
    assert!(ui.get_exporting_diagnostics());
    let event = next(&mut events, |e| matches!(e, Event::DiagnosticsExported(_))).await;
    let Event::DiagnosticsExported(Ok(ref saved)) = event else {
        panic!("export failed")
    };
    let report = fs::read_to_string(saved).unwrap();
    let (header, _) = report.split_once("\nFeatures and bindings\n").unwrap();
    for feature in bs_core::LabsCatalog::all() {
        assert!(!header.contains(&format!("{}: ", feature.title_en)));
    }
    let displays = header.split_once("\nDisplays: count=").unwrap().1;
    let mut lines = displays.lines();
    let count = lines.next().unwrap().parse::<usize>().unwrap();
    assert_eq!(lines.clone().count(), count);
    for line in lines {
        let mut fields = line.split_whitespace();
        assert_eq!(fields.next(), Some("monitor"));
        for key in ["x=", "y=", "width=", "height=", "dpi="] {
            let value = fields.next().unwrap().strip_prefix(key).unwrap();
            assert!(value.parse::<i32>().is_ok());
        }
        assert!(matches!(
            fields.next(),
            Some("primary=true" | "primary=false")
        ));
        assert_eq!(fields.next(), None);
    }
    for value in [
        "Mode: Isolated",
        "Features and bindings",
        "RapidOCR loaded=",
        "Recent errors",
        "All retained sanitized events",
        "count=907",
        "skipped=3",
        "http=503",
        "stage=ExportLogs",
        "level=ERROR",
        "utc=",
    ] {
        assert!(report.contains(value), "missing {value}");
    }
    for value in [
        "diagnostic-fixture-private",
        &endpoint,
        KEY,
        &path.to_string_lossy(),
        "data:image",
        "C:\\Users\\",
    ] {
        assert!(!report.contains(value));
    }
    let label = saved.to_string_lossy().into_owned();
    reflect(event);
    assert!(!ui.get_toast_warning() && !ui.get_exporting_diagnostics());
    assert!(ui.get_toast().contains(label.as_str()));
    diagnostics::archive().unwrap();
    ui.invoke_clear_diagnostics();
    assert!(!old.exists());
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

#[tokio::test]
async fn search_inspect_enable_change_language_and_restart() {
    use super::{Fixture, next, open};
    use crate::{
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use bs_core::ModuleId;
    use slint::Model;
    use std::sync::{Arc, Mutex};

    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let id = ModuleId::SelectionTranslate;
    fixture.service.set_lab(id, false).unwrap();
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    bridge.bind_translation_history(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    ui.set_lab_search("划词".into());
    ui.invoke_filter_labs(ui.get_lab_search(), 0);
    let row = ui.get_lab_cards().row_data(0).unwrap();
    assert!(row.has_settings && !row.enabled);
    assert_eq!(row.page, UiPage::Selection);
    ui.invoke_inspect_module(row.page);
    assert!(ui.get_inspecting_disabled());
    let original = fixture.service.binding(id).unwrap();
    ui.invoke_module_target(4);
    assert!(!open(&fixture.paths).settings.labs().unwrap().is_enabled(id));
    ui.invoke_navigate(UiPage::Labs);
    ui.invoke_toggle_lab(row.page, true);
    reflect(
        next(
            &mut events,
            |e| matches!(e, Event::Snapshot(s) if s.labs.is_enabled(id)),
        )
        .await,
    );
    ui.invoke_navigate(row.page);
    assert_eq!(original, fixture.service.binding(id).unwrap());
    assert!(!ui.get_inspecting_disabled());
    for (index, code) in crate::view_model::LANGUAGE_CODES.iter().skip(1).enumerate() {
        ui.invoke_module_target(index as i32);
        reflect(next(&mut events, |e| matches!(e, Event::Snapshot(s) if s.pool.bindings()[&id].target_language == *code)).await);
        assert_eq!(ui.get_binding().target_index, index as i32);
    }
    ui.invoke_module_target(-1);
    ui.invoke_module_target(i32::MAX);
    ui.invoke_toggle_lab(row.page, false);
    reflect(
        next(
            &mut events,
            |e| matches!(e, Event::Snapshot(s) if !s.labs.is_enabled(id)),
        )
        .await,
    );
    assert_eq!(ui.get_active_page(), UiPage::Labs);
    assert!(!ui.get_navigation().iter().any(|item| item.page == row.page));
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    let saved = open(&fixture.paths);
    assert!(!saved.settings.labs().unwrap().is_enabled(id));
    assert_eq!(saved.binding(id).unwrap().target_language, "ru");
    saved.set_lab(id, true).unwrap();
    assert_eq!(
        open(&fixture.paths).binding(id).unwrap().target_language,
        "ru"
    );
}

#[tokio::test]
async fn a_failed_model_choice_cannot_dismiss_the_picker_or_resubmit_to_the_previous_service() {
    use super::{Fixture, next};
    use crate::{
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use std::sync::{Arc, Mutex};

    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    bridge.bind_pool(&ui);
    bridge.bind_translation_history(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    ui.invoke_navigate(UiPage::Io);
    ui.set_source_text("private draft".into());
    ui.invoke_open_pool(crate::PoolKind::Translation, true);
    std::fs::create_dir_all(fixture.paths.settings_dir.join("model-pool.json")).unwrap();
    ui.invoke_choose_model("bing-free".into());
    assert!(ui.get_pool_saving());
    ui.invoke_choose_model("volcengine-free".into());
    ui.invoke_pool_tab(crate::PoolKind::Ocr);
    ui.invoke_open_pool(crate::PoolKind::Ocr, false);
    ui.invoke_configure_model("openai-compatible".into());
    ui.invoke_import_local();
    ui.invoke_create_model();
    ui.invoke_close_pool();
    assert!(ui.get_pool_open() && ui.get_pool_saving());
    assert_eq!(ui.get_pool_kind(), crate::PoolKind::Translation);
    assert_eq!(ui.get_editor_mode(), crate::EditorMode::List);
    ui.invoke_io_translate();
    assert!(!ui.get_translation_busy());
    reflect(next(&mut events, |e| matches!(e, Event::ModelChosen(_, Err(_)))).await);
    assert!(ui.get_pool_open() && !ui.get_pool_saving());
    reflect(Event::SnapshotUnavailable);
    assert!(!ui.get_ready());
    ui.invoke_io_translate();
    assert!(!ui.get_translation_busy());
    assert_eq!(ui.get_source_text().as_str(), "private draft");
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event,
            Event::ModelChosen(..) | Event::Translation(..)
        ));
    }
    assert!(fixture.service.current_network().is_none());
}

#[test]
fn chinese_script_limitations_follow_the_selected_target_only() {
    use crate::view_model::language_note;
    for provider in ["deeplx", "yandex-free"] {
        for lang in &bs_core::TRANSLATION_LANGUAGES[1..] {
            for en in [false, true] {
                assert_eq!(
                    !language_note(Some(provider), "auto", lang, en).is_empty(),
                    lang.starts_with("zh-")
                );
            }
        }
    }
    assert!(language_note(Some("openai-compatible"), "auto", "zh-Hans", false).is_empty());
    for en in [false, true] {
        let note = |source, target| language_note(Some("youdao-free"), source, target, en);
        for target in ["en", "ja", "ko", "fr", "es", "ru"] {
            assert!(!note("auto", target).is_empty());
            assert!(note("zh-Hans", target).is_empty());
            assert!(note(target, "zh-Hans").is_empty());
            assert!(!note("de", target).is_empty());
        }
        assert!(!note("auto", "de").is_empty());
        assert!(!note("auto", "zh-Hant").is_empty());
        assert!(note("auto", "zh-Hans").is_empty());
    }
}

#[tokio::test]
async fn failed_language_change_and_swap_keep_completed_text_and_respect_new_edits() {
    use super::{Fixture, next};
    use crate::{
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use std::sync::{Arc, Mutex};

    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    bridge.bind_translation_history(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    ui.invoke_navigate(UiPage::Io);
    ui.set_source_text("hello".into());
    ui.invoke_source_edited("hello".into());
    let before = (ui.get_source_index(), ui.get_target_index());
    assert_eq!(before.0, 0);
    let ticket = state.lock().unwrap().translation_ticket;
    let mut completed = text_outcome();
    if before.1 == crate::view_model::target_index("en") {
        completed.entry.source_language = "fr".into();
    }
    completed.entry.target_language = crate::view_model::language(before.1 + 1).into();
    reflect(Event::Translation(ticket, Ok(completed)));
    let summary = ui.get_result_summary();
    assert!(!summary.is_empty());
    std::fs::create_dir_all(fixture.paths.settings_dir.join("model-pool.json")).unwrap();
    for step in 0..3 {
        if step == 0 {
            let new_target = (before.1 + 1) % 9;
            ui.set_target_index(new_target);
            ui.invoke_io_target(new_target);
        } else {
            ui.invoke_io_swap();
        }
        assert_ne!(before, (ui.get_source_index(), ui.get_target_index()));
        ui.invoke_io_translate();
        assert!(!ui.get_translation_busy());
        assert_eq!(ui.get_source_text(), "hello");
        assert_eq!(ui.get_translated_text(), "你好");
        if step == 2 {
            ui.set_source_text("new draft".into());
            ui.invoke_source_edited("new draft".into());
        }
        reflect(
            next(&mut events, |event| {
                matches!(
                    event,
                    Event::Io(crate::io_work::IoEvent::LanguagesSaved(..))
                )
            })
            .await,
        );
        reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
        reflect(next(&mut events, |e| matches!(e, Event::RestoreIoLanguages(..))).await);
        reflect(next(&mut events, |e| matches!(e, Event::Error(_))).await);
        assert_eq!(before, (ui.get_source_index(), ui.get_target_index()));
        assert!(ui.get_toast_warning());
        if step == 2 {
            assert_eq!(ui.get_source_text(), "new draft");
            assert!(ui.get_translated_text().is_empty() && state.lock().unwrap().result.is_none());
        } else {
            assert_eq!(ui.get_source_text(), "hello");
            assert_eq!(ui.get_translated_text(), "你好");
            assert_eq!(ui.get_result_summary(), summary);
            assert!(state.lock().unwrap().result.is_some());
        }
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn failed_feature_switch_preserves_pending_work_until_disable_is_confirmed() {
    use super::{Fixture, next};
    use crate::{
        IoFiles,
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use std::sync::{Arc, Mutex};

    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    let path = fixture.paths.settings_dir.join("labs.json");
    std::fs::create_dir_all(&path).unwrap();
    ui.set_source_text("input".into());
    ui.set_translation_busy(true);
    ui.global::<IoFiles>().set_image_busy(true);
    ui.invoke_toggle_lab(UiPage::Io, false);
    reflect(next(&mut events, |e| matches!(e, Event::Error(_))).await);
    assert!(ui.get_translation_busy() && ui.global::<IoFiles>().get_image_busy());
    std::fs::remove_dir(path).unwrap();
    ui.invoke_toggle_lab(UiPage::Io, false);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(s) if !s.labs.is_enabled(bs_core::ModuleId::IoTranslate))).await);
    assert!(!ui.get_translation_busy() && !ui.global::<IoFiles>().get_image_busy());
    assert_eq!(ui.get_source_text(), "input");
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
#[ignore = "local loopback and SQLite timing. Run this test by itself"]
async fn translation_delivery_timing() {
    use super::{Fixture, accept_request, configure_mock, next, reply};
    use crate::{
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use bs_platform::diagnostics;
    use std::{
        sync::{Arc, Mutex},
        time::Instant,
    };
    let _clock = TestClock::install();
    let fixture = Fixture::new(false);
    let session = diagnostics::start(&fixture.paths.data_root).unwrap();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &server);
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, controller) = fixture.start();
    let bridge = Bridge::new(&ui, bus.clone(), state.clone());
    bridge.bind(&ui);
    bridge.bind_translation_history(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    ui.invoke_navigate(UiPage::Io);
    show(&ui);
    ui.window().take_snapshot().unwrap();
    for i in 0..31 {
        ui.set_source_text("Open file".into());
        ui.invoke_source_edited("Open file".into());
        let start = Instant::now();
        ui.invoke_io_translate();
        let mut stream = accept_request(&server, "Open file").await;
        let arrived = start.elapsed().as_micros();
        reply(&mut stream, "打开文件").await;
        let returned = start.elapsed().as_micros();
        reflect(next(&mut events, |e| matches!(e, Event::Translation(_, _))).await);
        let ready = start.elapsed().as_micros();
        assert_eq!(ui.get_translated_text(), "打开文件");
        assert!(!ui.get_translation_busy());
        ui.window().take_snapshot().unwrap();
        let frame = start.elapsed().as_micros();
        eprintln!(
            "iteration={i} arrival_us={arrived} return_us={returned} ready_us={ready} frame_us={frame}"
        );
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    let query = bs_core::HistoryQuery {
        limit: 50,
        ..Default::default()
    };
    assert_eq!(fixture.service.search_history(&query).unwrap().len(), 31);
    drop(session);
    let path = diagnostics::log_path(&fixture.paths.data_root);
    if path.exists() {
        let log = std::fs::read_to_string(path).unwrap();
        for forbidden in [
            "Open file",
            "打开文件",
            "fake-credential-fixture",
            fixture.paths.data_root.to_str().unwrap(),
        ] {
            assert!(!log.contains(forbidden));
        }
        for line in log.lines().filter(|l| l.starts_with("timing ")) {
            eprintln!("{line}");
        }
    }
}

#[test]
fn rapid_ocr_pool_and_file_navigation() {
    use crate::{
        PoolKind,
        commands::Event,
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use bs_core::{ModelInstallState, catalog::RAPID_MULTILANG};
    use slint::Model;
    use std::sync::{Arc, Mutex};

    let clock = TestClock::install();
    let fixture = super::Fixture::new(false);
    let ui = MainWindow::new().unwrap();
    ui.set_cjk_font_family("Microsoft YaHei UI".into());
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, bus, state.clone());
    bridge.bind(&ui);
    bridge.bind_pool(&ui);
    let file = fixture.paths.data_root.join("registered.onnx");
    let register = |installed| {
        fixture
            .service
            .settings
            .update_pool(|pool| {
                let mut ext = pool.asset(RAPID_MULTILANG)?.clone();
                ext.local_file_path = Some(file.clone());
                ext.install_state = installed;
                pool.upsert_asset(ext)
            })
            .unwrap();
    };
    let row = |english| {
        let snapshot = fixture.service.snapshot().unwrap();
        let groups =
            crate::view_model::pool_groups(&snapshot, bs_core::ModelKind::Ocr, None, english);
        groups
            .row_data(0)
            .unwrap()
            .rows
            .iter()
            .find(|r| r.id == RAPID_MULTILANG)
            .unwrap()
    };
    for installed in [ModelInstallState::Imported, ModelInstallState::Ready] {
        register(installed);
        std::fs::write(&file, b"recognizer").unwrap();
        let present = row(true);
        assert_eq!(present.status, "Needs base package");
        assert!(present.needs_base);
        assert!(
            present.reason.contains("standalone") && present.downloadable && !present.selectable
        );
        assert_eq!(row(false).status, "需先安装基础包");
        std::fs::write(&file, []).unwrap();
        assert_eq!(row(true).status, "Not installed");
        std::fs::remove_file(&file).unwrap();
        let missing = row(false);
        assert_eq!(missing.status, "未安装");
        assert!(!missing.needs_base);
        assert!(missing.reason.is_empty() && missing.downloadable && !missing.selectable);
    }
    std::fs::write(&file, b"recognizer").unwrap();
    let snapshot = fixture.service.snapshot().unwrap();
    let path = r"C:\Users\21050\AppData\Local\BabelSnap\models\rapidocr\PP-OCRv6_rec_medium.onnx";
    on_event(
        &ui,
        &mut state.lock().unwrap(),
        Event::Snapshot(Box::new(snapshot)),
    );
    ui.invoke_open_pool(PoolKind::Ocr, false);
    show(&ui);
    let window = ui.window();
    let render = |name: &str, width, height| {
        window.set_size(LogicalSize::new(width, height));
        clock.advance(300);
        let frame = window.take_snapshot().unwrap();
        assert_eq!(
            (frame.width(), frame.height()),
            (width as u32, height as u32)
        );
        if let Some(dir) = std::env::var_os("BS_OCR_PREVIEW_DIR") {
            let png = bs_docs::InPlaceImageRenderer::encode_rgba(
                frame.width(),
                frame.height(),
                frame.as_bytes().to_vec(),
            )
            .unwrap();
            std::fs::write(std::path::PathBuf::from(dir).join(name), png).unwrap();
        }
    };
    render("ocr-pool-zh.png", 1040., 700.);
    for (y, expected) in [
        (197., bs_core::catalog::RAPID_DEFAULT),
        (300., bs_core::catalog::RAPID_V6_MEDIUM),
        (403., bs_core::catalog::RAPID_V5_SERVER),
        (589., RAPID_MULTILANG),
    ] {
        click(window, 950., y);
        assert!(
            matches!(commands.try_recv(), Ok(crate::commands::Command::Download(id, false)) if id == expected)
        );
    }
    ui.invoke_close_pool();
    ui.set_active_page(UiPage::Capture);
    ui.invoke_open_pool(PoolKind::Ocr, true);
    assert!(ui.get_pool_can_bind());
    for (width, name) in [
        (1040., "ocr-file-editor-zh.png"),
        (840., "ocr-file-editor-narrow-zh.png"),
    ] {
        ui.invoke_model_files(RAPID_MULTILANG.into());
        let mut editor = ui.get_editor_state();
        assert_eq!(editor.local_file, file.to_str().unwrap());
        // Keep the rendered path deterministic without accessing the user profile.
        editor.local_file = path.into();
        ui.set_editor_state(editor);
        render(name, width, 700.);
        click(window, width - 148., 38.);
        assert_eq!(ui.get_editor_mode(), crate::EditorMode::List);
        assert!(ui.get_pool_open());
        ui.invoke_model_files(RAPID_MULTILANG.into());
        let mut editor = ui.get_editor_state();
        editor.local_file = path.repeat(3).into();
        ui.set_editor_state(editor);
        clock.advance(300);
        window.take_snapshot().unwrap();
        click(window, width - 60., 38.);
        assert!(!ui.get_pool_open());
        ui.invoke_open_pool(PoolKind::Ocr, true);
    }
    // An invalid registration must stay disabled even if every base file exists.
    let directory = fixture
        .paths
        .models_dir
        .join(bs_core::catalog::RAPID_DIRECTORY);
    std::fs::create_dir_all(&directory).unwrap();
    for entry in bs_core::catalog::RAPID_BASE_FILES {
        std::fs::File::create(directory.join(entry.file_name))
            .unwrap()
            .set_len(entry.size)
            .unwrap();
    }
    assert!(row(false).ready);
    register(ModelInstallState::Error);
    let rejected = row(false);
    assert!(!rejected.ready && !rejected.selectable && !rejected.testable);
    assert_eq!(rejected.status, "安装失败");
}

#[test]
fn cloud_editor_and_local_catalog_render_in_the_model_pool() {
    use crate::{
        PoolKind,
        commands::Event,
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use slint::Model;
    use std::sync::{Arc, Mutex};

    let clock = TestClock::install();
    let fixture = super::Fixture::new(false);
    let ui = MainWindow::new().unwrap();
    ui.set_cjk_font_family("Microsoft YaHei UI".into());
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, bus, state.clone());
    bridge.bind(&ui);
    bridge.bind_pool(&ui);
    on_event(
        &ui,
        &mut state.lock().unwrap(),
        Event::Snapshot(Box::new(fixture.service.snapshot().unwrap())),
    );
    ui.invoke_open_pool(PoolKind::Translation, false);
    show(&ui);
    let window = ui.window();
    let render = |name: &str| {
        clock.advance(300);
        let frame = window.take_snapshot().unwrap();
        if let Some(dir) = std::env::var_os("BS_MODEL_PREVIEW_DIR") {
            let png = bs_docs::InPlaceImageRenderer::encode_rgba(
                frame.width(),
                frame.height(),
                frame.as_bytes().to_vec(),
            )
            .unwrap();
            std::fs::write(std::path::PathBuf::from(dir).join(name), png).unwrap();
        }
    };
    let local = ui.get_pool_groups().row_data(1).unwrap();
    assert_eq!(local.rows.iter().filter(|r| r.downloadable).count(), 12);
    for row in local
        .rows
        .iter()
        .filter(|row| bs_core::catalog::vision_package(&row.id).is_some())
    {
        assert!(row.downloadable && !row.ready);
        ui.invoke_model_files(row.id.clone());
        let editor = ui.get_editor_state();
        assert!(editor.package && !editor.installed && !editor.mirror);
        render("model-editor-vision-zh.png");
        click(window, 991., 38.);
        assert_eq!(ui.get_editor_mode(), crate::EditorMode::List);
    }
    let english = crate::view_model::pool_groups(
        &fixture.service.snapshot().unwrap(),
        bs_core::ModelKind::Translation,
        None,
        true,
    );
    let large: Vec<_> = english
        .row_data(1)
        .unwrap()
        .rows
        .iter()
        .filter(|r| r.description.contains("GB RAM"))
        .collect();
    assert_eq!(large.len(), 4);
    assert!(
        large
            .iter()
            .all(|row| row.name.is_ascii() && row.badge.is_ascii())
    );
    window.set_size(LogicalSize::new(1040., 1040.));
    window.take_snapshot().unwrap();
    window.dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(550., 540.),
        delta_x: 0.,
        delta_y: -773.,
    });
    render("model-pool-local-zh.png");
    click(window, 950., 625.);
    assert!(
        matches!(commands.try_recv(), Ok(crate::commands::Command::Download(id, false)) if id == "local-hymt-7b")
    );
    ui.invoke_create_model();
    window.set_size(LogicalSize::new(1040., 700.));
    clock.advance(200);
    window.take_snapshot().unwrap();
    click(window, 360., 184.); // DeepSeek
    clock.advance(100);
    assert_eq!(ui.get_editor_state().name, "DeepSeek");
    assert_eq!(ui.get_editor_state().remote, "deepseek-flash");
    assert!(ui.get_editor_state().id.is_empty());
    render("model-editor-cloud-zh.png");
    click(window, 330., 554.); // Testing an unsaved card must not dispatch.
    assert!(commands.try_recv().is_err());
    click(window, 370., 364.);
    window.dispatch_event(WindowEvent::KeyPressed {
        text: super::KEY.into(),
    });
    window.dispatch_event(WindowEvent::KeyReleased {
        text: super::KEY.into(),
    });
    let masked = window.take_snapshot().unwrap();
    click(window, 952., 364.);
    let visible = window.take_snapshot().unwrap();
    // Compare only text pixels, excluding the focus ring and toggle caption.
    let field = |frame: &SharedPixelBuffer<Rgba8Pixel>| {
        frame
            .as_slice()
            .chunks_exact(frame.width() as usize)
            .skip(352)
            .take(23)
            .flat_map(|row| row[260..530].iter().copied())
            .collect::<Vec<_>>()
    };
    assert!(field(&masked) != field(&visible));
    click(window, 952., 364.);
    click(window, 410., 466.); // deepseek-v4-pro
    click(window, 940., 430.); // Fetch models
    let crate::commands::Command::Fetch(ticket, draft) = commands.try_recv().unwrap() else {
        panic!("expected model discovery");
    };
    assert_eq!(draft.model_or_region, "deepseek-v4-pro");
    assert_eq!(draft.endpoint, "https://api.deepseek.com/v1");
    on_event(
        &ui,
        &mut state.lock().unwrap(),
        Event::Models(
            ticket,
            Ok(bs_providers::RemoteModelsResult {
                ok: true,
                models: vec!["fetched-model".into()],
                endpoint: None,
                error: None,
            }),
        ),
    );
    clock.advance(200);
    window.take_snapshot().unwrap();
    assert_eq!(ui.get_found_models().row_count(), 1);
    // In-page feedback and the fetched picker shift the controls down.
    click(window, 400., 540.);
    key(window, Key::Home);
    key(window, Key::Return);
    clock.advance(100);
    window.take_snapshot().unwrap();
    click(window, 270., 640.);
    let crate::commands::Command::SaveModel(chosen) = commands.try_recv().unwrap() else {
        panic!("expected save");
    };
    assert_eq!(chosen.model_or_region, "fetched-model");
    assert!(chosen.id.is_empty());
    assert!(chosen.first.as_str() == super::KEY);
    fixture.service.save_model(chosen).unwrap();
    on_event(&ui, &mut state.lock().unwrap(), Event::ModelSaved);
    assert_eq!(ui.get_editor_mode(), crate::EditorMode::List);
    clock.advance(100);
    window.take_snapshot().unwrap();

    // A new vendor must not inherit another instance's typed key or replace a custom name.
    ui.invoke_create_model();
    clock.advance(100);
    window.take_snapshot().unwrap();
    click(window, 690., 122.);
    control_keys(window, &["a"]);
    window.dispatch_event(WindowEvent::KeyPressed {
        text: "Personal".into(),
    });
    window.dispatch_event(WindowEvent::KeyReleased {
        text: "Personal".into(),
    });
    click(window, 370., 364.);
    window.dispatch_event(WindowEvent::KeyPressed {
        text: super::KEY.into(),
    });
    window.dispatch_event(WindowEvent::KeyReleased {
        text: super::KEY.into(),
    });
    click(window, 950., 364.);
    click(window, 510., 216.); // Claude switches protocols.
    clock.advance(100);
    window.take_snapshot().unwrap();
    click(window, 940., 430.);
    let crate::commands::Command::Fetch(_, switched) = commands.try_recv().unwrap() else {
        panic!("expected Claude model discovery");
    };
    assert_eq!(switched.provider, "anthropic");
    assert_eq!(switched.name, "Personal");
    assert!(switched.first.is_empty() && switched.second.is_empty());
    ui.global::<crate::I18n>().set_english(true);
    ui.invoke_change_provider("openai-compatible".into());
    let silicon = ui
        .get_preset_groups()
        .row_data(0)
        .unwrap()
        .items
        .row_data(4)
        .unwrap();
    assert_eq!(silicon.label, "SiliconFlow");
    ui.invoke_apply_preset(silicon);
    window.set_size(LogicalSize::new(820., 560.));
    clock.advance(200);
    let narrow = window.take_snapshot().unwrap();
    assert_eq!((narrow.width(), narrow.height()), (820, 560));

    window.set_size(LogicalSize::new(1040., 700.));
    ui.invoke_pool_tab(PoolKind::Ocr);
    ui.invoke_create_model();
    ui.invoke_change_provider("cloud-vision-ocr".into());
    clock.advance(200);
    window.take_snapshot().unwrap();
    for (x, y, label, remote) in [
        (270., 184., "Qwen VL", "qwen-vl-plus"),
        (475., 184., "GPT-4o Vision", "gpt-4o"),
        (310., 216., "GPT-4o-mini Vision", "gpt-4o-mini"),
    ] {
        click(window, x, y);
        clock.advance(150);
        window.take_snapshot().unwrap();
        let editor = ui.get_editor_state();
        assert_eq!(editor.name, label);
        assert_eq!(editor.remote, remote);
        assert_eq!(
            crate::model_view::preview(&editor, &editor.endpoint, &editor.remote, true).label,
            label
        );
    }
}

#[test]
fn cloud_instances_keep_separate_credentials_and_normalize_before_binding() {
    use super::{Fixture, draft, open};
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let entries = [
        ("openai-compatible", "https://api.openai.com/v1", "OpenAI"),
        (
            "openai-compatible",
            "https://api.deepseek.com/v1/chat/completions/",
            "DeepSeek",
        ),
        (
            "openai-compatible",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "Gemini",
        ),
        (
            "anthropic",
            "https://api.anthropic.com/v1/messages",
            "Claude",
        ),
        ("deepl", "https://api-free.deepl.com", "DeepL API"),
        (
            "anthropic",
            "https://relay.example/messages",
            "Versionless Claude",
        ),
        (
            "openai-compatible",
            "https://relay.example/chat/completions",
            "Versionless Chat",
        ),
    ];
    for (index, (provider, raw, name)) in entries.iter().enumerate() {
        let mut new = draft("", provider, raw, &format!("fixture-{index}"));
        new.name = if *provider == "deepl" {
            String::new()
        } else {
            (*name).into()
        };
        service.save_model(new).unwrap();
    }
    let restored = open(&fixture.paths);
    let snapshot = restored.snapshot().unwrap();
    let custom: Vec<_> = snapshot
        .pool
        .assets()
        .iter()
        .filter(|a| !a.is_built_in)
        .collect();
    assert_eq!(custom.len(), entries.len());
    for (index, asset) in custom.iter().enumerate() {
        assert_eq!(asset.name, entries[index].2);
        assert!(
            restored.secrets.resolve_for(asset).unwrap()["apiKey"] == format!("fixture-{index}")
        );
        assert!(!snapshot.configured.contains(&asset.provider_key));
    }
    assert_eq!(
        custom[1].endpoint.as_deref(),
        Some("https://api.deepseek.com/v1")
    );
    assert_eq!(
        custom[3].endpoint.as_deref(),
        Some("https://api.anthropic.com/v1")
    );
    for index in [5, 6] {
        let asset = custom[index];
        let editor = crate::model_view::editor(&asset.provider_key, Some(asset), true, false);
        let url = entries[index].1;
        assert_eq!(editor.endpoint, url);
        let preview = crate::model_view::preview(&editor, url, &editor.remote, false);
        assert_eq!(preview.request_url, url);
        assert!(preview.retain_secret);
        restored
            .save_model(draft(&asset.id, &asset.provider_key, url, ""))
            .unwrap();
        assert!(
            restored
                .save_model(draft(
                    &asset.id,
                    &asset.provider_key,
                    "https://relay.example",
                    ""
                ))
                .is_err()
        );
    }
    let mut edit = draft(
        &custom[1].id,
        "openai-compatible",
        "https://api.deepseek.com/",
        "",
    );
    edit.name = "Renamed".into();
    restored.save_model(edit).unwrap();
    assert!(
        restored
            .save_model(draft(
                &custom[1].id,
                "openai-compatible",
                "https://api.openai.com/v1",
                ""
            ))
            .is_err()
    );
    let after = restored.snapshot().unwrap();
    let renamed = after.pool.asset(&custom[1].id).unwrap();
    assert_eq!(renamed.name, "Renamed");
    assert!(restored.secrets.resolve_for(renamed).unwrap()["apiKey"] == "fixture-1");
    assert!(
        !std::fs::read_to_string(fixture.paths.settings_dir.join("model-pool.json"))
            .unwrap()
            .contains("fixture-")
    );
}

#[test]
fn selecting_another_model_clears_the_test_banner_but_keeps_the_fetched_picker() {
    use super::{Fixture, KEY, draft};
    use crate::{
        PoolKind,
        commands::{Command, Event},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use slint::Model;
    use std::sync::{Arc, Mutex};

    let clock = TestClock::install();
    let fixture = Fixture::new(false);
    let mut saved = draft(
        "openai-compatible",
        "openai-compatible",
        "https://api.deepseek.com/v1",
        KEY,
    );
    saved.model_or_region = "deepseek-flash".into();
    fixture.service.save_model(saved).unwrap();
    let ui = MainWindow::new().unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, bus, state.clone());
    bridge.bind(&ui);
    bridge.bind_pool(&ui);
    let reflect = |event| on_event(&ui, &mut state.lock().unwrap(), event);
    reflect(Event::Snapshot(Box::new(
        fixture.service.snapshot().unwrap(),
    )));
    ui.invoke_open_pool(PoolKind::Translation, false);
    show(&ui);
    let window = ui.window();
    let frame = || {
        clock.advance(200);
        window.take_snapshot().unwrap()
    };
    for use_picker in [true, false] {
        ui.invoke_configure_model("openai-compatible".into());
        frame();
        ui.invoke_fetch_models(crate::EditValues {
            id: "openai-compatible".into(),
            provider: "openai-compatible".into(),
            endpoint: "https://api.deepseek.com/v1".into(),
            ..Default::default()
        });
        let Command::Fetch(ticket, _) = commands.try_recv().unwrap() else {
            panic!("expected fetch")
        };
        reflect(Event::Models(
            ticket,
            Ok(bs_providers::RemoteModelsResult {
                ok: true,
                models: vec!["another-model".into()],
                endpoint: None,
                error: None,
            }),
        ));
        frame();
        ui.invoke_test_model("openai-compatible".into());
        let Command::Test(ticket, _) = commands.try_recv().unwrap() else {
            panic!("expected test")
        };
        reflect(Event::Test(
            ticket,
            Ok(bs_providers::ModelTestResult {
                ok: true,
                latency_ms: 23,
                sample_output: None,
                error_message: None,
            }),
        ));
        assert!(ui.get_pool_feedback().contains("23 ms"));
        let tested = frame();
        let tint = [235, 238, 230];
        assert!(pixels(&tested, tint, 450..900, 68..105) > 5000);
        let chip_y = (200..510)
            .find(|y| pixels(&tested, tint, 253..333, *y..*y + 1) > 55)
            .unwrap() as f32
            + 10.;
        if use_picker {
            click(window, 400., chip_y + 36.);
            key(window, Key::Home);
            key(window, Key::Return);
        } else {
            click(window, 400., chip_y);
        }
        let changed = frame();
        assert_eq!(pixels(&changed, tint, 450..900, 68..105), 0);
        assert_eq!(ui.get_found_models().row_count(), 1);
        ui.invoke_pool_back();
        frame();
    }
}

#[test]
fn deepl_default_and_trailing_slash_retain_only_the_free_binding() {
    use super::{Fixture, KEY, draft};
    let f = Fixture::new(false);
    for (url, key) in [
        ("https://api-free.deepl.com", KEY),
        ("", ""),
        ("https://api-free.deepl.com/", ""),
    ] {
        f.service
            .save_model(draft("deepl", "deepl", url, key))
            .unwrap();
    }
    assert!(
        f.service
            .save_model(draft("deepl", "deepl", "https://api.deepl.com", ""))
            .is_err()
    );
    let pool = f.service.settings.pool().unwrap();
    let asset = pool.asset("deepl").unwrap();
    assert_eq!(
        asset.endpoint.as_deref(),
        Some("https://api-free.deepl.com")
    );
    assert!(f.service.secrets.resolve_for(asset).unwrap()["apiKey"] == KEY);
}
