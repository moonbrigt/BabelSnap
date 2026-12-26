use super::*;
use slint::{
    BackendSelector, Timer,
    winit_030::winit::{event_loop::EventLoop, platform::windows::EventLoopBuilderExtWindows},
};
use std::{cell::Cell, rc::Rc, time::Duration};

#[test]
fn cold_or_replaced_popup_ignores_unpaired_blur_and_monitored_blur() {
    for monitored in [true, false] {
        let active = Cell::new(false);
        assert!(!dismiss_on_focus_change(&active, false, monitored));
        assert!(!dismiss_on_focus_change(&active, true, monitored));
        assert_eq!(
            dismiss_on_focus_change(&active, false, monitored),
            !monitored
        );
        assert!(!dismiss_on_focus_change(&active, false, monitored));
    }
}

#[test]
fn hidden_floating_window_regains_topmost_without_moving_or_activating() {
    use std::ptr::null_mut;
    use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::*};
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            windows_sys::w!(""),
            WS_POPUP,
            60,
            70,
            160,
            110,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        );
        assert!(!hwnd.is_null());
        let style = || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        assert!(configure_noactivate_hwnd(hwnd));
        for _ in 0..2 {
            assert_ne!(style() & WS_EX_TOPMOST, 0);
            assert_ne!(
                SetWindowPos(
                    hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE
                ),
                0
            );
            assert_eq!(style() & WS_EX_TOPMOST, 0);
            assert!(raise_hwnd(hwnd, 0));
            assert_ne!(style() & WS_EX_TOPMOST, 0);
            assert_eq!(style() & NONACTIVATING_EX_STYLE, NONACTIVATING_EX_STYLE);
            let mut r = RECT::default();
            assert_ne!(GetWindowRect(hwnd, &mut r), 0);
            assert_eq!((r.left, r.top, r.right, r.bottom), (60, 70, 220, 180));
            assert_eq!(IsWindowVisible(hwnd), 0);
            assert_ne!(GetForegroundWindow(), hwnd);
        }
        DestroyWindow(hwnd);
    }
}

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
            let hover = windows.hover.as_ref().unwrap().component.clone_strong();
            let tracking = hover.get_tracking_bounds();
            hover
                .window()
                .dispatch_event(slint::platform::WindowEvent::CloseRequested);
            let stopped = !hover.get_tracking_bounds() && !hover.window().is_visible();
            windows.display(&ui, Display::Hover(6, anchor));
            let restarted = hover.get_tracking_bounds() && hover.window().is_visible();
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
                                        && tracking
                                        && stopped
                                        && restarted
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
                    & (NONACTIVATING_EX_STYLE | WS_EX_TOPMOST | WS_EX_APPWINDOW)
                    == NONACTIVATING_EX_STYLE | WS_EX_TOPMOST
                    && SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0) == MA_NOACTIVATE as isize)
                    .then_some(handle.hwnd.get() as usize)
            }
        })
        .flatten()
}

thread_local! {
    static FIRST_SHOW: Cell<Option<bs_core::IntRect>> = const { Cell::new(None) };
}

pub(super) fn record_show_bounds(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::GetWindowRect};
    let mut r = RECT::default();
    if FIRST_SHOW.get().is_none() && unsafe { GetWindowRect(hwnd, &mut r) } != 0 {
        FIRST_SHOW.set(Some(bs_core::IntRect::new(
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
        )));
    }
}

