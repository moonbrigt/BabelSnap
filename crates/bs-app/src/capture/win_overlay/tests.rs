use super::*;
use crate::{capture::CaptureWork, commands::Command};
use std::{sync::mpsc, thread, time::Duration};

#[test]
fn hover_and_click_use_z_order_and_drag_uses_the_original_press() {
    let screen = IntRect::new(0, 0, 900, 600);
    let back = IntRect::new(40, 40, 400, 300);
    let front = IntRect::new(100, 100, 150, 180);
    let mut e = Editor::new(
        Source::Desktop(bs_platform::DesktopSnapshot {
            bounds: screen,
            width: 900,
            height: 600,
            rgba: vec![],
        }),
        screen,
        String::new(),
    );
    e.candidates = vec![front, back, screen];
    let window = NativeWindow::popup(screen, 0).unwrap();
    for (x, y, expected) in [(20, 20, screen), (50, 50, back), (101, 110, front)] {
        e.pointer = IntPoint::new(x, y);
        e.motion();
        assert_eq!(e.preview_region(), expected);
        assert!(e.toolbar().main.is_empty());
    }
    e.press(window.0).unwrap();
    e.pointer.x -= 4; // Jitter into the window behind; the pressed candidate stays fixed.
    e.motion();
    assert_eq!(e.preview_region(), front);
    assert!(e.image.rect.is_empty());
    e.up(window.0).unwrap();
    assert_eq!(e.image.rect, front);
    assert!(!e.toolbar().main.is_empty());

    e.image.rect = IntRect::default();
    e.pointer = IntPoint::new(101, 110);
    e.press(window.0).unwrap();
    e.pointer = IntPoint::new(104, 112);
    e.motion();
    assert_eq!(e.image.rect, IntRect::new(101, 110, 3, 2));
    assert!(e.dragging_selection());
    e.pointer = IntPoint::new(103, 111);
    e.up(window.0).unwrap();
    assert_eq!(e.image.rect, IntRect::new(101, 110, 2, 1));
    assert!(!e.dragging_selection());
}

