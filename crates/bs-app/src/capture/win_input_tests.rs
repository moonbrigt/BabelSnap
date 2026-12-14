use super::super::win_input::{EarlyInput, Pointer};
use super::*;
use bs_core::CaptureSettings;
use bs_platform::HotkeyModifiers;

#[test]
fn immediate_drag_commits_handles_and_toolbar_on_the_first_paint() {
    let expected = IntRect::new(112, 110, 679, 338);
    for split in [false, true] {
        let mut editor = fixture();
        editor.first_frame = Some(Trace::default());
        let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
        let mut events = vec![
            event(WM_LBUTTONDOWN, 112, 110),
            event(WM_MOUSEMOVE, 512, 270),
        ];
        if split {
            // A posted paint can already be ahead of the native release.
            post(window.0, WM_PAINT, 0, 0);
            post(window.0, WM_LBUTTONUP, 0, (448 << 16) | 791);
        } else {
            events.push(event(WM_LBUTTONUP, 791, 448));
        }
        editor.early = Some(EarlyInput::replay(events));
        post(window.0, WM_PAINT, 0, 0);
        post(window.0, WM_CLOSE, 0, 0);
        frame_tests::expect_first_selection(Some(expected));
        let canvas = Canvas::simulated_grab(&editor);
        let output = message_loop(editor, &window, canvas, None, |_, _, _| {
            panic!("no export on release")
        })
        .unwrap();
        assert!(output.is_none());
        assert_eq!(
            frame_tests::expect_first_selection(None),
            None,
            "missed first paint"
        );
        assert_ne!(unsafe { GetCapture() }, window.0);
    }
}

const AREA: IntRect = IntRect {
    x: -600,
    y: -200,
    width: 980,
    height: 610,
};

fn fixture() -> Editor {
    let snapshot = bs_platform::DesktopSnapshot {
        bounds: AREA,
        width: AREA.width as u32,
        height: AREA.height as u32,
        rgba: vec![255; (AREA.width * AREA.height * 4) as usize],
    };
    let mut editor = Editor::new(Source::Desktop(snapshot), AREA, String::new());
    editor.candidates = vec![IntRect::new(48, 42, 600, 390), editor.screen];
    let mut settings = CaptureSettings::default();
    settings.overlay_shortcuts.insert("pin".into(), "F6".into());
    settings
        .overlay_shortcuts
        .insert("save".into(), "F7".into());
    editor.bindings = crate::shortcuts::Bindings::fixture(&settings);
    editor
}

fn event(message: u32, x: i32, y: i32) -> Pointer {
    Pointer {
        message,
        point: IntPoint::new(x + AREA.x, y + AREA.y),
    }
}

fn post(hwnd: HWND, message: u32, key: u16, l: isize) {
    assert_ne!(unsafe { PostMessageW(hwnd, message, key as usize, l) }, 0);
}

