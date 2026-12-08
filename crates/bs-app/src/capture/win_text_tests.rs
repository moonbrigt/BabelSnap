use super::*;
use windows_sys::Win32::UI::Controls::EM_SETSEL;

/// Drive the native edit control before pumping its posted EN_CHANGE notifications,
/// as happens when an IME commits a whole phrase or several keystrokes are queued.
#[test]
fn native_multiline_annotation() {
    let screen = IntRect::new(0, 0, 900, 520);
    for pinned in [false, true] {
        let frame = blank(900, 520, [255; 4]);
        let (window, source) = if pinned {
            (
                NativeWindow::editor(screen).unwrap(),
                Source::Pinned(Arc::new(frame)),
            )
        } else {
            (
                NativeWindow::popup(screen, 0).unwrap(),
                Source::Desktop(DesktopSnapshot {
                    bounds: screen,
                    width: frame.width,
                    height: frame.height,
                    rgba: frame.rgba,
                }),
            )
        };
        let mut editor = Editor::new(source, screen, String::new());
        editor.image.rect = IntRect::new(80, 60, 700, 320);
        if pinned {
            editor.text_raster_scale = 4.;
        }
        editor.tool = Some(Tool::Text);
        editor.style.font_size = 23.;
        editor.style.color = color(0);
        editor.pointer = IntPoint::new(150, 125);
        editor.click(window.0).unwrap();
        let edit = editor.edit.as_ref().unwrap().0;
        let type_chars = |s: &str, msg| unsafe {
            for unit in s.encode_utf16() {
                SendMessageW(edit, msg, unit as _, 1);
            }
        };
        let update = |editor: &mut Editor| {
            let mut msg = MSG::default();
            assert_ne!(
                unsafe { PeekMessageW(&mut msg, window.0, TEXT_CHANGED, TEXT_CHANGED, PM_REMOVE) },
                0
            );
            win_text::layout(editor, false).unwrap();
            editor.edit_box.unwrap()
        };
        let initial = editor.edit_box.unwrap();
        type_chars("Hello 123", WM_CHAR);
        assert_eq!(
            String::from_utf16_lossy(&win_text::value(edit)),
            "Hello 123"
        );
        let ascii = update(&mut editor);
        assert!(ascii.width > initial.width);
        type_chars("你好世界测试文本", WM_IME_CHAR);
        // DefWindowProcW posts WM_CHAR for WM_IME_CHAR. Dispatch the translated
        // messages exactly as the overlay's normal message loop does.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, edit, WM_CHAR, WM_CHAR, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        assert_eq!(
            String::from_utf16_lossy(&win_text::value(edit)),
            "Hello 123你好世界测试文本"
        );
        assert!(update(&mut editor).width > ascii.width);
        type_chars("\x08", WM_CHAR);
        assert!(String::from_utf16_lossy(&win_text::value(edit)).ends_with("测试文"));
        unsafe {
            SendMessageW(edit, EM_SETSEL, 0, -1);
        }
        type_chars("你好世界 Hello", WM_CHAR);
        let single = update(&mut editor);
        type_chars("\r第二行测试", WM_CHAR);
        let multi = update(&mut editor);
        assert!(multi.height > single.height);
        assert_eq!(
            String::from_utf16_lossy(&win_text::value(edit)),
            "你好世界 Hello\r\n第二行测试"
        );
        let long = "abc".repeat(45);
        type_chars(&long, WM_CHAR);
        let wrapped = update(&mut editor);
        assert!(wrapped.height > multi.height);
        assert!(wrapped.right() <= editor.image.rect.right());
        for _ in 0..long.len() {
            type_chars("\x08", WM_CHAR);
        }
        assert_eq!(update(&mut editor), multi);
        if !pinned && let Some(dir) = std::env::var_os("BABELSNAP_REVIEW_060") {
            window.show(false);
            unsafe {
                InvalidateRect(window.0, null(), 0);
            }
            Canvas::new(screen)
                .unwrap()
                .paint(window.0, &editor)
                .unwrap();
            unsafe {
                RedrawWindow(edit, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
                windows_sys::Win32::Graphics::Dwm::DwmFlush();
            }
            std::thread::sleep(std::time::Duration::from_millis(160));
            save(
                Path::new(&dir),
                "01-text-annotation-multiline.png",
                &ocr_review::window_pixels(window.0),
            );
        }
        editor.finish_text(true);
        let item = &editor.image.document.items()[0];
        let AnnotationKind::LaidOutText { text, rect, .. } = &item.kind else {
            panic!("expected native glyph coverage")
        };
        assert_eq!(text, "你好世界 Hello\n第二行测试");
        if pinned {
            let projected = editor.image.document.scaled_copy(4.);
            let AnnotationKind::LaidOutText {
                rect: full,
                mask_size,
                coverage,
                ..
            } = &projected.items()[0].kind
            else {
                unreachable!()
            };
            assert_eq!(*mask_size, (full.width as u32, full.height as u32));
            let stride = full.width as usize;
            assert!(
                coverage
                    .chunks_exact(stride)
                    .skip(full.height as usize / 2)
                    .any(|row| row[stride / 3..]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|block| block.iter().any(|&p| p != block[0]))),
                "lower line must have source-resolution glyph edges"
            );
        }
        let output = editor.image.materialize().unwrap();
        let colored = |x, y| {
            let i = ((y - editor.image.rect.y) as usize * output.width as usize
                + (x - editor.image.rect.x) as usize)
                * 4;
            output.rgba[i..i + 3] != [255; 3]
        };
        for (y0, y1, min_x) in [
            (0, rect.height / 2, rect.width * 2 / 3),
            (rect.height / 2, rect.height, rect.width / 3),
        ] {
            assert!(
                (rect.y + y0..rect.y + y1)
                    .any(|y| (rect.x + min_x..rect.right()).any(|x| colored(x, y))),
                "last glyphs must be painted on each line"
            );
        }
        // Text pasted below the drawable image must not size a bitmap by the
        // total number of off-image lines. The document still retains the text.
        editor.pointer = IntPoint::new(180, 320);
        editor.click(window.0).unwrap();
        let edit = editor.edit.as_ref().unwrap().0;
        let many = "粘贴整段\r\n".repeat(300);
        unsafe {
            SendMessageW(
                edit,
                windows_sys::Win32::UI::Controls::EM_REPLACESEL,
                1,
                wide(&many).as_ptr() as _,
            );
        }
        assert!(editor.finish_text(true)); // commit before the posted layout notification
        let AnnotationKind::LaidOutText {
            text,
            rect,
            mask_size,
            ..
        } = &editor.image.document.items()[1].kind
        else {
            unreachable!()
        };
        assert_eq!(text.lines().count(), 300);
        assert!(rect.bottom() <= editor.image.rect.bottom());
        assert_eq!(
            mask_size.1,
            (rect.height as f32 * editor.text_raster_scale) as u32
        );
    }
}

