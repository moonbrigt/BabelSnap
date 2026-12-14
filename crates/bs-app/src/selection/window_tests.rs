use super::*;
use slint::{
    BackendSelector, Timer,
    winit_030::winit::{event_loop::EventLoop, platform::windows::EventLoopBuilderExtWindows},
};
use std::{cell::Cell, rc::Rc, time::Duration};

#[test]
fn hover_mouseactivate_delivers_the_click_without_activation() {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            windows_sys::core::w!("STATIC"),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    let configured = configure_noactivate_hwnd(hwnd);
    let click = |message| unsafe {
        SendMessageW(
            hwnd,
            WM_MOUSEACTIVATE,
            0,
            ((message as isize) << 16) | HTCLIENT as isize,
        )
    };
    assert_eq!(click(WM_LBUTTONDOWN), MA_NOACTIVATE as isize);
    assert!(set_click_activation(hwnd, true));
    assert_eq!(click(WM_LBUTTONDOWN), MA_ACTIVATE as isize);
    assert_eq!(click(WM_MOUSEMOVE), MA_NOACTIVATE as isize);
    assert!(set_click_activation(hwnd, false));
    assert_eq!(click(WM_LBUTTONDOWN), MA_NOACTIVATE as isize);
    let (style, result) = unsafe {
        SetWindowLongW(hwnd, GWL_EXSTYLE, WS_EX_APPWINDOW as i32);
        (
            GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
            SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0),
        )
    };
    unsafe { DestroyWindow(hwnd) };
    assert!(configured);
    assert_eq!(style & NONACTIVATING_EX_STYLE, NONACTIVATING_EX_STYLE);
    assert_eq!(style & WS_EX_APPWINDOW, 0);
    assert_eq!(result, MA_NOACTIVATE as isize);
}

