#![cfg(target_os = "linux")]
use bs_core::{IntRect, SelectionSettings, SelectionTriggerMode, selection::SelectionInput};
use bs_platform::*;
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    protocol::{Event, xproto::*},
    wrapper::ConnectionExt as _,
};

#[test]
#[ignore = "draws on a private Xvfb root"]
fn xvfb_root_region_and_opaque_rgba() {
    let (c, n) = x11rb::connect(None).unwrap();
    let s = &c.setup().roots[n];
    let gc = c.generate_id().unwrap();
    c.create_gc(gc, s.root, &CreateGCAux::new().foreground(0x2367ad))
        .unwrap();
    c.poly_fill_rectangle(
        s.root,
        gc,
        &[Rectangle {
            x: 5,
            y: 7,
            width: 9,
            height: 3,
        }],
    )
    .unwrap()
    .check()
    .unwrap();
    let bounds = PlatformBundle.virtual_desktop_bounds().unwrap();
    assert!(bounds.width > 16 && bounds.height > 12);
    let r = PlatformBundle
        .capture_region_rgba(IntRect::new(5, 7, 9, 3))
        .unwrap();
    assert_eq!(r.rgba, [0x23, 0x67, 0xad, 255].repeat(9 * 3));
    let all = PlatformBundle.capture_virtual_desktop_rgba().unwrap();
    assert_eq!(all.bounds, bounds);
    assert!(all.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
}

#[test]
#[ignore = "requires a private Xvfb keyboard map"]
fn xvfb_hotkey_conflict_release_and_drop() {
    let (c, _) = x11rb::connect(None).unwrap();
    let code = c.setup().max_keycode;
    c.change_keyboard_mapping(1, code, 1, &[0xffd1])
        .unwrap()
        .check()
        .unwrap(); // F20
    let key = "Ctrl+Alt+Shift+F20";
    let mut capture = GlobalHotkeyHost::default();
    let mut selection = GlobalHotkeyHost::default();
    let cb: HotkeyCallback = Arc::new(|_| {});
    let (tx, rx) = mpsc::channel();
    capture
        .register(
            1,
            key,
            Arc::new(move |id| {
                tx.send(id).unwrap();
            }),
        )
        .unwrap();
    use x11rb::protocol::xtest::ConnectionExt;
    let setup = c.setup();
    let mapping = c
        .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)
        .unwrap()
        .reply()
        .unwrap();
    let lookup = |sym| {
        setup.min_keycode
            + mapping
                .keysyms
                .chunks_exact(mapping.keysyms_per_keycode as _)
                .position(|keys| keys.contains(&sym))
                .unwrap() as u8
    };
    let codes = [lookup(0xffe3), lookup(0xffe9), lookup(0xffe1), code];
    for k in codes {
        c.xtest_fake_input(KEY_PRESS_EVENT, k, 0, 0, 0, 0, 0)
            .unwrap()
            .check()
            .unwrap();
    }
    for k in codes.into_iter().rev() {
        c.xtest_fake_input(KEY_RELEASE_EVENT, k, 0, 0, 0, 0, 0)
            .unwrap()
            .check()
            .unwrap();
    }
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    assert!(selection.register(2, key, cb.clone()).is_err());
    selection.register(2, "Alt+Q", cb.clone()).unwrap();
    selection.unregister_all();
    assert!(selection.register(2, key, cb.clone()).is_err());
    capture.unregister_all();
    selection.register(2, key, cb.clone()).unwrap();
    drop(selection);
    capture.register(1, key, cb).unwrap();
}

