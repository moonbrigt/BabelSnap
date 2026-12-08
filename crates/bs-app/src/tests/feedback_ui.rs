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

use crate::{MainWindow, OcrResultWindow, OcrRow, UiPage};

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
