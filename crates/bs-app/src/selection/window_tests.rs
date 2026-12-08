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
    let configured = configure_hover_hwnd(hwnd);
    let (style, result) = unsafe {
        SetWindowLongW(hwnd, GWL_EXSTYLE, 0);
        (
            GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
            SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0),
        )
    };
    unsafe { DestroyWindow(hwnd) };
    assert!(configured);
    assert_eq!(style & HOVER_EX_STYLE, HOVER_EX_STYLE);
    assert_eq!(result, MA_NOACTIVATE as isize);
}

#[test]
#[ignore = "opens native Slint windows; run on an isolated Windows desktop"]
fn native_floating_windows_recover_and_respect_pin() {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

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
                .and_then(|w| w.component.upgrade())
                .filter(|w| w.window().is_visible())
            else {
                eprintln!("hover was not visible after native window setup");
                let _ = slint::quit_event_loop();
                return;
            };
            let noactivate = hover
                .window()
                .with_winit_window(|native| {
                    let Ok(handle) = native.window_handle() else {
                        return false;
                    };
                    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                        return false;
                    };
                    let hwnd = handle.hwnd.get() as _;
                    unsafe {
                        GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & HOVER_EX_STYLE == HOVER_EX_STYLE
                            && SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0) == MA_NOACTIVATE as isize
                    }
                })
                .unwrap_or(false);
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
            windows.display(&ui, Display::Busy(2, anchor, "fixture".into(), "en".into()));
            let Some(popup) = windows.popup.as_ref().and_then(Weak::upgrade) else {
                let _ = slint::quit_event_loop();
                return;
            };
            popup.set_pinned(true);
            let outside = IntPoint::new(32000, 32000);
            windows.display(&ui, Display::Outside(outside));
            let pinned = popup.window().is_visible();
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
                windows.display(&ui, Display::Outside(outside));
                let dismissed = !popup.window().is_visible()
                    && matches!(rx.try_recv(), Ok(Command::Selection(Operation::Dismiss(2))));
                check.set(
                    noactivate
                        && foreground_kept
                        && click_inside
                        && clicked
                        && pinned
                        && recovered
                        && dismissed,
                );
                let _ = slint::quit_event_loop();
            });
        });
    });
    slint::run_event_loop_until_quit().unwrap();
    assert!(
        passed.get(),
        "hover action, pin, work-area recovery or outside dismissal failed"
    );
}