#[test]
#[ignore = "sets selections and EWMH properties on a private Xvfb root"]
fn xvfb_selection_exact_utf8_and_listener_teardown() {
    let (c, n) = x11rb::connect(None).unwrap();
    let root = c.setup().roots[n].root;
    let w = c.generate_id().unwrap();
    c.create_window(
        0,
        w,
        root,
        0,
        0,
        20,
        20,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &Default::default(),
    )
    .unwrap();
    let atom = |name: &[u8]| c.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let clipboard = atom(b"CLIPBOARD");
    let utf8 = atom(b"UTF8_STRING");
    let primary = AtomEnum::PRIMARY.into();
    let pid = std::process::id() + 1;
    c.change_property32(
        PropMode::REPLACE,
        w,
        atom(b"_NET_WM_PID"),
        AtomEnum::CARDINAL,
        &[pid],
    )
    .unwrap();
    c.change_property8(
        PropMode::REPLACE,
        w,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"fixture\0Fixture\0",
    )
    .unwrap();
    c.change_property32(
        PropMode::REPLACE,
        root,
        atom(b"_NET_ACTIVE_WINDOW"),
        AtomEnum::WINDOW,
        &[w],
    )
    .unwrap();
    c.change_property32(
        PropMode::REPLACE,
        root,
        atom(b"_NET_CLIENT_LIST"),
        AtomEnum::WINDOW,
        &[w],
    )
    .unwrap();
    c.map_window(w).unwrap().check().unwrap();
    assert!(
        list_running_visible_apps()
            .unwrap()
            .iter()
            .any(|app| app.pid == pid)
    );
    c.change_property32(
        PropMode::REPLACE,
        root,
        atom(b"_NET_WORKAREA"),
        AtomEnum::CARDINAL,
        &[10, 25, 400, 300],
    )
    .unwrap()
    .check()
    .unwrap();
    assert_eq!(
        popup_work_area(bs_core::IntPoint::new(50, 50)),
        Some(IntRect::new(10, 25, 400, 300))
    );
    assert_eq!(
        clamp_popup_to_work_area(398, 301, 90, 70),
        bs_core::IntPoint::new(320, 255)
    );
    let (tx, rx) = mpsc::channel();
    let mut host = SelectionHookHost::default();
    host.configure(
        Some(&SelectionSettings {
            mode: SelectionTriggerMode::AutoOnSelect,
            ..Default::default()
        }),
        Arc::new(move |s| {
            let _ = tx.send(s);
        }),
    )
    .unwrap();
    c.set_selection_owner(w, primary, 0u32)
        .unwrap()
        .check()
        .unwrap();
    let sample = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(sample.input, SelectionInput::Selected { .. }));
    host.disable();
    assert!(!host.is_mouse_hook_installed());
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(1)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    c.set_selection_owner(w, clipboard, 0u32)
        .unwrap()
        .check()
        .unwrap();
    let (done, wait) = mpsc::channel();
    let owner = std::thread::spawn(move || {
        for (index, sel) in [primary, clipboard, clipboard].into_iter().enumerate() {
            let e = loop {
                if let Event::SelectionRequest(e) = c.wait_for_event().unwrap() {
                    break e;
                }
            };
            if index == 1 {
                c.set_selection_owner(0u32, primary, 0u32)
                    .unwrap()
                    .check()
                    .unwrap();
            }
            assert_eq!(e.selection, sel);
            assert_eq!(e.target, utf8);
            let text = if sel == primary {
                "中文 PRIMARY 🦀"
            } else {
                "剪贴板 Clipboard"
            };
            c.change_property8(
                PropMode::REPLACE,
                e.requestor,
                e.property,
                utf8,
                text.as_bytes(),
            )
            .unwrap();
            c.send_event(
                false,
                e.requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: e.time,
                    requestor: e.requestor,
                    selection: sel,
                    target: utf8,
                    property: e.property,
                },
            )
            .unwrap()
            .check()
            .unwrap();
        }
        wait.recv_timeout(Duration::from_secs(4)).unwrap();
        assert_eq!(
            c.get_selection_owner(clipboard)
                .unwrap()
                .reply()
                .unwrap()
                .owner,
            w
        );
    });
    let s = foreground_sample().unwrap();
    for (direct, text) in [
        (false, "中文 PRIMARY 🦀"),
        (true, "剪贴板 Clipboard"),
        (false, "剪贴板 Clipboard"),
    ] {
        assert_eq!(
            acquire_selected_text(s, direct, &|| false)
                .unwrap()
                .as_deref(),
            Some(text)
        );
    }
    done.send(()).unwrap();
    owner.join().unwrap();
}
#[test]
fn unavailable_secret_service_fails_closed() {
    // Change only the subprocess bus. Concurrent workspace tests keep their session.
    const CHILD: &str = "BABELSNAP_TEST_SECRET_SERVICE_OFFLINE";
    if std::env::var_os(CHILD).is_none() {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "unavailable_secret_service_fails_closed"])
                .env(CHILD, "1")
                .env(
                    "DBUS_SESSION_BUS_ADDRESS",
                    "unix:path=/nonexistent/babelsnap-test-bus"
                )
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let protector = PlatformBlobProtector::for_data_root(dir.path());
    assert!(matches!(
        protector.protect(b"synthetic"),
        Err(PlatformError::Unavailable(_))
    ));
    assert!(matches!(
        protector.unprotect(b"synthetic"),
        Err(PlatformError::Unavailable(_))
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