#[test]
fn selection_stays_idle_and_explicit_ocr_can_cancel_and_retry() {
    const WAIT: Duration = Duration::from_secs(5);
    struct CloseOnExit(HWND);
    impl Drop for CloseOnExit {
        fn drop(&mut self) {
            unsafe { PostMessageW(self.0, WM_CLOSE, 0, 0) };
        }
    }

    let area = IntRect::new(0, 0, 900, 600);
    let selection = IntRect::new(100, 80, 520, 340);
    let mut editor = Editor::new(
        Source::Desktop(bs_platform::DesktopSnapshot {
            bounds: area,
            width: area.width as u32,
            height: area.height as u32,
            rgba: vec![255; (area.width * area.height * 4) as usize],
        }),
        area,
        String::new(),
    );
    editor.image.rect = selection;
    let button = editor
        .toolbar()
        .cells
        .into_iter()
        .find(|cell| cell.button == Button::Action(Action::Ocr))
        .unwrap()
        .area;
    editor.image.rect = IntRect::default();

    // Feed the real Win32 message loop without showing or focusing the window.
    let window = NativeWindow::popup(area, 0).unwrap();
    let handle = window.0 as usize;
    let canvas = Canvas::new(area).unwrap();
    let (service, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let (finished, completion) = mpsc::channel();
    let mut recognized = None;
    let result = thread::scope(|scope| {
        let driver = scope.spawn(move || {
            let hwnd = handle as HWND;
            let _close = CloseOnExit(hwnd);
            let post = |msg, key, x, y| {
                assert_ne!(unsafe { PostMessageW(hwnd, msg, key, (y << 16) | x) }, 0);
            };
            let (x, y) = (selection.x as isize, selection.y as isize);
            let (right, bottom) = (selection.right() as isize, selection.bottom() as isize);
            post(WM_LBUTTONDOWN, 1, x, y);
            post(WM_MOUSEMOVE, 1, right, bottom);
            post(WM_LBUTTONUP, 0, right, bottom);

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            rt.block_on(async {
                // The command receiver stands in for the service. With no work
                // submitted here, the service cannot load an OCR engine.
                assert!(
                    tokio::time::timeout(Duration::from_millis(400), commands.recv())
                        .await
                        .is_err(),
                    "the idle selection submitted capture work"
                );
                let x = (button.x + button.width / 2) as isize;
                let y = (button.y + button.height / 2) as isize;
                let mut previous = None;
                for cancel in [true, false] {
                    // Explicitly present the ready button, including after
                    // cancellation of the previous recognition.
                    post(WM_PAINT, 0, 0, 0);
                    post(WM_LBUTTONDOWN, 1, x, y);
                    post(WM_LBUTTONUP, 0, x, y);
                    let command = tokio::time::timeout(WAIT, commands.recv()).await.unwrap();
                    let Some(Command::CaptureWork(CaptureWork::Recognize(
                        bs_core::ModuleId::Capture,
                        frame,
                        mut reply,
                        trace,
                    ))) = command
                    else {
                        panic!("提取文字 did not submit a recognition request");
                    };
                    frame.validate_ocr_pixels().unwrap();
                    assert_eq!((frame.width, frame.height), (520, 340));
                    if cancel {
                        previous = Some(frame);
                        post(WM_KEYDOWN, VK_ESCAPE as usize, 0, 0);
                        tokio::time::timeout(WAIT, reply.closed()).await.unwrap();
                    } else {
                        assert!(Arc::ptr_eq(&frame, previous.as_ref().unwrap()));
                        assert!(
                            reply
                                .send(Ok(crate::capture::RecognizedText {
                                    #[cfg(windows)]
                                    partial: None,
                                    translation: None,
                                    trace: trace.trace,
                                    text: "识别结果".into(),
                                    lines: Vec::new(),
                                    engine: "测试 OCR".into(),
                                }))
                                .is_ok()
                        );
                    }
                }
            });
            completion.recv_timeout(WAIT).unwrap();
        });
        let result = message_loop(editor, &window, canvas, Some(service), |action, _, text| {
            assert_eq!(action, Action::Ocr);
            recognized = text;
            Ok(Export::Done)
        });
        let _ = finished.send(());
        driver.join().unwrap();
        result
    });
    let (action, image) = result.unwrap().unwrap();
    assert_eq!(action, Action::Ocr);
    assert_eq!(image.rect, selection);
    assert_eq!(recognized.unwrap().text.text, "识别结果");
}

#[test]
fn editor_preview_stays_in_the_buffer_on_short_high_dpi_displays() {
    for available in [
        IntRect::new(0, 0, 1280, 800),
        IntRect::new(-300, 0, 300, 240),
    ] {
        for crop in [true, false] {
            let (window, image, _) = editor_viewport(available, 800, 32000, 4., crop);
            assert!(!image.is_empty());
            let client = IntRect::new(0, 0, window.width, window.height);
            assert_eq!(client.intersect(image), Some(image));
        }
    }
}

#[test]
fn translation_clicks_reuse_the_image_until_the_selection_or_annotations_change() {
    let area = IntRect::new(0, 0, 900, 500);
    let mut editor = Editor::new(
        Source::Desktop(bs_platform::DesktopSnapshot {
            bounds: area,
            width: area.width as u32,
            height: area.height as u32,
            rgba: vec![255; (area.width * area.height * 4) as usize],
        }),
        area,
        String::new(),
    );
    editor.image.rect = IntRect::new(100, 80, 300, 180);
    let source = editor.action_frame().unwrap();
    let translate = |editor: &mut Editor, requests: &mut u32| {
        if !editor.toggle_cached_translation() {
            *requests += 1;
            editor.cache_translation(
                CapturedFrame {
                    width: editor.image.rect.width as u32,
                    height: editor.image.rect.height as u32,
                    rgba: [24, 41, 66, 255]
                        .repeat((editor.image.rect.width * editor.image.rect.height) as usize),
                },
                ReadyText::sample(1),
            );
        }
    };
    let label = |editor: &Editor| {
        editor
            .toolbar()
            .cells
            .into_iter()
            .find(|cell| cell.button == Button::Action(Action::Translate))
            .unwrap()
            .label
    };
    let mut requests = 0;
    translate(&mut editor, &mut requests);
    assert!(Arc::ptr_eq(&source, &editor.action_frame().unwrap()));
    assert!(editor.status.contains("提取文字"));
    assert_eq!(label(&editor), "查看原图");
    assert!(
        editor
            .toolbar()
            .cells
            .iter()
            .filter(|c| matches!(c.button, Button::Tool(_) | Button::Undo))
            .all(|c| !c.enabled)
    );
    let pixels = editor.visible_translation().unwrap().rgba.as_ptr();
    for action in [Action::Copy, Action::Save, Action::Pin] {
        editor
            .export_visible(action, None, &mut |_, selection, review| {
                assert_eq!(review.is_some(), action == Action::Pin);
                if let Some(review) = review {
                    assert_eq!(review.text.translation.as_deref(), Some("甲 乙"));
                }
                let (frame, visible) = selection.translated.as_ref().unwrap();
                assert!(*visible);
                assert_eq!(frame.rgba.as_ptr(), pixels);
                assert_eq!(selection.materialize()?.rgba, frame.rgba);
                let mut expected = Vec::new();
                crate::capture::image::encode(&mut expected, frame)?;
                let mut png = Vec::new();
                selection.write(&mut png)?;
                assert_eq!(png, expected);
                if action == Action::Pin {
                    let pair = selection.translated.take();
                    assert_eq!(selection.materialize()?.rgba, source.rgba);
                    selection.translated = pair;
                }
                Ok(Export::Cancelled)
            })
            .unwrap();
        assert_eq!(editor.visible_translation().unwrap().rgba.as_ptr(), pixels);
    }
    translate(&mut editor, &mut requests);
    assert_eq!(label(&editor), "查看译图");
    assert!(Arc::ptr_eq(&source, &editor.action_frame().unwrap()));
    assert!(editor.visible_translation().is_none());
    assert!(editor.status.is_empty());
    assert!(editor.cached_review().is_some());
    assert!(
        editor
            .toolbar()
            .cells
            .iter()
            .any(|c| matches!(c.button, Button::Tool(_)) && c.enabled)
    );
    translate(&mut editor, &mut requests);
    assert_eq!(editor.visible_translation().unwrap().rgba.as_ptr(), pixels);
    assert_eq!(editor.revision, 0);
    assert_eq!(requests, 1);

    let origin = IntPoint::new(100, 80);
    editor.drag = Some(Drag::Resize(origin, editor.image.rect, ResizeHandle::Move));
    editor.drag_origin = Some(editor.image.rect);
    editor.pointer = IntPoint::new(116, 83);
    editor.motion();
    assert!(editor.visible_translation().is_none());
    assert!(editor.cached_review().is_none());
    assert!(editor.cached_translation().is_some());
    editor.release();
    assert!(editor.cached_translation().is_none());
    assert!(editor.cached_review().is_none());
    assert!(!Arc::ptr_eq(&source, &editor.action_frame().unwrap()));
    translate(&mut editor, &mut requests);
    translate(&mut editor, &mut requests);
    editor.gesture = Some(Gesture {
        tool: Tool::Rectangle,
        points: vec![IntPoint::new(138, 106), IntPoint::new(170, 152)],
        style: editor.style,
        content: String::new(),
    });
    editor.pointer = IntPoint::new(170, 152);
    editor.release();
    assert_eq!(label(&editor), "翻译图片");
    assert_eq!(editor.revision, 2);
    assert!(editor.cached_review().is_none());
    translate(&mut editor, &mut requests);
    assert_eq!(requests, 3);
}

#[test]
fn extract_on_a_partial_translation_opens_original_and_full_text_without_a_request() {
    let bounds = IntRect::new(0, 0, 900, 600);
    let mut editor = Editor::new(
        Source::Desktop(bs_platform::DesktopSnapshot {
            bounds,
            width: 900,
            height: 600,
            rgba: vec![255; 900 * 600 * 4],
        }),
        bounds,
        String::new(),
    );
    editor.image.rect = IntRect::new(100, 80, 520, 340);
    let source = editor.action_frame().unwrap();
    let mut partial = (*source).clone();
    partial.rgba[0] = 12;
    editor.cache_translation(partial, ReadyText::sample(1));
    assert_eq!(editor.visible_translation().unwrap().rgba[0], 12);
    let button = editor
        .toolbar()
        .cells
        .into_iter()
        .find(|c| c.button == Button::Action(Action::Ocr) && c.enabled)
        .unwrap()
        .area;
    let window = NativeWindow::popup(bounds, WS_EX_NOACTIVATE).unwrap();
    let x = button.x + button.width / 2;
    let y = button.y + button.height / 2;
    for (message, key) in [
        (WM_PAINT, 0),
        (WM_LBUTTONDOWN, 1),
        (WM_LBUTTONUP, 0),
        (WM_CLOSE, 0),
    ] {
        assert_ne!(
            unsafe { PostMessageW(window.0, message, key, ((y << 16) | x) as isize) },
            0
        );
    }
    let (service, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let mut delivered = None;
    let (action, selection) = message_loop(
        editor,
        &window,
        Canvas::new(bounds).unwrap(),
        Some(service),
        |action, _, text| {
            assert_eq!(action, Action::Ocr);
            delivered = text;
            Ok(Export::Done)
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(action, Action::Ocr);
    assert_eq!(selection.materialize().unwrap().rgba, source.rgba);
    assert!(commands.try_recv().is_err());
    let review = delivered.unwrap();
    assert_eq!(review.text.text, "Alpha Beta");
    assert_eq!(review.text.translation.as_deref(), Some("甲 乙"));
    assert_eq!(review.text.lines[0].text, "Beta");
    assert_eq!(review.text.engine, "test");
}

#[test]
fn long_editor_crop_handles_keep_full_width_and_cannot_cross() {
    let area = IntRect::new(0, 0, 800, 500);
    let mut editor = Editor::new(
        Source::Pinned(std::sync::Arc::new(CapturedFrame {
            width: 800,
            height: 500,
            rgba: vec![255; 800 * 500 * 4],
        })),
        area,
        String::new(),
    );
    let bounds = IntRect::new(350, 100, 100, 300);
    editor.crop_bounds = Some(bounds);
    editor.image.rect = bounds;
    let top = IntPoint::new(375, 100);
    assert_eq!(editor.selection_handle(top), Some(ResizeHandle::Top));
    editor.drag = Some(Drag::Resize(top, bounds, ResizeHandle::Top));
    editor.pointer = IntPoint::new(405, 130);
    editor.motion();
    assert_eq!(editor.image.rect, IntRect::new(350, 130, 100, 270));
    editor.pointer = IntPoint::new(405, 450);
    editor.motion();
    assert_eq!(editor.image.rect, IntRect::new(350, 399, 100, 1));
}

#[test]
fn overlay_and_editor_remain_visible_and_capturable_after_focus_loss() {
    let area = IntRect::new(0, 0, 800, 500);
    let window = NativeWindow::popup(area, 0).unwrap();
    let editor = NativeWindow::editor(area).unwrap();
    for hwnd in [window.0, editor.0] {
        // Show outside the virtual desktop without activation to exercise visibility.
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                -30000,
                -30000,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
        }
        let mut affinity = u32::MAX;
        assert_ne!(unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }, 0);
        assert_eq!(affinity, WDA_NONE);
        unsafe {
            SendMessageW(hwnd, WM_ACTIVATE, WA_INACTIVE as _, 0);
            SendMessageW(hwnd, WM_KILLFOCUS, 0, 0);
            assert_ne!(IsWindowVisible(hwnd), 0);
        }
    }
}

/// Runs on a private Win32 desktop, so focus/capture never reaches the user's session.
#[test]
fn isolated_native_overlay() {
    if std::env::var("BABELSNAP_PRIVATE_DESKTOP_TEST").as_deref() != Ok("1") {
        return;
    }
    let area = IntRect::new(0, 0, 1024, 680);
    let window = NativeWindow::popup(area, 0).unwrap();
    let frame = bs_platform::DesktopSnapshot {
        bounds: area,
        width: 1024,
        height: 680,
        rgba: vec![255; 1024 * 680 * 4],
    };
    let mut e = Editor::new(Source::Desktop(frame), area, String::new());
    window.show(true);
    e.image.rect = IntRect::new(40, 40, 800, 380);
    e.tool = Some(Tool::Rectangle);
    e.style.filled = true;
    e.pointer = IntPoint::new(100, 100);
    e.click(window.0).unwrap();
    e.pointer = IntPoint::new(200, 180);
    e.release();
    e.tool = None;
    e.pointer = IntPoint::new(134, 145);
    e.click(window.0).unwrap();
    e.pointer = IntPoint::new(143, 152);
    e.motion();
    assert_eq!(e.image.document.items()[0].bounds().x, 100);
    assert_eq!(e.preview_doc().items()[0].bounds().x, 109);
    e.release();
    let mut canvas = Canvas::new(area).unwrap();
    canvas.paint(window.0, &e).unwrap();
    assert_eq!(canvas.sample(&e), Some([255; 3]));
    assert!(e.image.document.undo());
    assert_eq!(
        e.image.document.items()[0].bounds(),
        IntRect::new(100, 100, 100, 80)
    );
    e.pointer = IntPoint::new(200, 180);
    e.click(window.0).unwrap();
    e.pointer = IntPoint::new(212, 190);
    e.motion();
    e.release();
    assert_eq!(e.image.document.items()[0].bounds().width, 112);
    assert!(e.image.document.undo());
    assert!(e.image.document.remove_item(e.selected.unwrap()));
    assert!(e.image.document.undo());
    e.tool = Some(Tool::Text);
    e.pointer = IntPoint::new(350, 160);
    e.click(window.0).unwrap();
    let child = e.edit.as_ref().unwrap().0;
    unsafe {
        SendMessageW(child, WM_IME_STARTCOMPOSITION, 0, 0);
        assert_eq!(edit_command(child, VK_RETURN), None);
        SendMessageW(child, WM_IME_ENDCOMPOSITION, 0, 0);
        assert_eq!(edit_command(child, VK_RETURN), None);
        assert_eq!(edit_command(child, VK_ESCAPE), Some(false));
        SetWindowTextW(child, w!("中文选词"));
    }
    e.finish_text(true);
    assert!(
        matches!(&e.image.document.items()[1].kind,bs_core::AnnotationKind::LaidOutText{text,..} if text=="中文选词")
    );
    e.click(window.0).unwrap();
    e.finish_text(false);
    assert_eq!(e.image.document.items().len(), 2);
    super::super::win_scroll_host::test_native_layer(area);
}

#[test]
fn cancelling_ctrl_s_preserves_the_exact_selection_for_ctrl_t() {
    struct LocalKeys([u8; 256]);
    impl Drop for LocalKeys {
        fn drop(&mut self) {
            // SetKeyboardState targets only the calling thread's keyboard input state.
            unsafe { SetKeyboardState(self.0.as_ptr()) };
        }
    }
    let bounds = IntRect::new(0, 0, 900, 600);
    let selection = IntRect::new(101, 92, 413, 261);
    let mut editor = Editor::new(
        Source::Desktop(bs_platform::DesktopSnapshot {
            bounds,
            width: 900,
            height: 600,
            rgba: vec![255; 900 * 600 * 4],
        }),
        bounds,
        String::new(),
    );
    editor.image.rect = selection;
    let window = NativeWindow::popup(bounds, WS_EX_NOACTIVATE).unwrap();
    let mut original = [0; 256];
    assert_ne!(unsafe { GetKeyboardState(original.as_mut_ptr()) }, 0);
    let _restore = LocalKeys(original);
    let mut keys = original;
    keys[VK_CONTROL as usize] = 0x80;
    keys[VK_LCONTROL as usize] = 0x80;
    assert_ne!(unsafe { SetKeyboardState(keys.as_ptr()) }, 0);
    for key in [VK_S, VK_T, VK_ESCAPE] {
        assert_ne!(
            unsafe { PostMessageW(window.0, WM_KEYDOWN, key as usize, 0) },
            0
        );
    }
    let mut actions = Vec::new();
    let result = message_loop(
        editor,
        &window,
        Canvas::new(bounds).unwrap(),
        None,
        |action, image, _| {
            assert_eq!(image.rect, selection);
            actions.push(action);
            Ok(if action == Action::Save {
                Export::Cancelled
            } else {
                Export::Done
            })
        },
    )
    .unwrap();
    assert_eq!(actions, [Action::Save, Action::Pin]);
    assert_eq!(result.unwrap().0, Action::Pin);
}

#[test]
fn one_step_overlay_returns_on_drag_or_snap_and_cancels_on_escape_or_right_click() {
    let bounds = IntRect::new(0, 0, 96, 96);
    let start = IntPoint::new(12, 12);
    let snapped = IntRect::new(4, 5, 60, 65);
    let editor = |mode| {
        let mut editor = Editor::new(
            Source::Desktop(bs_platform::DesktopSnapshot {
                bounds,
                width: 96,
                height: 96,
                rgba: vec![255; 96 * 96 * 4],
            }),
            bounds,
            String::new(),
        );
        editor.mode = mode;
        editor
    };
    {
        let (mode, action) = (Mode::SilentOcr, Action::SilentOcr);
        for (end, expected) in [
            (start, snapped),
            (IntPoint::new(50, 60), IntRect::new(12, 12, 38, 48)),
        ] {
            let mut s = editor(mode);
            assert!(matches!(s.release_flow(), Flow::Continue));
            s.drag = Some(Drag::Pending(start, Some(snapped)));
            s.pointer = end;
            s.release();
            assert_eq!(s.image.rect, expected);
            assert!(matches!(s.release_flow(), Flow::Done(found) if found == action));
            assert!(s.toolbar().cells.is_empty());
        }
        for (msg, key) in [(WM_KEYDOWN, VK_ESCAPE as usize), (WM_RBUTTONDOWN, 0)] {
            let s = editor(mode);
            let window = NativeWindow::popup(bounds, WS_EX_NOACTIVATE).unwrap();
            assert_ne!(unsafe { PostMessageW(window.0, msg, key, 0) }, 0);
            let result = message_loop(s, &window, Canvas::new(bounds).unwrap(), None, |_, _, _| {
                panic!("cancel must never export a capture")
            })
            .unwrap();
            assert!(result.is_none());
        }
    }
    let mut normal = editor(Mode::Normal);
    let pin = |s: &Editor, ctrl| {
        s.key_operation(
            VK_T,
            bs_platform::HotkeyModifiers {
                ctrl,
                ..Default::default()
            },
        ) == Some(OverlayOp::Button(Button::Action(Action::Pin)))
    };
    assert!(!pin(&normal, true));
    normal.image.rect = snapped;
    assert!(pin(&normal, true));
    assert!(!pin(&normal, false));
    normal.edit = Some(NativeWindow::popup(bounds, WS_EX_NOACTIVATE).unwrap());
    assert!(!pin(&normal, true));
}
