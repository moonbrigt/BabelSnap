use std::{cell::RefCell, rc::Rc};

use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Window,
    platform::{
        self, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::MinimalSoftwareWindow,
    },
};

struct PreviewPlatform;

impl Platform for PreviewPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(Default::default()))
    }

    fn clipboard_text(&self, _: platform::Clipboard) -> Option<String> {
        // Keep keyboard paste tests independent of the system clipboard.
        Some("截图".to_owned())
    }
}

fn show() -> super::ControlsWindow {
    platform::set_platform(Box::new(PreviewPlatform)).unwrap();
    let ui = super::preview().unwrap();
    ui.show().unwrap();
    ui.window().set_size(LogicalSize::new(788., 516.));
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui.window().take_snapshot().unwrap();
    ui
}

fn pointer(window: &Window, start: f32, end: f32, y: f32) {
    let position = LogicalPosition::new(start, y);
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    let position = LogicalPosition::new(end, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn key(window: &Window, text: impl Into<slint::SharedString>) {
    let text = text.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn workbench_ctrl_enter_is_opt_in() {
    slint::slint! {
        #[edition = "1.19"]
        import { WorkbenchText } from "ui/theme.slint";
        export component EditorSample inherits Window {
            out property <string> text: editor.text;
            out property <int> submissions;
            editor := WorkbenchText {
                submit => { root.submissions += 1; }
            }
        }
    }
    platform::set_platform(Box::new(PreviewPlatform)).unwrap();
    let ui = EditorSample::new().unwrap();
    ui.show().unwrap();
    let window = ui.window();
    window.set_size(LogicalSize::new(320., 180.));
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    window.take_snapshot().unwrap();
    pointer(window, 24., 24., 20.);
    key(window, "draft");
    assert_eq!(ui.get_text(), "draft");
    window.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    key(window, Key::Return);
    window.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    assert_eq!(ui.get_submissions(), 0);
    key(window, Key::Return);
    assert!(ui.get_text().ends_with('\n'));
}

#[test]
fn switch_drag_and_disabled_actions() {
    let ui = show();
    let window = ui.window();
    let copied = Rc::new(RefCell::new(Vec::new()));
    let sink = copied.clone();
    ui.on_copy(move |text| {
        sink.borrow_mut().push(text.to_string());
        true
    });
    pointer(window, 742., 722., 50.);
    assert!(!ui.get_active());
    pointer(window, 694., 694., 430.);
    assert!(copied.borrow().is_empty());
    pointer(window, 723., 745., 50.);
    assert!(ui.get_active());
    pointer(window, 694., 694., 430.);
    assert_eq!(&*copied.borrow(), &["沿着小路走到灯塔。"]);
    assert!(ui.get_copied());
    pointer(window, 694., 694., 430.);
    assert_eq!(copied.borrow().len(), 2);
    assert!(ui.get_copied());
    pointer(window, 575., 575., 430.);
    assert!(!ui.get_copied());
    assert_eq!(ui.get_result(), "出发前先查看潮汐。");
    ui.on_copy(|_| false);
    pointer(window, 694., 694., 430.);
    assert!(ui.get_copy_error());
    assert!(!ui.get_copied());
    ui.on_copy(|_| true);
    pointer(window, 694., 694., 430.);
    assert!(ui.get_copied());
    assert!(!ui.get_copy_error());
}

#[test]
fn english_copy_reports_failure_then_confirms_and_resets_for_a_new_sample() {
    let ui = show();
    ui.global::<super::I18n>().set_english(true);
    let window = ui.window();
    window.take_snapshot().unwrap();
    assert_eq!(ui.get_feature(), "Selection translation");
    assert_eq!(ui.get_copy_label(), "Copy translation");
    ui.on_copy(|_| false);
    pointer(window, 694., 694., 430.);
    assert!(ui.get_copy_error());
    assert!(!ui.get_copied());
    assert_eq!(ui.get_copy_label(), "Copy translation");
    ui.on_copy(|_| true);
    key(window, Key::Return);
    assert!(ui.get_copied());
    assert!(!ui.get_copy_error());
    assert_eq!(ui.get_copy_label(), "Copied");
    pointer(window, 553., 553., 430.);
    assert_eq!(ui.get_result(), "出发前先查看潮汐。");
    assert!(!ui.get_copied());
    assert_eq!(ui.get_copy_label(), "Copy translation");
}

#[test]
fn search_and_per_feature_language() {
    let ui = show();
    let window = ui.window();
    pointer(window, 734., 734., 50.);
    assert!(!ui.get_active());
    key(window, Key::Space);
    assert!(ui.get_active());
    key(window, Key::Tab);
    key(window, Key::Return);
    key(window, Key::DownArrow);
    key(window, Key::Return);
    assert_eq!(ui.get_result(), "小道を進んで灯台へ。");
    pointer(window, 66., 66., 89.);
    key(window, "截图");
    assert_eq!(ui.get_query(), "截图");
    key(window, Key::Return);
    assert_eq!(ui.get_feature(), "截图翻译");
    assert_eq!(ui.get_result(), "沿着小路走到灯塔。");
    key(window, Key::Escape);
    assert!(ui.get_query().is_empty());
    window.take_snapshot().unwrap();
    pointer(window, 92., 92., 213.);
    assert_eq!(ui.get_feature(), "划词翻译");
    assert_eq!(ui.get_result(), "小道を進んで灯台へ。");
}

#[test]
fn search_keyboard_paste_and_undo_preserve_the_current_feature() {
    let ui = show();
    let window = ui.window();
    pointer(window, 32., 32., 89.);
    window.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    key(window, "v");
    assert_eq!(ui.get_query(), "截图");
    assert_eq!(ui.get_feature(), "划词翻译");
    key(window, "z");
    assert!(ui.get_query().is_empty());
    key(window, "v");
    window.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    key(window, Key::Return);
    assert_eq!(ui.get_feature(), "截图翻译");
}

#[test]
fn empty_search_can_be_cleared_and_filtered_rows_can_be_clicked() {
    let ui = show();
    let window = ui.window();
    pointer(window, 32., 32., 90.);
    key(window, "找不到");
    assert_eq!(ui.get_query(), "找不到");
    key(window, Key::Return);
    assert_eq!(ui.get_feature(), "划词翻译");
    window.take_snapshot().unwrap();
    pointer(window, 173., 173., 89.);
    assert!(ui.get_query().is_empty());
    key(window, "截图");
    window.take_snapshot().unwrap();
    pointer(window, 80., 80., 180.);
    assert_eq!(ui.get_feature(), "截图翻译");
}

#[test]
fn dragging_back_and_repeated_keys_do_not_toggle_or_submit_twice() {
    let ui = show();
    let window = ui.window();
    let position = LogicalPosition::new(742., 50.);
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(723., 50.),
    });
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    assert!(ui.get_active());
    window.dispatch_event(WindowEvent::KeyPressRepeated {
        text: Key::Space.into(),
    });
    assert!(ui.get_active());

    let calls = Rc::new(RefCell::new(0));
    let count = calls.clone();
    ui.on_copy(move |_| {
        *count.borrow_mut() += 1;
        true
    });
    pointer(window, 694., 694., 430.);
    window.dispatch_event(WindowEvent::KeyPressRepeated {
        text: Key::Return.into(),
    });
    assert_eq!(*calls.borrow(), 1);
}

#[test]
fn picker_escape_discards_a_draft_then_enter_commits_it() {
    let ui = show();
    let window = ui.window();
    let original = ui.get_result();
    pointer(window, 727., 727., 165.);
    key(window, Key::DownArrow);
    assert_eq!(ui.get_result(), original);
    key(window, Key::Escape);
    assert_eq!(ui.get_result(), original);
    key(window, Key::Return);
    key(window, Key::End);
    key(window, Key::Return);
    assert_eq!(ui.get_result(), "Suivez le sentier jusqu’au phare.");
}

#[test]
fn preview_sizes() {
    let ui = show();
    for (width, height) in [(788, 516), (644, 462)] {
        ui.window()
            .set_size(LogicalSize::new(width as f32, height as f32));
        let frame = ui.window().take_snapshot().unwrap();
        assert_eq!((frame.width(), frame.height()), (width, height));
        if let Some(dir) = std::env::var_os("BS_CONTROLS_PREVIEW_DIR") {
            let png = bs_docs::InPlaceImageRenderer::encode_rgba(
                width,
                height,
                frame.as_bytes().to_vec(),
            )
            .unwrap();
            std::fs::write(
                std::path::PathBuf::from(dir).join(format!("controls-{width}.png")),
                png,
            )
            .unwrap();
        }
    }
}
