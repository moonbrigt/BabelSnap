use super::*;
use bs_capture::overlay_ui::COMMANDS;

fn save_frame(window: &Window, name: &str) {
    let frame = window.take_snapshot().unwrap();
    if let Some(dir) = std::env::var_os("BABELSNAP_SHORTCUT_REVIEW_DIR") {
        let path = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&path).unwrap();
        bs_capture::TallPngEncoder::encode(
            std::fs::File::create(path.join(format!("capture-{name}.png"))).unwrap(),
            frame.width(),
            frame.height(),
            |rows| rows.write_band(frame.as_bytes()),
        )
        .unwrap();
    }
}

#[test]
fn expand_record_cancel_clear_reset_and_inspect_without_writing() {
    let clock = TestClock::install();
    let ui = MainWindow::new().unwrap();
    ui.set_ready(true);
    ui.set_active_page(UiPage::Capture);
    ui.set_capture_hotkey("Ctrl+Alt+A".into());
    ui.set_capture_registered(true);
    ui.set_overlay_shortcuts(crate::shortcuts::Bindings::default().rows(false));
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    ui.on_record_overlay(move |i, key| {
        sink.borrow_mut().push((
            COMMANDS[i as usize].id,
            crate::hotkey_recorder::shortcut(&key).unwrap(),
        ));
    });
    let states = Rc::new(RefCell::new(Vec::new()));
    let sink = states.clone();
    ui.on_shortcut_recording(move |active| sink.borrow_mut().push(active));
    let resets = Rc::new(Cell::new(0));
    let sink = resets.clone();
    ui.on_reset_overlay(move || sink.set(sink.get() + 1));
    show(&ui);
    clock.advance(50);
    let window = ui.window();
    save_frame(window, "collapsed");
    click(window, 975., 184.);
    clock.advance(20);
    save_frame(window, "output");
    let record = || {
        click(window, 935., 275.);
        clock.advance(10);
        assert_eq!(ui.get_overlay_recording(), 0);
    };
    record();
    key(window, Key::Escape);
    clock.advance(10);
    assert!(events.borrow().is_empty());
    assert_eq!(ui.get_overlay_recording(), -1);
    record();
    control_keys(window, &["k"]);
    clock.advance(10);
    assert_eq!(
        events.borrow_mut().pop(),
        Some(("translate", "Ctrl+K".into()))
    );
    record();
    key(window, Key::Delete);
    clock.advance(10);
    assert_eq!(
        events.borrow_mut().pop(),
        Some(("translate", String::new()))
    );
    assert_eq!(&*states.borrow(), &[true, false, true, false, true, false]);
    click(window, 950., 232.);
    assert_eq!(resets.get(), 1);
    ui.set_overlay_warning_index(0);
    ui.set_overlay_warning("快捷键与「钉图」冲突".into());
    clock.advance(10);
    save_frame(window, "conflict");
    ui.set_inspecting_disabled(true);
    clock.advance(10);
    click(window, 935., 275.);
    click(window, 950., 232.);
    assert_eq!(ui.get_overlay_recording(), -1);
    assert_eq!(resets.get(), 1);
    ui.set_overlay_warning("".into());
    ui.global::<crate::I18n>().set_english(true);
    ui.set_overlay_shortcuts(crate::shortcuts::Bindings::default().rows(true));
    window.set_size(LogicalSize::new(820., 560.));
    clock.advance(10);
    save_frame(window, "english-disabled");
}