#[test]
#[ignore = "opens native Slint windows on the existing Windows desktop"]
fn native_popup_dismisses_without_a_drag_listener_and_unhooks_when_pinned_or_hidden() {
    use crate::selection::popup_dismiss::test_events;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(window_attributes)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let ui = MainWindow::new().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut windows = Floating::new(tx);
    let passed = Rc::new(Cell::new(false));
    let check = passed.clone();
    Timer::single_shot(Duration::ZERO, move || {
        let anchor = IntPoint::new(32, 32);
        let foreground = unsafe { GetForegroundWindow() };
        windows.display(&ui, Display::Hover(1, anchor));
        Timer::single_shot(Duration::from_millis(150), move || {
            let Some(hover) = windows
                .hover
                .as_ref()
                .map(|w| &w.component)
                .filter(|w| w.window().is_visible())
            else {
                eprintln!("hover was not visible after native window setup");
                let _ = slint::quit_event_loop();
                return;
            };
            let hover_hwnd = noactivate_hwnd(hover.window());
            let foreground_kept = foreground == unsafe { GetForegroundWindow() };
            let hover_window = hover.window();
            let pos = hover_window.position();
            let size = hover_window.size();
            let click_inside = contains(hover_window, IntPoint::new(pos.x, pos.y))
                && !contains(
                    hover_window,
                    IntPoint::new(pos.x + size.width as i32, pos.y),
                );
            hover.invoke_translate();
            let clicked = matches!(rx.try_recv(), Ok(Command::Selection(Operation::Hover(1))));
            windows.display(&ui, Display::Hover(3, anchor));
            let hover_reused = hover_hwnd.is_some()
                && windows
                    .hover
                    .as_ref()
                    .and_then(|w| noactivate_hwnd(w.component.window()))
                    == hover_hwnd;
            windows.display(
                &ui,
                Display::Busy(2, anchor, "fixture".into(), "en".into(), Default::default()),
            );
            Timer::single_shot(Duration::from_millis(150), move || {
                let popup = windows.popup.as_ref().unwrap().component.clone_strong();
                let popup_hwnd = noactivate_hwnd(popup.window());
                let busy_without_activation = popup.get_busy()
                    && popup.window().is_visible()
                    && popup_hwnd.is_some()
                    && test_events::active()
                    && foreground == unsafe { GetForegroundWindow() };
                popup.set_pinned(true);
                popup.invoke_pin_changed();
                let outside = IntPoint::new(32000, 32000);
                test_events::click(outside.x, outside.y);
                test_events::switch_to(hover_hwnd.unwrap() as _);
                let pinned = popup.window().is_visible() && !test_events::active();
                popup
                    .window()
                    .set_position(PhysicalPosition::new(outside.x, outside.y));
                Timer::single_shot(Duration::from_millis(1500), move || {
                    let w = popup.window();
                    let p = w.position();
                    let size = w.size();
                    let work = bs_platform::popup_work_area(IntPoint::new(p.x, p.y));
                    let recovered = work.is_some_and(|area| {
                        area.contains(IntPoint::new(p.x, p.y))
                            && i64::from(p.x) + i64::from(size.width) <= i64::from(area.right())
                            && i64::from(p.y) + i64::from(size.height) <= i64::from(area.bottom())
                    });
                    popup.set_pinned(false);
                    popup.invoke_pin_changed();
                    test_events::click(p.x + 10, p.y + 10);
                    Timer::single_shot(Duration::from_millis(30), move || {
                        let inside_kept = popup.window().is_visible() && test_events::active();
                        test_events::click(outside.x, outside.y);
                        Timer::single_shot(Duration::from_millis(30), move || {
                            let clicked_outside = !popup.window().is_visible()
                                && !test_events::active()
                                && matches!(
                                    rx.try_recv(),
                                    Ok(Command::Selection(Operation::Dismiss(2)))
                                );
                            windows.display(&ui, Display::Close);
                            windows.display(
                                &ui,
                                Display::Busy(
                                    4,
                                    anchor,
                                    "another fixture".into(),
                                    "en".into(),
                                    Default::default(),
                                ),
                            );
                            let popup_reused = noactivate_hwnd(popup.window()) == popup_hwnd
                                && popup.window().is_visible()
                                && popup.get_source() == "another fixture"
                                && test_events::active();
                            test_events::switch_to(hover_hwnd.unwrap() as _);
                            Timer::single_shot(Duration::from_millis(30), move || {
                                let switched = !popup.window().is_visible()
                                    && !test_events::active()
                                    && matches!(
                                        rx.try_recv(),
                                        Ok(Command::Selection(Operation::Dismiss(4)))
                                    );
                                windows.display(
                                    &ui,
                                    Display::Busy(
                                        5,
                                        anchor,
                                        "last fixture".into(),
                                        "en".into(),
                                        Default::default(),
                                    ),
                                );
                                let armed = test_events::active();
                                // The selection Labs switch uses this same close event.
                                windows.display(&ui, Display::Close);
                                let closed = !popup.window().is_visible() && !test_events::active();
                                check.set(
                                    hover_reused
                                        && foreground_kept
                                        && click_inside
                                        && clicked
                                        && busy_without_activation
                                        && pinned
                                        && recovered
                                        && inside_kept
                                        && clicked_outside
                                        && popup_reused
                                        && switched
                                        && armed
                                        && closed,
                                );
                                let _ = slint::quit_event_loop();
                            });
                        });
                    });
                });
            });
        });
    });
    slint::run_event_loop_until_quit().unwrap();
    assert!(
        passed.get(),
        "hover, no-activation, pin, work-area recovery, dismissal or hook teardown failed"
    );
}

fn noactivate_hwnd(window: &slint::Window) -> Option<usize> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    window
        .with_winit_window(|native| {
            let RawWindowHandle::Win32(handle) = native.window_handle().ok()?.as_raw() else {
                return None;
            };
            let hwnd = handle.hwnd.get() as _;
            unsafe {
                (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32
                    & (NONACTIVATING_EX_STYLE | WS_EX_APPWINDOW)
                    == NONACTIVATING_EX_STYLE
                    && SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0) == MA_NOACTIVATE as isize)
                    .then_some(handle.hwnd.get() as usize)
            }
        })
        .flatten()
}
