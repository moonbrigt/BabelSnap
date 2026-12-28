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

#[test]
#[ignore = "opens two Windows Save As dialogs owned by the test"]
fn native_png_dialog_cancels_and_accepts_a_custom_name() {
    exercise_save_dialog(false);
}

#[test]
#[ignore = "opens two Windows log export dialogs owned by the test"]
fn native_log_dialog_cancels_and_accepts_a_custom_name() {
    exercise_save_dialog(true);
}

fn exercise_save_dialog(logs: bool) {
    use std::time::{Duration, Instant};
    unsafe extern "system" fn find_name(child: HWND, data: LPARAM) -> i32 {
        let mut class = [0u16; 32];
        let mut value = [0u16; 64];
        unsafe {
            let count = GetClassNameW(child, class.as_mut_ptr(), class.len() as i32);
            if String::from_utf16_lossy(&class[..count as usize]).eq_ignore_ascii_case("edit") {
                let len = GetWindowTextW(child, value.as_mut_ptr(), value.len() as i32);
                let value = String::from_utf16_lossy(&value[..len as usize]);
                if value == "截图.png" || value.starts_with("BabelSnap-diagnostics-") {
                    *(data as *mut HWND) = child;
                    return 0;
                }
            }
        }
        1
    }
    let dir = tempfile::tempdir().unwrap();
    let window = NativeWindow::editor(IntRect::new(50, 50, 680, 360)).unwrap();
    window.show(true);
    let owner = window.0 as usize;
    for accept in [false, true] {
        let path = dir.path().join(if logs {
            "诊断测试.txt"
        } else {
            "截图测试.png"
        });
        let name = wide(&path.to_string_lossy());
        let driver = std::thread::spawn(move || unsafe {
            let owner = owner as HWND;
            let until = Instant::now() + Duration::from_secs(6);
            let mut sent = false;
            while Instant::now() < until {
                let dialog = GetLastActivePopup(owner);
                if dialog != owner
                    && GetWindow(dialog, GW_OWNER) == owner
                    && IsWindowVisible(dialog) != 0
                {
                    if !accept {
                        PostMessageW(dialog, WM_CLOSE, 0, 0);
                        return;
                    }
                    if !sent {
                        let mut field: HWND = null_mut();
                        EnumChildWindows(
                            dialog,
                            Some(find_name),
                            (&mut field as *mut HWND) as isize,
                        );
                        if !field.is_null() && SetWindowTextW(field, name.as_ptr()) != 0 {
                            PostMessageW(dialog, WM_COMMAND, IDOK as usize, 0);
                            sent = true;
                        }
                    }
                } else if sent {
                    return;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            let dialog = GetLastActivePopup(owner);
            if dialog != owner && GetWindow(dialog, GW_OWNER) == owner {
                PostMessageW(dialog, WM_CLOSE, 0, 0);
            }
            panic!("test-owned dialog did not respond");
        });
        let selected = if logs {
            crate::developer::choose_destination(dir.path(), accept).unwrap()
        } else {
            choose_png_path(window.0, dir.path()).unwrap()
        };
        driver.join().unwrap();
        assert_eq!(selected, accept.then_some(path));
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
                    // The completion button can only act after its toolbar was
                    // actually painted with the selected text tool.
                    PostMessageW(hwnd, WM_PAINT, 0, 0);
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
        let mut copies = 0;
        let result = if scroll {
            edit_scroll(
                frame,
                area,
                directory.path(),
                false,
                Default::default(),
                |frame| {
                    assert_eq!((frame.width, frame.height), (2400, 1600));
                    copies += 1;
                    Ok(())
                },
            )
        } else {
            edit_pinned(
                Source::Pinned(Arc::new(frame)),
                area,
                directory.path(),
                false,
            )
        };
        assert!(input.join().unwrap(), "editor did not complete");
        assert_eq!(copies, usize::from(scroll));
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

#[test]
fn double_click_reedit_preserves_stretched_text_box_and_cropped_anchor() {
    let screen = IntRect::new(0, 0, 900, 520);
    let window = NativeWindow::editor(screen).unwrap();
    for cropped in [false, true] {
        let frame = blank(900, 520, [255; 4]);
        let mut e = Editor::new(Source::Pinned(Arc::new(frame)), screen, String::new());
        e.image.rect = IntRect::new(48, 72, 792, 370);
        e.tool = Some(Tool::Text);
        e.pointer = IntPoint::new(192, 124);
        e.click(window.0).unwrap();
        let child = e.edit.as_ref().unwrap().0;
        unsafe {
            SetWindowTextW(child, w!("Hello wide"));
        }
        assert!(e.finish_text(true));
        let original = e.image.document.items()[0].bounds();
        let id = e.image.document.items()[0].id;
        e.selected = Some(id);
        e.pointer = IntPoint::new(original.right(), original.y + original.height / 2);
        e.press(window.0).unwrap();
        e.pointer.x += 143;
        e.up(window.0).unwrap();
        let stretched = e.image.document.items()[0].bounds();
        assert_eq!(stretched.width, original.width + 143);
        assert_eq!(stretched.x, original.x);
        if cropped {
            e.crop_bounds = Some(e.image.rect);
            let top = stretched.y + stretched.height / 3;
            e.image.rect.height -= top - e.image.rect.y;
            e.image.rect.y = top;
        }
        e.pointer = IntPoint::new(stretched.x + 64, stretched.bottom() - 2);
        e.double_click(window.0).unwrap();
        let child = e.edit.as_ref().unwrap().0;
        if cropped {
            let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
            unsafe {
                assert_ne!(GetWindowRgn(child, region), ERROR);
                let mut clip = RECT::default();
                GetRgnBox(region, &mut clip);
                assert_eq!(
                    clip.top,
                    e.crop_handle_bands(e.scale())[0].bottom() - stretched.y
                );
                DeleteObject(region);
            }
        }
        unsafe {
            SetWindowTextW(child, w!("Hello tide"));
        }
        assert!(e.finish_text(true));
        let edited = &e.image.document.items()[0];
        let AnnotationKind::LaidOutText {
            text,
            rect,
            mask_size,
            coverage,
        } = &edited.kind
        else {
            panic!("text did not commit");
        };
        assert_eq!(text, "Hello tide");
        assert_eq!(*rect, stretched);
        assert_eq!(*mask_size, (original.width as _, original.height as _));
        assert!(coverage.iter().any(|&value| value > 0));
        assert!(e.image.document.undo());
        assert_eq!(e.image.document.items()[0].bounds(), stretched);
    }
}

#[test]
fn inline_reedit_pattern_matches_parent_mosaic_at_every_box_pixel() {
    let screen = IntRect::new(0, 0, 900, 520);
    let mut frame = blank(900, 520, [255; 4]);
    for (i, pixel) in frame.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i % 900, i / 900);
        *pixel = [(x * 3) as u8, (y * 5) as u8, (x * 7 + y * 13) as u8, 255];
    }
    let mut e = Editor::new(Source::Pinned(Arc::new(frame)), screen, String::new());
    e.image.rect = IntRect::new(35, 59, 810, 420);
    let mosaic = bs_core::AnnotationItem {
        id: 50,
        style: AnnotationStyle::default(),
        kind: AnnotationKind::Mosaic {
            points: vec![IntPoint::new(130, 190), IntPoint::new(430, 190)],
            stroke_width: 130.,
            block_size: 17,
        },
    };
    assert!(e.image.document.push_gesture(mosaic));
    let window = NativeWindow::editor(screen).unwrap();
    e.tool = Some(Tool::Text);
    let anchor = IntPoint::new(191, 179);
    e.pointer = IntPoint::new(anchor.x, 310);
    e.click(window.0).unwrap();
    unsafe {
        SetWindowTextW(e.edit.as_ref().unwrap().0, w!("Mosaic backdrop"));
    }
    assert!(e.finish_text(true));
    let text_id = e.image.document.items()[1].id;
    assert!(
        e.image
            .document
            .translate_item(text_id, 0, anchor.y - e.pointer.y)
    );
    e.pointer = anchor;
    let box_rect = e.image.document.items()[1].bounds();
    assert_ne!((box_rect.x - e.image.rect.x) % 17, 0);
    assert_ne!((box_rect.y - e.image.rect.y) % 17, 0);
    e.pointer.x += 20;
    e.double_click(window.0).unwrap();

    let child = e.edit.as_ref().unwrap().0;
    let mut input_bg = Surface::new(box_rect.width, box_rect.height).unwrap();
    let mut parent = Surface::new(screen.width, screen.height).unwrap();
    Canvas::new(screen)
        .unwrap()
        .paint_test_frame(parent.dc, &e, false);
    unsafe {
        let brush = SendMessageW(window.0, WM_CTLCOLOREDIT, input_bg.dc as _, child as _) as HBRUSH;
        assert!(!brush.is_null());
        assert_ne!(
            FillRect(
                input_bg.dc,
                &rect(IntRect::new(0, 0, box_rect.width, box_rect.height)),
                brush
            ),
            0
        );
        GdiFlush();
    }
    let parent = parent.pixels();
    for (y, row) in input_bg
        .pixels()
        .chunks_exact(box_rect.width as usize * 4)
        .enumerate()
    {
        for (x, actual) in row.as_chunks::<4>().0.iter().enumerate() {
            let pixel =
                ((box_rect.y as usize + y) * screen.width as usize + box_rect.x as usize + x) * 4;
            assert_eq!(
                &actual[..3],
                &parent[pixel..pixel + 3],
                "edit pixel ({x}, {y})"
            );
        }
    }
}
#[test]
fn inline_reedit_edit_region_excludes_both_crop_handle_bands() {
    let screen = IntRect::new(0, 0, 900, 520);
    let window = NativeWindow::editor(screen).unwrap();
    let frame = blank(900, 520, [255; 4]);
    let mut e = Editor::new(Source::Pinned(Arc::new(frame)), screen, String::new());
    e.crop_bounds = Some(screen);
    e.image.rect = IntRect::new(0, 125, 900, 100);
    let text = IntRect::new(100, 100, 160, 150);
    assert!(e.image.document.push_gesture(AnnotationItem {
        id: 1,
        style: AnnotationStyle::default(),
        kind: AnnotationKind::LaidOutText {
            rect: text,
            text: "Crop me".into(),
            mask_size: (160, 150),
            coverage: vec![255; 160 * 150].into(),
        },
    }));
    e.pointer = IntPoint::new(140, 175);
    assert!(matches!(e.double_click(window.0).unwrap(), Flow::Continue));
    let child = e.edit.as_ref().unwrap().0;
    let region = win_text::GdiObject(unsafe { CreateRectRgn(0, 0, 0, 0) });
    assert!(!region.0.is_null());
    assert_ne!(unsafe { GetWindowRgn(child, region.0) }, ERROR);
    let in_edit = |y| unsafe { PtInRegion(region.0, e.pointer.x - text.x, y - text.y) != 0 };
    assert!(in_edit(175));
    let outline = e.edit_box.unwrap();
    assert!(
        e.crop_handle_bands(e.scale())
            .iter()
            .all(|band| band.intersect(outline).is_none())
    );
    let mut canvas = Canvas::new(screen).unwrap();
    let surface = Surface::new(screen.width, screen.height).unwrap();
    canvas.paint_test_frame(surface.dc, &e, true);
    let with_outline = canvas.review_frame().rgba;
    e.edit_box = None;
    canvas.paint_test_frame(surface.dc, &e, true);
    let without_outline = canvas.review_frame().rgba;
    e.edit_box = Some(outline);

    assert!(
        with_outline != without_outline,
        "the edit decoration must be painted"
    );
    for band in e.crop_handle_bands(e.scale()) {
        for y in band.y..band.bottom() {
            let start = ((y * screen.width + band.x) * 4) as usize;
            let end = start + band.width as usize * 4;
            let (with, _) = with_outline[start..end].as_chunks::<4>();
            let (without, _) = without_outline[start..end].as_chunks::<4>();
            let decorated_pixels = with
                .iter()
                .zip(without)
                .filter(|(with, without)| with != without)
                .count();
            assert_eq!(
                decorated_pixels, 0,
                "edit decoration on crop handle row {y}"
            );
        }
    }

    let radius = px(6., e.scale());
    for edge in [e.image.rect.y, e.image.rect.bottom()] {
        assert!((edge - radius..=edge + radius).all(|y| !in_edit(y)));
    }
    e.pointer.y = e.image.rect.y + radius;
    assert!(matches!(e.hit(), Hit::Selection(ResizeHandle::Top)));
    assert!(matches!(e.press(window.0).unwrap(), Flow::Continue));
    assert!(e.edit.is_none());
    assert!(matches!(
        e.drag,
        Some(Drag::Resize(_, _, ResizeHandle::Top))
    ));
    e.up(window.0).unwrap();
}
