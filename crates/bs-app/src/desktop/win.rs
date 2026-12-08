use std::{
    io,
    sync::{Arc, atomic::AtomicBool},
};

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GetPropW, RemovePropW, SetPropW, WM_ENDSESSION, WM_NCDESTROY, WM_QUERYENDSESSION,
        },
    },
};

const SESSION_SUBCLASS: usize = 1;
const SESSION_PROPERTY: *const u16 = windows_sys::w!("BabelSnap.SessionShutdown");

pub(super) fn bind_session_shutdown(hwnd: HWND, quitting: &Arc<AtomicBool>) -> io::Result<()> {
    // The UI thread owns the HWND. Each window owns one Arc until WM_NCDESTROY.
    unsafe {
        if !GetPropW(hwnd, SESSION_PROPERTY).is_null() {
            return Ok(());
        }
        let data = Arc::into_raw(quitting.clone());
        if SetPropW(hwnd, SESSION_PROPERTY, data.cast_mut().cast()) != 0 {
            if SetWindowSubclass(hwnd, Some(session_proc), SESSION_SUBCLASS, data as usize) != 0 {
                return Ok(());
            }
            RemovePropW(hwnd, SESSION_PROPERTY);
        }
        drop(Arc::from_raw(data));
        Err(io::Error::other(
            "could not register the Windows session handler",
        ))
    }
}

unsafe extern "system" fn session_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let quitting = data as *const AtomicBool;
    // This data belongs to the subclass installed on this HWND.
    unsafe {
        match message {
            WM_QUERYENDSESSION => return 1,
            WM_ENDSESSION => {
                if wparam != 0 {
                    // Includes ENDSESSION_CLOSEAPP and a confirmed logoff/shutdown.
                    super::quit(&*quitting);
                }
                return 0;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(session_proc), id);
                RemovePropW(hwnd, SESSION_PROPERTY);
                drop(Arc::from_raw(quitting));
            }
            _ => {}
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ptr::null_mut, rc::Rc, sync::atomic::Ordering};

    use slint::{
        ComponentHandle,
        platform::{
            self, EventLoopProxy, Platform, WindowAdapter, WindowEvent,
            software_renderer::MinimalSoftwareWindow,
        },
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, ENDSESSION_CLOSEAPP, SendMessageW, WS_POPUP,
    };

    struct TestPlatform(Arc<AtomicBool>);

    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(Default::default()))
        }

        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(Self(self.0.clone())))
        }
    }

    impl EventLoopProxy for TestPlatform {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            self.0.store(true, Ordering::Relaxed);
            Ok(())
        }

        fn invoke_from_event_loop(
            &self,
            event: Box<dyn FnOnce() + Send>,
        ) -> Result<(), slint::EventLoopError> {
            event();
            Ok(())
        }
    }

    struct SupportedTray;

    impl bs_platform::TrayHandle for SupportedTray {
        fn set_tooltip(&self, _: &str) -> Result<(), bs_platform::PlatformError> {
            Ok(())
        }
        fn set_language(&self, _: bool) -> Result<(), bs_platform::PlatformError> {
            Ok(())
        }
        fn is_supported(&self) -> bool {
            true
        }
    }

    #[test]
    fn end_session_requests_normal_shutdown_with_close_to_tray_enabled() {
        const CHILD: &str = "BABELSNAP_END_SESSION_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // Slint's event-loop proxy is process-wide.
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::end_session_requests_normal_shutdown_with_close_to_tray_enabled"
                    )
                    .trim_start_matches("bs_app::"),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(result.status.success());
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
            return;
        }
        let event_loop_quit = Arc::new(AtomicBool::new(false));
        platform::set_platform(Box::new(TestPlatform(event_loop_quit.clone()))).unwrap();
        let ui = crate::MainWindow::new().unwrap();
        ui.set_settings(crate::GeneralState {
            close_to_tray: true,
            ..Default::default()
        });
        ui.set_ready(true);
        let tray = super::super::SharedTray::default();
        tray.lock().unwrap().handle = Some(Box::new(SupportedTray));
        let quitting = Arc::new(AtomicBool::new(false));
        super::super::bind_close(&ui, tray, quitting.clone());
        ui.show().unwrap();
        ui.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(!quitting.load(Ordering::Relaxed));

        // This Win32 test window exercises the same subclass used on the main HWND.
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            );
            assert!(!hwnd.is_null());
            bind_session_shutdown(hwnd, &quitting).unwrap();
            let reason = ENDSESSION_CLOSEAPP as LPARAM;
            assert_eq!(SendMessageW(hwnd, WM_QUERYENDSESSION, 0, reason), 1);
            SendMessageW(hwnd, WM_ENDSESSION, 0, reason);
            assert!(!quitting.load(Ordering::Relaxed));
            SendMessageW(hwnd, WM_ENDSESSION, 1, reason);
            DestroyWindow(hwnd);
        }
        assert!(quitting.load(Ordering::Relaxed));
        assert!(event_loop_quit.load(Ordering::Relaxed));
    }
}