/// Run explicitly: these two real editor sessions briefly show native windows.
#[test]
#[ignore = "opens the pin and scroll image editors on Windows"]
fn original_resolution_editor_exports() {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    let area = IntRect::new(40, 40, 900, 600);
    let dpi = monitor_scale(POINT { x: 490, y: 340 });
    for scroll in [false, true] {
        let frame = blank(2400, 1600, [255; 4]);
        let (view, image, scale) = editor_viewport(area, frame.width, frame.height, dpi, scroll);
        let layout = Layout::new(
            image,
            IntRect::new(0, 0, view.width, view.height),
            dpi,
            Options {
                source: SourceKind::Pinned,
                tool: Some(Tool::Text),
                can_undo: false,
                marked: false,
                filled: false,
            },
        );
        let done = layout
            .cells
            .iter()
            .find(|cell| cell.button == Button::Action(Action::Copy))
            .unwrap()
            .area;
        let tid = unsafe { GetCurrentThreadId() };
        let input = std::thread::spawn(move || unsafe {
            let until = Instant::now() + Duration::from_secs(8);
            let mut hwnd = null_mut();
            while Instant::now() < until {
                hwnd = FindWindowExW(
                    null_mut(),
                    hwnd,
                    w!("BabelSnap.Capture"),
                    w!("编辑图片 · BabelSnap"),
                );
                if !hwnd.is_null()
                    && GetWindowThreadProcessId(hwnd, null_mut()) == tid
                    && IsWindowVisible(hwnd) != 0
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            if hwnd.is_null() || GetWindowThreadProcessId(hwnd, null_mut()) != tid {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
                return false;
            }
            let click = |x, y| {
                let pt = ((y as isize) << 16) | x as isize;
                PostMessageW(hwnd, WM_LBUTTONDOWN, 1, pt);
                PostMessageW(hwnd, WM_LBUTTONUP, 0, pt);
            };
            PostMessageW(hwnd, WM_KEYDOWN, VK_7 as _, 0);
            click(image.x + 20, image.y + 20);
            while Instant::now() < until {
                let edit = FindWindowExW(hwnd, null_mut(), w!("EDIT"), null());
                if !edit.is_null() {
                    for unit in "你好世界 Hello\r第二行测试".encode_utf16() {
                        PostMessageW(edit, WM_CHAR, unit as _, 1);
                    }
                    click(done.x + done.width / 2, done.y + done.height / 2);
                    // Close only this test window if the completion button fails.
                    while IsWindow(hwnd) != 0 && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    if IsWindow(hwnd) == 0 {
                        return true;
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            if GetWindowThreadProcessId(hwnd, null_mut()) == tid {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            false
        });
        let directory = tempfile::tempdir().unwrap();
        let result = if scroll {
            edit_scroll(frame, area)
        } else {
            edit_pinned(Source::Pinned(Arc::new(frame)), area, directory.path())
        };
        assert!(input.join().unwrap(), "editor did not complete");
        let (action, image) = result.unwrap().unwrap();
        assert_eq!(action, Action::Copy);
        let AnnotationKind::LaidOutText {
            rect,
            text,
            mask_size,
            ..
        } = &image.document.items()[0].kind
        else {
            unreachable!()
        };
        assert_eq!(text, "你好世界 Hello\n第二行测试");
        assert!(scale < 0.4);
        assert!(rect.width.abs_diff(mask_size.0 as i32) <= 1);
        assert!(rect.height.abs_diff(mask_size.1 as i32) <= 1);
        let output = image.materialize().unwrap();
        assert_eq!((output.width, output.height), (2400, 1600));
        let stride = output.width as usize * 4;
        for mut y in [
            rect.y..rect.y + rect.height / 2,
            rect.y + rect.height / 2..rect.bottom(),
        ] {
            assert!(y.any(|row| {
                let start = row as usize * stride + (rect.x + rect.width / 3) as usize * 4;
                let end = row as usize * stride + rect.right() as usize * 4;
                output.rgba[start..end]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[..3] != [255; 3])
            }));
        }
    }
}