#[test]
#[ignore = "opens a non-activating popup on the interactive Windows desktop"]
fn cold_busy_done_before_hwnd_matches_reopened_popup() {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    bs_platform::enable_per_monitor_dpi_awareness();
    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(window_attributes)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let ui = MainWindow::new().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut windows = Floating::new(tx);
    let work = bs_platform::popup_work_area(IntPoint::new(20, 20)).unwrap();
    let anchor = IntPoint::new(work.right() - 10, work.bottom() - 12);
    let foreground = unsafe { GetForegroundWindow() };
    let source = "The quick brown fox jumps over the lazy dog. ".repeat(3);
    let translated = "第一行译文\n第二行译文\n第三行译文\n第四行译文";
    let pump = || {
        Timer::single_shot(Duration::from_millis(120), || {
            slint::quit_event_loop().unwrap()
        });
        slint::run_event_loop_until_quit().unwrap();
    };
    let mut first = None;
    for id in [1, 2, 3] {
        FIRST_SHOW.set(None);
        windows.display(
            &ui,
            Display::Busy(
                id,
                anchor,
                source.clone(),
                "zh-Hans".into(),
                Default::default(),
            ),
        );
        let popup = &windows.popup.as_ref().unwrap();
        if id == 1 {
            assert!(popup.opening.is_some());
            assert!(!popup.component.window().is_visible());
        } else if id == 3 {
            pump();
            assert!(popup.component.get_busy());
            // Simulate losing the native level while the Slint property is
            // still true. Done must repair the HWND without another show.
            use windows_sys::Win32::UI::WindowsAndMessaging::*;
            let hwnd = noactivate_hwnd(popup.component.window()).unwrap() as _;
            assert_ne!(
                unsafe {
                    SetWindowPos(
                        hwnd,
                        HWND_NOTOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    )
                },
                0
            );
            assert_eq!(
                unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 } & WS_EX_TOPMOST,
                0
            );
        }
        windows.display(
            &ui,
            Display::Done(
                id,
                crate::commands::TranslationOutcome {
                    entry: bs_core::NewHistoryEntry {
                        source_kind: bs_core::HistorySourceKind::Selection,
                        source_app: None,
                        source_language: "en".into(),
                        target_language: "zh-Hans".into(),
                        source_text: source.clone(),
                        translated_text: translated.into(),
                        translation_model: "fixture".into(),
                        ocr_engine_name: None,
                        latency_ms: 1,
                        result_file_path: None,
                    },
                    history_id: None,
                    trace: Default::default(),
                },
            ),
        );
        pump();
        let popup = &windows.popup.as_ref().unwrap().component;
        let window = popup.window();
        assert!(window.is_visible() && !popup.get_busy());
        assert_eq!(popup.get_source().as_str(), source);
        assert_eq!(popup.get_translated(), translated);
        assert!(noactivate_hwnd(window).is_some());
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
        let bounds = window_rect(window);
        let scale = window.scale_factor();
        let width = ((popup.get_initial_width() * scale).round() as i32).min(work.width);
        let height = ((popup.get_content_height() * scale).round() as i32).min(work.height);
        let pos = popup_origin(anchor, 12, width as _, height as _, work);
        assert_eq!(bounds, bs_core::IntRect::new(pos.x, pos.y, width, height));
        if id == 1 {
            assert_eq!(
                FIRST_SHOW.get(),
                Some(bounds),
                "first visible frame moved or resized"
            );
        }
        assert_eq!(*first.get_or_insert(bounds), bounds);
        if id == 2 {
            // The foreground switch is valid when posted. Return to the popup
            // before the window proc and the Slint dispatch get to run.
            use crate::selection::popup_dismiss::test_events;
            let hwnd = noactivate_hwnd(window).unwrap();
            test_events::switch_to((hwnd + 1) as _);
            test_events::switch_to(hwnd as _);
            pump();
            assert!(window.is_visible() && test_events::active());
        }
        if id == 3 {
            // Queue an outside press on the old HWND, then replace the
            // session before either native or Slint dispatch can run.
            crate::selection::popup_dismiss::test_events::click(-32000, -32000);
            windows.display(
                &ui,
                Display::Busy(
                    4,
                    anchor,
                    "replacement".into(),
                    "en".into(),
                    Default::default(),
                ),
            );
            pump();
            let replacement = &windows.popup.as_ref().unwrap().component;
            assert!(replacement.window().is_visible() && replacement.get_busy());
            assert!(noactivate_hwnd(replacement.window()).is_some());
            assert_eq!(replacement.get_source(), "replacement");
            assert!(crate::selection::popup_dismiss::test_events::active());
        }
        windows.display(&ui, Display::Close);
        assert!(!crate::selection::popup_dismiss::test_events::active());
    }
}

#[test]
fn hover_reanchors_above_the_pointer_after_a_cross_dpi_move() {
    let work = bs_core::IntRect::new(1920, 0, 1200, 900);
    let anchor = IntPoint::new(3100, 845);
    let size = Cell::new(36);
    let mut moves = Vec::new();
    place_measured(
        anchor,
        12,
        work,
        || (size.get(), size.get()),
        |point| {
            moves.push(point);
            // Moving the 36 logical pixel HWND from 100% to 200% resizes it.
            size.set(72);
        },
    );
    assert_eq!(moves.first(), Some(&IntPoint::new(3084, 857)));
    assert_eq!(moves.last(), Some(&IntPoint::new(3048, 761)));
    assert_eq!(moves.last().unwrap().y + 72 + 12, anchor.y);
}