#[test]
fn expired_scroll_editor_never_opens_or_exports() {
    let frame = CapturedFrame {
        width: 1,
        height: 1,
        rgba: vec![255; 4],
    };
    let dir = tempfile::tempdir().unwrap();
    let result = edit_scroll(
        frame,
        AREA,
        dir.path(),
        false,
        super::super::coordinator::SessionGuard::expired(),
        |_| panic!("expired session must not copy"),
    )
    .unwrap();
    assert!(result.is_none());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn expired_capture_cancels_even_a_held_drag_before_the_next_action() {
    let mut editor = fixture();
    let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
    editor.pointer = IntPoint::new(176, 140);
    editor.press(window.0).unwrap();
    assert_eq!(unsafe { GetCapture() }, window.0);
    editor.session_guard = Some(super::super::coordinator::SessionGuard::expired());
    post(window.0, WM_LBUTTONUP, 0, (448 << 16) | 791);
    post(window.0, WM_KEYDOWN, VK_F6, 1);
    post(window.0, WM_CLOSE, 0, 0);
    let result = message_loop(
        editor,
        &window,
        Canvas::new(AREA).unwrap(),
        None,
        |_, _, _| panic!("expired capture must not export"),
    )
    .unwrap();
    assert!(result.is_none());
    assert_ne!(unsafe { GetCapture() }, window.0);
}

#[test]
fn idle_message_wait_rechecks_the_session_without_pointer_input() {
    std::thread::spawn(|| {
        let mut msg = MSG::default();
        let mut polls = 0;
        let accepted = receive_message(&mut msg, true, || {
            polls += 1;
            polls < 2
        })
        .unwrap();
        assert!(!accepted);
        assert_eq!(polls, 2);
    })
    .join()
    .unwrap();
}

#[test]
fn first_click_fast_release_held_drag_and_second_selection_cross_negative_origin() {
    let begin = event(WM_LBUTTONDOWN, 112, 110);
    let release = event(WM_LBUTTONUP, 791, 448);
    let dragged = IntRect::new(112, 110, 679, 338);
    let cases = [
        (
            vec![begin, event(WM_LBUTTONUP, 112, 110)],
            IntRect::new(48, 42, 600, 390),
            false,
        ),
        (vec![begin, release], dragged, false),
        (vec![begin], dragged, true),
        (
            vec![
                begin,
                event(WM_MOUSEMOVE, 701, 330),
                event(WM_LBUTTONUP, 114, 111),
            ],
            IntRect::new(112, 110, 2, 1),
            false,
        ),
        (
            vec![
                begin,
                release,
                event(WM_LBUTTONDOWN, 54, 48),
                event(WM_LBUTTONUP, 752, 369),
            ],
            IntRect::new(54, 48, 698, 321),
            false,
        ),
    ];
    for (events, expected, held) in cases {
        let mut editor = fixture();
        editor.early = Some(EarlyInput::replay(events));
        let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
        if held {
            post(window.0, WM_MOUSEMOVE, 1, (290 << 16) | 504);
            post(window.0, WM_LBUTTONUP, 0, (448 << 16) | 791);
        }
        post(window.0, WM_MOUSEMOVE, 0, (532 << 16) | 900);
        // Simulated repeat must not run Save before a fresh pin key.
        post(window.0, WM_KEYDOWN, VK_F7, 1 << 30);
        post(window.0, WM_KEYDOWN, VK_F6, 1);
        post(window.0, WM_CLOSE, 0, 0);
        let result = message_loop(
            editor,
            &window,
            Canvas::new(AREA).unwrap(),
            None,
            |action, image, _| {
                assert_eq!(action, Action::Pin);
                assert_eq!(image.rect, expected);
                Ok(Export::Done)
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.0, Action::Pin);
        assert_eq!(result.1.rect, expected);
        assert_ne!(unsafe { GetCapture() }, window.0);
    }
}

#[test]
fn startup_reselection_stays_in_the_overlay_after_right_click() {
    for held in [false, true] {
        let mut events = vec![event(WM_LBUTTONDOWN, 112, 110)];
        if !held {
            events.push(event(WM_LBUTTONUP, 791, 448));
        }
        events.push(event(WM_RBUTTONDOWN, 297, 215));
        events.push(event(WM_RBUTTONUP, 297, 215));
        if held {
            events.push(event(WM_LBUTTONUP, 291, 214));
        }
        events.push(event(WM_LBUTTONDOWN, 54, 48));
        events.push(event(WM_LBUTTONUP, 752, 369));
        let mut editor = fixture();
        editor.early = Some(EarlyInput::replay(events));
        let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
        post(window.0, WM_KEYDOWN, VK_F6, 1);
        post(window.0, WM_CLOSE, 0, 0);
        let result = message_loop(
            editor,
            &window,
            Canvas::new(AREA).unwrap(),
            None,
            |action, _, _| {
                assert_eq!(action, Action::Pin);
                Ok(Export::Done)
            },
        )
        .unwrap();
        assert_ne!(unsafe { GetCapture() }, window.0);
        assert_eq!(
            result.map(|(_, image)| image.rect),
            Some(IntRect::new(54, 48, 698, 321)),
            "held={held}"
        );
    }
}

#[test]
fn startup_deactivation_preempts_cached_silent_ocr() {
    for deactivate in [false, true] {
        let mut editor = fixture();
        editor.mode = Mode::SilentOcr;
        editor.early = Some(EarlyInput::replay_for(
            editor.mode,
            vec![
                event(WM_LBUTTONDOWN, 112, 110),
                event(WM_LBUTTONUP, 791, 448),
            ],
        ));
        let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
        if deactivate {
            post(window.0, CAPTURE_DEACTIVATED, 0, 0);
        }
        post(window.0, WM_CLOSE, 0, 0);
        let mut exports = Vec::new();
        let result = message_loop(
            editor,
            &window,
            Canvas::new(AREA).unwrap(),
            None,
            |action, _, _| {
                exports.push(action);
                Ok(Export::Done)
            },
        )
        .unwrap();
        assert_ne!(unsafe { GetCapture() }, window.0);
        if deactivate {
            assert!(exports.is_empty(), "{exports:?}");
            assert!(result.is_none());
        } else {
            assert_eq!(exports, [Action::SilentOcr]);
            assert!(result.is_some());
        }
    }
}

#[test]
fn startup_silent_ocr_without_foreground_cannot_export_even_before_notification() {
    let mut editor = fixture();
    editor.mode = Mode::SilentOcr;
    editor.session_guard = Some(super::super::coordinator::SessionGuard::default());
    editor.early = Some(EarlyInput::replay_for(
        editor.mode,
        vec![
            event(WM_LBUTTONDOWN, 112, 110),
            event(WM_LBUTTONUP, 791, 448),
        ],
    ));
    let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
    assert_ne!(unsafe { GetForegroundWindow() }, window.0);
    post(window.0, WM_CLOSE, 0, 0);
    let result = message_loop(
        editor,
        &window,
        Canvas::new(AREA).unwrap(),
        None,
        |_, _, _| panic!("no foreground, no silent export"),
    )
    .unwrap();
    assert!(result.is_none());
    assert_ne!(unsafe { GetCapture() }, window.0);
}

#[test]
fn startup_handoff_does_not_reorder_a_release_and_later_movement() {
    for crossed in [false, true] {
        let mut events = vec![event(WM_LBUTTONDOWN, 112, 110)];
        if crossed {
            events.push(event(WM_MOUSEMOVE, 701, 330));
        }
        let mut editor = fixture();
        editor.early = Some(EarlyInput::replay(events));
        let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
        post(window.0, WM_LBUTTONUP, 0, (111 << 16) | 114);
        post(window.0, WM_MOUSEMOVE, 0, (330 << 16) | 701);
        post(window.0, WM_KEYDOWN, VK_F6, 1);
        post(window.0, WM_CLOSE, 0, 0);
        let result = message_loop(
            editor,
            &window,
            Canvas::new(AREA).unwrap(),
            None,
            |_, _, _| Ok(Export::Done),
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.0, Action::Pin);
        let rect = if crossed {
            IntRect::new(112, 110, 2, 1)
        } else {
            IntRect::new(48, 42, 600, 390)
        };
        assert_eq!(result.1.rect, rect);
        assert_ne!(unsafe { GetCapture() }, window.0);
    }
}

#[test]
fn startup_clicks_never_activate_a_toolbar_that_has_not_been_painted() {
    let mut editor = fixture();
    editor.first_frame = Some(Trace::default());
    editor.image.rect = IntRect::new(112, 110, 679, 338);
    let area = editor
        .toolbar()
        .cells
        .iter()
        .find(|c| c.button == Button::Action(Action::Copy))
        .unwrap()
        .area;
    editor.image.rect = IntRect::default();
    let (x, y) = (area.x + area.width / 2, area.y + area.height / 2);
    editor.early = Some(EarlyInput::replay(vec![
        event(WM_LBUTTONDOWN, 112, 110),
        event(WM_LBUTTONUP, 791, 448),
        event(WM_LBUTTONDOWN, x, y),
        event(WM_LBUTTONUP, x, y),
    ]));
    let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
    post(window.0, WM_CLOSE, 0, 0);
    let result = message_loop(
        editor,
        &window,
        Canvas::new(AREA).unwrap(),
        None,
        |_, _, _| panic!("an unseen button must not export"),
    )
    .unwrap();
    assert!(result.is_none());
}

#[test]
fn empty_desktop_paint_does_not_authorize_future_buttons_until_selection_is_painted() {
    for action in [Action::Translate, Action::Ocr, Action::Copy] {
        for paint_selection in [false, true] {
            let mut editor = fixture();
            editor.first_frame = Some(Trace::default());
            editor.image.rect = IntRect::new(112, 110, 679, 338);
            let area = editor
                .toolbar()
                .cells
                .into_iter()
                .find(|c| c.button == Button::Action(action))
                .unwrap()
                .area;
            editor.image.rect = IntRect::default();
            let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
            let xy = |x: i32, y: i32| ((y << 16) | x) as isize;
            let button = xy(area.x + area.width / 2, area.y + area.height / 2);
            post(window.0, WM_PAINT, 0, 0);
            post(window.0, WM_LBUTTONDOWN, 1, xy(112, 110));
            post(window.0, WM_LBUTTONUP, 0, xy(791, 448));
            if paint_selection {
                post(window.0, WM_PAINT, 0, 0);
            }
            post(window.0, WM_LBUTTONDOWN, 1, button);
            post(window.0, WM_LBUTTONUP, 0, button);
            post(window.0, WM_CLOSE, 0, 0);
            let mut calls = Vec::new();
            let result = message_loop(
                editor,
                &window,
                Canvas::new(AREA).unwrap(),
                None,
                |op, _, _| {
                    calls.push(op);
                    Ok(Export::Done)
                },
            )
            .unwrap();
            assert_eq!(result.is_some(), paint_selection);
            if paint_selection {
                assert_eq!(calls, [action]);
            } else {
                assert!(calls.is_empty());
            }
            assert_ne!(unsafe { GetCapture() }, window.0);
        }
    }
}

#[test]
fn moving_a_selection_invalidates_already_painted_button_targets() {
    let mut editor = fixture();
    let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
    let mut canvas = Canvas::new(AREA).unwrap();
    editor.image.rect = IntRect::new(88, 108, 680, 288);
    canvas.paint(window.0, &editor).unwrap();
    editor.image.rect.y += 48;
    let area = editor
        .toolbar()
        .cells
        .into_iter()
        .find(|c| c.button == Button::Action(Action::Copy))
        .unwrap()
        .area;
    editor.pointer = IntPoint::new(area.x + area.width / 2, area.y + area.height / 2);
    for message in [WM_LBUTTONDBLCLK, WM_LBUTTONUP] {
        assert!(matches!(
            pointer_button(&mut editor, &canvas, window.0, message).unwrap(),
            Flow::Continue
        ));
        assert!(editor.pressed.is_none());
    }
    canvas.paint(window.0, &editor).unwrap();
    pointer_button(&mut editor, &canvas, window.0, WM_LBUTTONDOWN).unwrap();
    assert_eq!(editor.pressed, Some(Button::Action(Action::Copy)));
    editor.image.rect.y -= 48;
    assert!(matches!(
        pointer_button(&mut editor, &canvas, window.0, WM_LBUTTONUP).unwrap(),
        Flow::Continue
    ));
    assert!(editor.pressed.is_none());
    assert_ne!(unsafe { GetCapture() }, window.0);
}

#[test]
fn edit_focus_pauses_global_registrations_until_blur_or_destruction() {
    use super::super::win_input::AnnotationFocus;
    use crate::commands::Command;
    let (sender, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let worker = std::thread::spawn(move || {
        let mut changes = Vec::new();
        while let Some(Command::AnnotationFocus(active, reply)) = rx.blocking_recv() {
            changes.push(active);
            reply.send(true).unwrap();
        }
        changes
    });
    {
        let _scope = AnnotationFocus::bind(sender);
        let mut editor = fixture();
        editor.image.rect = IntRect::new(92, 70, 641, 342);
        editor.tool = Some(Tool::Text);
        editor.pointer = IntPoint::new(284, 131);
        let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
        editor.click(window.0).unwrap();
        let child = editor.edit.as_ref().unwrap().0;
        for message in [
            WM_SETFOCUS,
            WM_IME_STARTCOMPOSITION,
            WM_IME_ENDCOMPOSITION,
            WM_KILLFOCUS,
            WM_SETFOCUS,
        ] {
            unsafe {
                SendMessageW(child, message, 0, 0);
            }
        }
        assert!(editor.finish_text(false));
    }
    assert_eq!(worker.join().unwrap(), [true, false, true, false]);
}

#[test]
fn edit_focus_and_live_composition_block_local_actions_until_fresh_key() {
    let mut editor = fixture();
    let selection = IntRect::new(92, 70, 641, 342);
    editor.image.rect = selection;
    editor.tool = Some(Tool::Text);
    editor.pointer = IntPoint::new(284, 131);
    let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
    editor.click(window.0).unwrap();
    let child = editor.edit.as_ref().unwrap().0;
    let ctrl = HotkeyModifiers {
        ctrl: true,
        ..Default::default()
    };
    let none = HotkeyModifiers::default();
    for message in [WM_IME_STARTCOMPOSITION, WM_IME_ENDCOMPOSITION] {
        unsafe {
            SendMessageW(child, message, 0, 0);
        }
        if message == WM_IME_STARTCOMPOSITION {
            assert_eq!(edit_command(child, VK_ESCAPE), None);
        }
        for (vk, mods) in [
            (VK_F6, none),
            (VK_C, ctrl),
            (VK_Z, ctrl),
            (VK_DELETE, none),
            (VK_RETURN, none),
            (VK_ESCAPE, none),
        ] {
            assert_eq!(editor.key_operation(vk, mods), None);
        }
    }
    // Parent key messages received during editing are never interpreted as
    // toolbar commands, even when focus is temporarily with the IME.
    post(window.0, WM_KEYDOWN, VK_F7, 0);
    post(child, WM_KEYDOWN, VK_ESCAPE, 1);
    post(window.0, WM_KEYDOWN, VK_ESCAPE, 1 << 30);
    post(window.0, WM_KEYDOWN, VK_F6, 1);
    post(window.0, WM_CLOSE, 0, 0);
    let (action, image) = message_loop(
        editor,
        &window,
        Canvas::new(AREA).unwrap(),
        None,
        |action, _, _| {
            assert_eq!(action, Action::Pin);
            Ok(Export::Done)
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(action, Action::Pin);
    assert_eq!(image.rect, selection);
    assert!(image.document.items().is_empty());
}

#[test]
fn focus_loss_right_click_and_escape_release_the_mouse_without_export() {
    for close in [CAPTURE_DEACTIVATED, WM_RBUTTONDOWN, WM_KEYDOWN].repeat(3) {
        let mut editor = fixture();
        let window = NativeWindow::popup(AREA, WS_EX_NOACTIVATE).unwrap();
        editor.early = Some(EarlyInput::replay(vec![event(WM_LBUTTONDOWN, 129, 105)]));
        post(window.0, close, VK_ESCAPE, 0);
        if close == WM_RBUTTONDOWN {
            post(window.0, WM_RBUTTONDOWN, 0, 0);
        }
        post(window.0, WM_CLOSE, 0, 0);
        let result = message_loop(
            editor,
            &window,
            Canvas::new(AREA).unwrap(),
            None,
            |_, _, _| panic!("cancel must not export"),
        )
        .unwrap();
        assert!(result.is_none());
        drop(window);
        assert!(unsafe { GetCapture() }.is_null());
    }
}

#[test]
fn local_bindings_respect_modifiers_disabled_buttons_and_current_labels() {
    let mut editor = fixture();
    let no_mod = HotkeyModifiers::default();
    let ctrl = HotkeyModifiers {
        ctrl: true,
        ..no_mod
    };
    let pin = OverlayOp::Button(Button::Action(Action::Pin));
    assert_eq!(editor.key_operation(VK_F6, no_mod), None);
    editor.image.rect = IntRect::new(86, 70, 710, 492);
    assert_eq!(editor.key_operation(VK_T, ctrl), None);
    assert_eq!(editor.key_operation(VK_F6, ctrl), None);
    assert_eq!(editor.key_operation(VK_F6, no_mod), Some(pin));
    assert_eq!(editor.toolbar().shortcut(pin), "F6");
    assert_eq!(editor.key_operation(VK_Z, ctrl), None);
    editor.translating = true;
    assert_eq!(editor.key_operation(VK_F6, no_mod), None);
    assert_eq!(
        editor.key_operation(VK_ESCAPE, no_mod),
        Some(OverlayOp::Button(Button::Cancel))
    );
}
