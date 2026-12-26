use super::*;
use crate::capture::{image, win_text};
use bs_platform::DesktopSnapshot;
use std::{fs, path::PathBuf, sync::Arc, thread, time::Duration};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;

fn point(x: i32, y: i32) -> IntPoint {
    IntPoint::new(x, y)
}

fn item(id: u64, kind: AnnotationKind) -> AnnotationItem {
    AnnotationItem {
        id,
        kind,
        style: AnnotationStyle::default(),
    }
}

#[test]
fn annotation_hit_priority_and_dpi_slop() {
    let region = IntRect::new(0, 0, 700, 440);
    let rect = IntRect::new(30, 50, 140, 100);
    let arrow = item(
        3,
        AnnotationKind::Arrow {
            start: point(220, 100),
            end: point(360, 160),
        },
    );
    let items = [
        item(1, AnnotationKind::Rectangle { rect }),
        item(2, AnnotationKind::Ellipse { rect }),
        arrow,
        item(
            4,
            AnnotationKind::Emoji {
                center: point(30, 50),
                glyph: "⭐".into(),
                size: 30.,
            },
        ),
        item(
            5,
            AnnotationKind::LaidOutText {
                rect: IntRect::new(370, 50, 150, 55),
                text: "Fixture".into(),
                mask_size: (1, 1),
                coverage: [255].into(),
            },
        ),
    ];
    let target = |selected, p, scale| {
        selected_annotation_handle(&items, selected, p, scale)
            .or_else(|| annotation_target(&items, p, region, scale))
            .map(|(item, handle)| (item.id, handle))
    };
    let moved = |id| Some((id, EditHandle::Box(ResizeHandle::Move)));
    assert_eq!(
        target(Some(1), point(33, 51), 1.),
        Some((1, EditHandle::Box(ResizeHandle::TopLeft)))
    );
    assert_eq!(target(None, point(33, 51), 1.), moved(4));
    assert_eq!(target(Some(1), point(85, 50), 1.), moved(2));
    assert_eq!(target(Some(1), point(100, 100), 1.), None);
    assert_eq!(target(None, point(145, 38), 1.), None);
    assert_eq!(target(None, point(145, 38), 2.), None);
    assert_eq!(target(None, point(145, 40), 2.), moved(1));
    assert_eq!(target(None, point(288, 134), 1.), moved(3));
    assert_eq!(target(None, point(288, 135), 1.), None);
    assert_eq!(
        target(None, point(216, 97), 1.),
        Some((3, EditHandle::Endpoint(ArrowEndpoint::Start)))
    );
    assert_eq!(
        target(None, point(365, 162), 1.),
        Some((3, EditHandle::Endpoint(ArrowEndpoint::End)))
    );
    assert_eq!(target(None, point(510, 85), 1.), moved(5));

    let mut filled = items[0].clone();
    filled.style.filled = true;
    assert!(filled.hits_with_slop(point(100, 100), 6., 8.));
}

fn fixture(screen: IntRect) -> Editor {
    let frame = CapturedFrame {
        width: screen.width as _,
        height: screen.height as _,
        rgba: [239, 245, 251, 255].repeat((screen.width * screen.height) as usize),
    };
    let mut editor = Editor::new(Source::Pinned(Arc::new(frame)), screen, String::new());
    editor.image.rect = IntRect::new(30, 60, screen.width - 90, screen.height - 175);
    editor.tool = Some(Tool::Rectangle);
    editor
}

#[test]
fn switching_between_shape_and_text_preserves_both_sizes() {
    let mut e = fixture(IntRect::new(0, 0, 900, 620));
    e.activate(Button::Stroke(4));
    e.activate(Button::Tool(Tool::Text));
    assert_eq!((e.style.stroke_width, e.style.font_size), (4., 22.));
    for (i, size) in [14., 18., 22., 30., 38.].into_iter().enumerate() {
        e.activate(Button::Stroke(i));
        assert_eq!(e.style.font_size, size);
    }
    e.activate(Button::Stroke(1));
    e.activate(Button::Tool(Tool::Arrow));
    assert_eq!(e.style.stroke_width, 12.);
    e.activate(Button::Stroke(0));
    e.activate(Button::Tool(Tool::Ellipse));
    assert_eq!(e.style.stroke_width, 1.);
    e.activate(Button::Tool(Tool::Text));
    assert_eq!((e.style.stroke_width, e.style.font_size), (2., 18.));
}

#[test]
fn freehand_sizes_are_independent_and_do_not_change_text_or_shape_sizes() {
    let mut e = fixture(IntRect::new(0, 0, 900, 620));
    let original = e.style;
    for (tool, index, width) in [(Tool::Brush, 0, 1.), (Tool::Mosaic, 4, 144.)] {
        e.activate(Button::Tool(tool));
        e.activate(Button::Stroke(index));
        let gesture = Gesture {
            tool,
            style: e.style,
            points: vec![point(130, 140)],
            content: String::new(),
        };
        assert_eq!(gesture.item(1).bounds().width as f32, width);
    }
    e.activate(Button::Tool(Tool::Brush));
    assert_eq!(e.style.stroke_width, 1.);
    e.activate(Button::Tool(Tool::Mosaic));
    assert_eq!(e.style.stroke_width, 12.);
    e.activate(Button::Tool(Tool::Rectangle));
    assert_eq!(e.style, original);
}

#[test]
fn overlapping_strokes_draw_until_the_tool_is_toggled_off() {
    let screen = IntRect::new(0, 0, 900, 620);
    let window = NativeWindow::editor(screen).unwrap();
    for tool in [Tool::Brush, Tool::Mosaic] {
        let mut e = fixture(screen);
        e.tool = Some(tool);
        let start = point(180, 160);
        for end in [point(300, 160), point(180, 270)] {
            e.pointer = start;
            e.press(window.0).unwrap();
            assert!(e.item_drag.is_none());
            e.pointer = end;
            e.up(window.0).unwrap();
        }
        assert_eq!(e.image.document.items().len(), 2);
        e.activate(Button::Tool(tool));
        e.pointer = point(260, 160);
        assert_eq!(e.cursor(), IDC_SIZEALL);
        e.press(window.0).unwrap();
        e.pointer = point(260, 200);
        e.up(window.0).unwrap();
        assert_eq!(e.image.document.items()[0].bounds().y, 200);
    }
}

#[test]
fn hollow_shapes_move_from_inside_only_when_not_drawing() {
    let rect = IntRect::new(120, 120, 200, 120);
    for kind in [
        AnnotationKind::Rectangle { rect },
        AnnotationKind::Ellipse { rect },
    ] {
        let mut e = fixture(IntRect::new(0, 0, 900, 620));
        e.image.document.push(item(1, kind));
        e.pointer = point(220, 180);
        assert!(matches!(e.hit(), Hit::Canvas));
        e.tool = None;
        assert!(matches!(
            e.hit(),
            Hit::Annotation(_, EditHandle::Box(ResizeHandle::Move))
        ));
        e.pointer = point(350, 180);
        assert!(matches!(e.hit(), Hit::Canvas));
    }
}

#[test]
fn annotation_drag_history_and_cursor_work_with_an_active_tool() {
    let screen = IntRect::new(0, 0, 940, 630);
    let mut e = fixture(screen);
    let rect = IntRect::new(110, 130, 90, 65);
    let original = item(1, AnnotationKind::Rectangle { rect });
    assert!(e.image.document.push(original.clone()));
    e.next_id = 2;
    let window = NativeWindow::editor(screen).unwrap();
    let press = |e: &mut Editor, p| {
        e.pointer = p;
        e.press(window.0).unwrap();
    };
    let up = |e: &mut Editor, p| {
        e.pointer = p;
        e.up(window.0).unwrap();
    };
    press(&mut e, point(142, 130));
    up(&mut e, point(143, 130));
    assert_eq!(e.selected, Some(1));
    e.history(false);
    assert!(e.image.document.items().is_empty());
    e.history(true);
    e.pointer = point(142, 130);
    assert_eq!(e.cursor(), IDC_SIZEALL);

    press(&mut e, point(142, 130));
    e.pointer = point(350, 270);
    e.motion();
    assert_eq!(e.image.document.items(), std::slice::from_ref(&original));
    assert_ne!(e.preview_doc().items(), e.image.document.items());
    up(&mut e, point(350, 270));
    let moved = e.image.document.items()[0].clone();
    assert_eq!(moved.bounds(), IntRect::new(318, 270, 90, 65));
    e.history(false);
    assert_eq!(e.image.document.items(), &[original]);
    e.history(true);
    assert_eq!(e.image.document.items(), std::slice::from_ref(&moved));

    e.pointer = point(408, 335);
    assert_eq!(e.cursor(), IDC_SIZENWSE);
    press(&mut e, point(408, 335));
    up(&mut e, point(480, 370));
    assert_eq!(
        e.image.document.items()[0].bounds(),
        IntRect::new(318, 270, 162, 100)
    );
    e.history(false);
    assert_eq!(e.image.document.items(), &[moved]);
    e.history(true);
    e.delete_selected();
    assert!(e.image.document.items().is_empty());
    e.history(false);
    assert_eq!(e.image.document.items().len(), 1);
    e.selected = Some(1);
    let exported = e.image.materialize().unwrap().rgba;
    e.selected = None;
    assert_eq!(e.image.materialize().unwrap().rgba, exported);

    press(&mut e, point(350, 305));
    up(&mut e, point(395, 335));
    assert_eq!(
        e.image.document.items().len(),
        2,
        "empty interior can start drawing"
    );
    assert!(!e.image.document.redo(), "a new edit clears redo");
}

#[test]
fn resize_crosses_the_anchor_without_collapsing_and_emoji_stays_square() {
    let area = IntRect::new(0, 0, 530, 350);
    let rect = IntRect::new(100, 100, 30, 30);
    let mut shape = item(1, AnnotationKind::Ellipse { rect });
    shape.resize(ResizeHandle::BottomRight, -30, -30, area);
    assert_eq!(shape.bounds(), IntRect::new(100, 100, 1, 1));

    let mut emoji = item(
        2,
        AnnotationKind::Emoji {
            center: point(115, 115),
            glyph: "⭐".into(),
            size: 30.,
        },
    );
    emoji.resize(ResizeHandle::BottomRight, -55, -41, area);
    assert_eq!(emoji.bounds(), IntRect::new(82, 82, 18, 18));
    assert!(area.contains(point(emoji.bounds().x, emoji.bounds().y)));

    let mut arrow = item(
        3,
        AnnotationKind::Arrow {
            start: point(10, 20),
            end: point(55, 70),
        },
    );
    arrow.adjust_endpoint(ArrowEndpoint::Start, point(-15, 40), area);
    assert!(
        matches!(arrow.kind, AnnotationKind::Arrow { start, end } if start == point(0, 40) && end == point(55, 70))
    );
}

#[test]
fn double_click_reopens_text_in_place_and_editor_owns_delete_keys() {
    use windows_sys::Win32::UI::Controls::EM_SETSEL;
    let screen = IntRect::new(0, 0, 940, 630);
    let mut e = fixture(screen);
    let window = NativeWindow::editor(screen).unwrap();
    e.tool = Some(Tool::Text);
    e.pointer = point(130, 150);
    e.click(window.0).unwrap();
    let write = |hwnd, value: &str| unsafe {
        for unit in value.encode_utf16() {
            SendMessageW(hwnd, WM_CHAR, unit.into(), 1);
        }
    };
    write(e.edit.as_ref().unwrap().0, "Fixture TXT");
    assert!(e.finish_text(true));
    let original = e.image.document.items()[0].clone();

    e.tool = Some(Tool::Arrow);
    e.pointer = point(145, 156);
    e.double_click(window.0).unwrap();
    let child = e.edit.as_ref().unwrap().0;
    assert_eq!(win_text::text(child), "Fixture TXT");
    assert!(
        e.preview_doc().items().is_empty(),
        "old glyphs hidden behind the editor"
    );
    e.delete_selected();
    assert_eq!(e.image.document.items().len(), 1);
    unsafe { SendMessageW(child, EM_SETSEL, 0, 0) };
    unsafe { SendMessageW(child, WM_KEYDOWN, VK_DELETE.into(), 1) };
    unsafe { SendMessageW(child, EM_SETSEL, 1, 1) };
    write(child, "\x08");
    assert_eq!(win_text::text(child), "xture TXT");
    assert!(e.finish_text(true));
    assert_eq!(e.image.document.items().len(), 1);
    assert_eq!(e.image.document.items()[0].id, original.id);
    e.history(false);
    assert_eq!(e.image.document.items(), std::slice::from_ref(&original));

    e.double_click(window.0).unwrap();
    assert!(e.finish_text(true));
    assert_eq!(e.image.document.items(), &[original]);
    e.history(true);
    let AnnotationKind::LaidOutText { text, .. } = &e.image.document.items()[0].kind else {
        panic!("expected native text");
    };
    assert_eq!(text, "xture TXT");
}

#[test]
fn annotation_damage_matches_full_paint_through_move_resize_and_delete() {
    use crate::capture::win_text::Surface;
    let screen = IntRect::new(0, 0, 1140, 690);
    let mut e = fixture(screen);
    let mut arrow = item(
        1,
        AnnotationKind::Arrow {
            start: point(115, 150),
            end: point(285, 205),
        },
    );
    arrow.style.stroke_width = 15.;
    e.image.document.push(arrow);
    e.image.document.push(item(
        2,
        AnnotationKind::Mosaic {
            points: vec![point(259, 180), point(285, 242)],
            stroke_width: 20.,
            block_size: 16,
        },
    ));
    let mut actual = Surface::new(screen.width, screen.height).unwrap();
    let mut reference = Surface::new(screen.width, screen.height).unwrap();
    let mut dirty = Canvas::new(screen).unwrap();
    let mut full = Canvas::new(screen).unwrap();
    let window = NativeWindow::editor(screen).unwrap();
    let mut check = |e: &Editor, step: &str, partial| {
        dirty.paint_test_frame(actual.dc, e, true);
        full.paint_test_frame(reference.dc, e, false);
        for (i, (a, b)) in actual
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(reference.pixels().as_chunks::<4>().0)
            .enumerate()
        {
            let width = screen.width as usize;
            assert_eq!(&a[..3], &b[..3], "{step} at ({}, {})", i % width, i / width);
        }
        if partial {
            assert!(
                !dirty.damage().contains(&screen),
                "{step} should update only damaged rectangles"
            );
        }
    };
    e.pointer = point(400, 400);
    check(&e, "initial", false);
    e.pointer = point(180, 172);
    e.press(window.0).unwrap();
    check(&e, "select", true);
    e.pointer = point(390, 240);
    e.motion();
    check(&e, "move", true);
    e.up(window.0).unwrap();
    e.pointer = point(495, 273);
    e.press(window.0).unwrap();
    e.pointer = point(590, 345);
    e.motion();
    check(&e, "endpoint resize", true);
    e.up(window.0).unwrap();
    e.delete_selected();
    check(&e, "delete", true);
    e.history(false);
    check(&e, "undo delete", true);
}

fn capture_window(hwnd: HWND, area: IntRect) -> CapturedFrame {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(hwnd: HWND, dc: HDC, flags: u32) -> i32;
    }
    let mut surface = win_text::Surface::new(area.width, area.height).unwrap();
    unsafe {
        // Render the visible window into a DIB. Some interactive Windows sessions
        // deny reads from the screen DC even for a window owned by this process.
        assert_ne!(PrintWindow(hwnd, surface.dc, PW_RENDERFULLCONTENT), 0);
        GdiFlush();
    }
    let rgba = surface
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], 255])
        .collect();
    CapturedFrame {
        width: area.width as u32,
        height: area.height as u32,
        rgba,
    }
}

#[test]
#[ignore = "captures the live annotation overlay on the existing Windows desktop"]
fn annotation_desktop_review() {
    bs_platform::enable_per_monitor_dpi_awareness();
    let screen = monitor_bounds(IntRect::new(0, 0, 1, 1), IntRect::default());
    assert!(screen.width >= 980 && screen.height >= 720);
    let area = IntRect::new(screen.x + 20, screen.y + 20, 940, 680);
    let mut e = fixture(area);
    e.image.rect = IntRect::new(30, 60, 850, 445);
    e.image.source = Source::Desktop(DesktopSnapshot {
        bounds: area,
        width: area.width as u32,
        height: area.height as u32,
        rgba: e.image.source.pixels(e.screen),
    });
    let window = NativeWindow::popup(area, 0).unwrap();
    let hwnd = window.0 as usize;
    let dir = std::env::var_os("BABELSNAP_ANNOTATION_REVIEW_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/verify-071"));
    fs::create_dir_all(&dir).unwrap();
    let target = dir.clone();
    let driver = thread::spawn(move || {
        let hwnd = hwnd as HWND;
        let result = std::panic::catch_unwind(|| {
            let wait = || thread::sleep(Duration::from_millis(155));
            let post = |window, msg, key, data| unsafe {
                assert_ne!(PostMessageW(window, msg, key, data), 0);
            };
            let mouse = |msg, x, y| {
                post(
                    hwnd,
                    msg,
                    usize::from(msg != WM_LBUTTONUP),
                    (x | (y << 16)) as isize,
                )
            };
            let click = |x, y| {
                mouse(WM_LBUTTONDOWN, x, y);
                mouse(WM_LBUTTONUP, x, y);
                wait();
            };
            let drag = |x, y, to_x, to_y| {
                mouse(WM_LBUTTONDOWN, x, y);
                for step in 1..=4 {
                    mouse(
                        WM_MOUSEMOVE,
                        x + (to_x - x) * step / 4,
                        y + (to_y - y) * step / 4,
                    );
                    thread::sleep(Duration::from_millis(40));
                }
                mouse(WM_LBUTTONUP, to_x, to_y);
                wait();
            };
            let key = |key: u16| {
                post(hwnd, WM_KEYDOWN, usize::from(key), 0);
                wait();
            };
            let capture = |name: &str| {
                wait();
                assert_eq!(unsafe { DwmFlush() }, 0);
                // Verify the captured rectangle belongs to the fixture window.
                for (x, y) in [(2, 2), (936, 2), (2, 676), (936, 676), (600, 300)] {
                    let under = unsafe {
                        WindowFromPoint(POINT {
                            x: area.x + x,
                            y: area.y + y,
                        })
                    };
                    assert_eq!(unsafe { GetAncestor(under, GA_ROOT) }, hwnd);
                }
                let frame = capture_window(hwnd, area);
                assert_eq!(&frame.rgba[..3], &[119, 122, 125]);
                image::encode(fs::File::create(target.join(name)).unwrap(), &frame).unwrap();
            };
            let text_editor = || {
                let deadline = std::time::Instant::now() + Duration::from_secs(3);
                loop {
                    let child = unsafe { FindWindowExW(hwnd, null_mut(), w!("EDIT"), null()) };
                    if !child.is_null() || std::time::Instant::now() >= deadline {
                        break child;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            };

            wait();
            drag(100, 130, 260, 240);
            key(VK_2);
            drag(320, 125, 490, 230);
            key(VK_4);
            drag(120, 340, 320, 415);
            key(VK_3);
            click(450, 345);
            key(VK_7);
            click(560, 155);
            let child = text_editor();
            assert!(!child.is_null());
            for unit in "Fixture text".encode_utf16() {
                post(child, WM_CHAR, usize::from(unit), 1);
            }
            wait();
            click(180, 363);
            key(VK_1);
            click(150, 130);
            mouse(WM_MOUSEMOVE, 260, 240);
            wait();
            let resize = unsafe { LoadCursorW(null_mut(), IDC_SIZENWSE) };
            assert_eq!(unsafe { GetPropW(hwnd, w!("BS.Cursor")) }, resize);
            capture("01-annotation-selected.png");

            drag(150, 130, 180, 160);
            drag(290, 270, 305, 287);
            drag(320, 415, 365, 444);
            capture("02-annotation-moved-resized.png");

            click(585, 160);
            mouse(WM_LBUTTONDBLCLK, 585, 160);
            mouse(WM_LBUTTONUP, 585, 160);
            wait();
            let child = text_editor();
            assert!(!child.is_null());
            assert_eq!(win_text::text(child), "Fixture text");
            for unit in " edited".encode_utf16() {
                post(child, WM_CHAR, usize::from(unit), 1);
            }
            capture("03-annotation-text-reedit.png");
            click(405, 125);
            key(VK_DELETE);
            click(450, 345);
            key(VK_BACK);
            click(585, 160);
            capture("04-annotation-deleted.png");
            key(VK_RETURN);
        });
        if result.is_err() && unsafe { IsWindow(hwnd) } != 0 {
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
        result
    });
    let canvas = Canvas::new(e.screen).unwrap();
    let result = session(e, window, canvas, None, |_, _, _| Ok(Export::Done));
    if let Err(failure) = driver.join().unwrap() {
        std::panic::resume_unwind(failure);
    }
    let (action, image) = result.unwrap().expect("live overlay closed before export");
    assert_eq!(action, Action::Copy);
    let items = image.document.items();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].bounds(), IntRect::new(130, 160, 175, 127));
    assert!(matches!(items[1].kind, AnnotationKind::Arrow { end, .. } if end == point(365, 444)));
    assert!(
        matches!(&items[2].kind, AnnotationKind::LaidOutText { text, .. } if text == "Fixture text edited")
    );
    let export = image.materialize().unwrap();
    assert_eq!(&export.rgba[..3], &[239, 245, 251]);
    image::encode(
        fs::File::create(dir.join("05-annotation-export.png")).unwrap(),
        &export,
    )
    .unwrap();
}

#[test]
fn pin_4k_sticker_resize_respects_original_image_limit() {
    let original = Arc::new(CapturedFrame {
        width: 3840,
        height: 2160,
        rgba: [242, 245, 248, 255].repeat(3840 * 2160),
    });
    let (area, view, zoom) = editor_viewport(
        IntRect::new(0, 0, 3840, 2160),
        original.width,
        original.height,
        1.,
        false,
    );
    let mut e = Editor::new(Source::Pinned(original.clone()), area, String::new());
    e.image.rect = view;
    e.text_raster_scale = 1. / zoom as f32;
    let bounds = IntRect::new(view.x + 8, view.y + 8, 30, 30);
    let sticker = item(
        1,
        AnnotationKind::Emoji {
            center: point(bounds.x + 15, bounds.y + 15),
            glyph: "⭐".into(),
            size: 30.,
        },
    );
    assert!(e.image.document.push_gesture(sticker.clone()));
    e.selected = Some(sticker.id);
    let window = NativeWindow::editor(area).unwrap();
    e.pointer = point(bounds.right(), bounds.bottom());
    e.press(window.0).unwrap();
    assert!(e.item_drag.is_some());
    e.pointer = point(bounds.x + 1900, bounds.y + 1900);
    e.motion();
    let preview = e.preview_doc();
    let projected = preview.scaled_copy(e.text_raster_scale);
    let AnnotationKind::Emoji { size, .. } = projected.items()[0].kind else {
        unreachable!()
    };
    assert!(
        size <= bs_core::MAX_ANNOTATION_SIZE && size > 2046.,
        "size={size}"
    );
    e.up(window.0).unwrap();
    let output = project_image(&e.image, &original, view, e.text_raster_scale);
    assert_eq!(e.image.document.items(), preview.items());
    validate_projected_image(&output).unwrap();
    let frame = output.materialize().unwrap();
    assert_eq!((frame.width, frame.height), (3840, 2160));
    assert_ne!(frame.rgba, original.rgba);

    let mut oversize = e.image.document.items()[0].clone();
    let AnnotationKind::Emoji { size, .. } = &mut oversize.kind else {
        unreachable!()
    };
    *size = 1900.;
    assert!(e.image.document.update_item(oversize));
    let rejected = project_image(&e.image, &original, view, e.text_raster_scale);
    assert!(validate_projected_image(&rejected).is_err());
}

#[test]
fn empty_shape_click_creates_no_item_or_undo_and_dots_still_draw() {
    let screen = IntRect::new(0, 0, 900, 620);
    let window = NativeWindow::editor(screen).unwrap();
    let start = point(150, 180);
    for tool in [
        Tool::Rectangle,
        Tool::Ellipse,
        Tool::Arrow,
        Tool::Brush,
        Tool::Mosaic,
    ] {
        let mut e = fixture(screen);
        e.tool = Some(tool);
        e.pointer = start;
        e.press(window.0).unwrap();
        e.up(window.0).unwrap();
        if matches!(tool, Tool::Brush | Tool::Mosaic) {
            assert_eq!(e.image.document.items().len(), 1);
            assert_eq!(e.image.document.hit_test(start), Some(1));
            assert!(e.image.document.undo());
        } else {
            assert!(e.image.document.items().is_empty());
            assert!(!e.image.document.can_undo());
            assert!(!e.image.document.undo());

            let invisible = Gesture {
                tool,
                points: vec![start],
                style: e.style,
                content: String::new(),
            }
            .item(1);
            assert!(!invisible.hits(start));
            assert!(selected_annotation_handle(&[invisible], Some(1), start, 1.).is_none());
            e.press(window.0).unwrap();
            assert!(e.item_drag.is_none());
            e.pointer = point(220, 230);
            e.up(window.0).unwrap();
            assert_eq!(
                e.image.document.items()[0].bounds(),
                IntRect::from_points(start, e.pointer)
            );
            assert!(e.image.document.undo());
            assert!(!e.image.document.can_undo());
        }
        assert!(e.image.document.items().is_empty());
    }
}

#[test]
fn sticker_corner_projects_continuously_through_axis_tie_and_flip() {
    use bs_core::ResizeHandle::*;
    let original = item(
        1,
        AnnotationKind::Emoji {
            center: point(165, 165),
            glyph: "⭐".into(),
            size: 30.,
        },
    );
    let area = IntRect::new(0, 0, 600, 600);
    let mut last = 0;
    for dy in 20..=40 {
        let mut resized = original.clone();
        resized.resize(BottomRight, -29, dy, area);
        let r = resized.bounds();
        assert_eq!((r.x, r.y, r.width), (150, 150, r.height));
        if dy > 20 {
            assert!(
                (last..=last + 1).contains(&r.width),
                "{dy}: {last} -> {}",
                r.width
            );
        }
        if dy == 29 {
            assert_eq!(r.width, 30);
        }
        if dy == 30 {
            assert_eq!(r.width, 31);
        }
        last = r.width;
    }
    let mut last = original.bounds();
    for d in 1..=65 {
        let mut resized = original.clone();
        resized.resize(BottomRight, -d, -d, area);
        let r = resized.bounds();
        assert_eq!(r.width, r.height);
        assert!(r.width.abs_diff(last.width) <= 1);
        assert!(r.x.abs_diff(last.x) <= 1 && r.y.abs_diff(last.y) <= 1);
        last = r;
    }

    let mut tiny = original;
    tiny.limit_raster_size(4096.);
    tiny.resize_projected(BottomRight, 10, 10, area, 4096.);
    let AnnotationKind::Emoji { size, .. } = tiny.kind else {
        unreachable!()
    };
    assert_eq!(tiny.bounds().width, 1);
    assert_eq!(size * 4096., bs_core::MAX_ANNOTATION_SIZE);
}

#[test]
fn long_crop_handle_wins_over_annotation_for_cursor_and_press() {
    let screen = IntRect::new(0, 0, 900, 620);
    let window = NativeWindow::editor(screen).unwrap();
    for kind in [
        AnnotationKind::Rectangle {
            rect: IntRect::new(100, 130, 680, 120),
        },
        AnnotationKind::Mosaic {
            points: vec![point(200, 132), point(650, 132)],
            stroke_width: 32.,
            block_size: 8,
        },
    ] {
        let mut e = fixture(screen);
        e.crop_bounds = Some(IntRect::new(30, 60, 810, 430));
        e.image.rect = IntRect::new(30, 130, 810, 330);
        e.pointer = point(435, 132);
        let layer = item(1, kind);
        assert!(layer.hits(e.pointer));
        assert!(e.image.document.push_gesture(layer.clone()));
        assert!(matches!(e.hit(), Hit::Selection(ResizeHandle::Top)));
        assert_eq!(e.cursor(), IDC_SIZENS);
        e.refresh_cursor(window.0);
        let resize = unsafe { LoadCursorW(null_mut(), IDC_SIZENS) };
        assert_eq!(unsafe { GetPropW(window.0, w!("BS.Cursor")) }, resize);
        assert_eq!(
            unsafe { SendMessageW(window.0, WM_SETCURSOR, window.0 as _, HTCLIENT as _) },
            1
        );
        e.press(window.0).unwrap();
        assert!(matches!(
            e.drag,
            Some(Drag::Resize(_, _, ResizeHandle::Top))
        ));
        assert!(e.item_drag.is_none());
        e.pointer.y += 25;
        e.up(window.0).unwrap();
        assert_eq!(e.image.rect.y, 155);
        assert_eq!(e.image.document.items(), &[layer]);
    }
}

#[test]
fn win32_capture_loss_cancels_preview_and_restores_toolbar_and_pixels() {
    let screen = IntRect::new(0, 0, 900, 620);
    let window = NativeWindow::editor(screen).unwrap();
    let other = NativeWindow::editor(screen).unwrap();
    let mut e = fixture(screen);
    let target = item(
        1,
        AnnotationKind::Rectangle {
            rect: IntRect::new(100, 150, 80, 60),
        },
    );
    assert!(e.image.document.push_gesture(target.clone()));
    assert!(e.image.document.undo());
    assert!(e.image.document.redo());
    e.selected = Some(1);
    e.pointer = point(140, 150);
    let mut canvas = Canvas::new(screen).unwrap();
    let mut surface = win_text::Surface::new(screen.width, screen.height).unwrap();
    canvas.paint_test_frame(surface.dc, &e, true);
    unsafe {
        SetPropW(window.0, w!("BS.OverlayInput"), 1usize as HANDLE);
    }
    let cancel = |e: &mut Editor| {
        unsafe {
            SetCapture(other.0);
        }
        let mut msg = MSG::default();
        assert_ne!(
            unsafe {
                PeekMessageW(
                    &mut msg,
                    window.0,
                    POINTER_CANCELLED,
                    POINTER_CANCELLED,
                    PM_REMOVE,
                )
            },
            0
        );
        assert!(e.lost_capture(window.0));
        unsafe {
            ReleaseCapture();
        }
    };

    e.press(window.0).unwrap();
    assert!(e.item_drag.is_some());
    e.pointer = point(240, 220);
    e.motion();
    let old_preview = e.preview_doc().items()[0].bounds();
    assert!(e.dragging());
    assert_ne!(old_preview, target.bounds());
    canvas.paint_test_frame(surface.dc, &e, true);
    cancel(&mut e);
    assert!(!e.dragging());
    assert_eq!(e.preview_doc().items(), std::slice::from_ref(&target));
    assert!(!e.toolbar().main.is_empty());
    e.pointer.x += 10;
    e.motion();
    canvas.paint_test_frame(surface.dc, &e, true);
    assert!(
        canvas
            .damage()
            .iter()
            .any(|area| area.intersect(old_preview).is_some())
    );
    assert!(
        canvas
            .damage()
            .iter()
            .any(|area| area.intersect(target.bounds()).is_some())
    );
    let mut reference = win_text::Surface::new(screen.width, screen.height).unwrap();
    Canvas::new(screen)
        .unwrap()
        .paint_test_frame(reference.dc, &e, false);
    assert!(
        surface
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(reference.pixels().as_chunks::<4>().0)
            .all(|(a, b)| a[..3] == b[..3])
    );
    assert!(e.image.document.undo());
    assert!(!e.image.document.can_undo());

    e.pointer = point(400, 220);
    e.press(window.0).unwrap();
    assert!(e.gesture.is_some());
    e.pointer.x += 30;
    e.pointer.y += 20;
    e.motion();
    cancel(&mut e);
    assert!(e.gesture.is_none());
    assert!(e.image.document.items().is_empty());

    // Keep the test crop below the pinned editor's style row at any DPI.
    let top = e.toolbar().secondary.bottom() + 12;
    let crop = IntRect::new(
        e.image.rect.x,
        top,
        e.image.rect.width,
        e.image.rect.bottom() - top,
    );
    e.image.rect = crop;
    e.crop_bounds = Some(crop);
    e.pointer = point(crop.x + crop.width / 2, crop.y);
    assert!(matches!(e.hit(), Hit::Selection(ResizeHandle::Top)));
    e.press(window.0).unwrap();
    e.pointer.y += 40;
    e.motion();
    assert_ne!(e.image.rect, crop);
    cancel(&mut e);
    assert_eq!(e.image.rect, crop);
}

#[test]
fn keyboard_tool_switch_refreshes_cursor_without_mouse_move() {
    use std::time::Instant;
    let screen = IntRect::new(0, 0, 900, 620);
    let mut e = fixture(screen);
    e.pointer = point(400, 250);
    let window = NativeWindow::editor(screen).unwrap();
    let handle = window.0 as usize;
    let driver = thread::spawn(move || unsafe {
        let hwnd = handle as HWND;
        let deadline = Instant::now() + Duration::from_secs(5);
        let cursor = || GetPropW(hwnd, w!("BS.Cursor"));
        let wait_for = |expected| {
            while cursor() != expected && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            cursor() == expected
        };
        let initialized = wait_for(capture_cursor());
        // Test the transition to I-beam and back, with no mouse messages at all.
        PostMessageW(hwnd, WM_KEYDOWN, VK_7 as _, 0);
        let text = wait_for(LoadCursorW(null_mut(), IDC_IBEAM));
        PostMessageW(hwnd, WM_KEYDOWN, VK_1 as _, 0);
        let rectangle = wait_for(capture_cursor());
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
        (initialized, text, rectangle)
    });
    message_loop(e, &window, Canvas::new(screen).unwrap(), None, |_, _, _| {
        Ok(Export::Done)
    })
    .unwrap();
    assert_eq!(driver.join().unwrap(), (true, true, true));
}
#[test]
fn double_click_long_crop_handle_starts_drag_without_copying() {
    let screen = IntRect::new(0, 0, 900, 620);
    let window = NativeWindow::editor(screen).unwrap();
    let mut e = fixture(screen);
    e.tool = None;
    e.crop_bounds = Some(screen);
    e.image.rect = IntRect::new(0, 130, 900, 330);
    e.pointer = point(435, 132);
    assert!(matches!(e.press(window.0).unwrap(), Flow::Continue));
    assert!(matches!(e.up(window.0).unwrap(), Flow::Continue));

    assert!(matches!(e.double_click(window.0).unwrap(), Flow::Continue));
    assert!(matches!(
        e.drag,
        Some(Drag::Resize(_, _, ResizeHandle::Top))
    ));
    e.pointer.y += 25;
    e.up(window.0).unwrap();
    assert_eq!(e.image.rect, IntRect::new(0, 155, 900, 305));
}

#[test]
fn resizing_cropped_text_from_right_keeps_original_vertical_geometry() {
    let screen = IntRect::new(0, 0, 900, 620);
    let window = NativeWindow::editor(screen).unwrap();
    let mut e = fixture(screen);
    e.crop_bounds = Some(screen);
    e.image.rect = IntRect::new(0, 125, 900, 400);
    let text = item(
        1,
        AnnotationKind::LaidOutText {
            rect: IntRect::new(100, 100, 160, 80),
            text: "Text".into(),
            mask_size: (1, 2),
            coverage: [64, 255].into(),
        },
    );
    assert!(e.image.document.push_gesture(text));
    e.selected = Some(1);
    e.pointer = point(260, 140);
    e.press(window.0).unwrap();
    assert!(matches!(
        e.item_drag.as_ref().map(|drag| drag.handle),
        Some(EditHandle::Box(ResizeHandle::Right))
    ));
    e.pointer.x += 20;
    e.up(window.0).unwrap();
    assert_eq!(
        e.image.document.items()[0].bounds(),
        IntRect::new(100, 100, 180, 80)
    );
    let AnnotationKind::LaidOutText {
        mask_size,
        coverage,
        ..
    } = &e.image.document.items()[0].kind
    else {
        panic!("text disappeared");
    };
    assert_eq!(*mask_size, (1, 2));
    assert_eq!(coverage.as_ref(), &[64, 255]);
}

#[test]
fn cancelled_save_keeps_translated_pixels_and_the_selection() {
    let mut editor = fixture(IntRect::new(0, 0, 900, 620));
    let original = editor.image.rect;
    let frame = CapturedFrame {
        width: original.width as u32,
        height: original.height as u32,
        rgba: [20, 50, 90, 255].repeat((original.width * original.height) as usize),
    };
    let pixels = frame.rgba.as_ptr();
    editor.cache_translation(frame, ReadyText::sample(0));
    assert!(editor.visible_translation().is_some());
    let result = editor.export_visible(Action::Save, None, &mut |_, image, _| {
        assert_eq!(image.translated.as_ref().unwrap().0.rgba.as_ptr(), pixels);
        assert!(image.translated.as_ref().unwrap().1);
        Ok(Export::Cancelled)
    });
    assert!(matches!(result, Ok(Export::Cancelled)));
    assert_eq!(editor.image.rect, original);
    assert_eq!(editor.visible_translation().unwrap().rgba.as_ptr(), pixels);
    assert!(editor.image.translated.is_none());
}

#[test]
fn pin_transfers_both_versions_without_retranslating_or_losing_the_active_side() {
    for show in [true, false] {
        let mut editor = fixture(IntRect::new(0, 0, 900, 620));
        let region = editor.image.rect;
        let frame = CapturedFrame {
            width: region.width as u32,
            height: region.height as u32,
            rgba: [10, 15, 20, 255].repeat((region.width * region.height) as usize),
        };
        let pixels = frame.rgba.as_ptr();
        editor.cache_translation(frame, ReadyText::sample(0));
        editor.set_translation_visible(show);
        let result = editor.export_visible(Action::Pin, None, &mut |_, _, _| Ok(Export::Done));
        assert!(matches!(result, Ok(Export::Done)));
        let (translated, visible) = editor.image.translated.take().unwrap();
        assert_eq!(visible, show);
        assert_eq!(translated.rgba.as_ptr(), pixels);
        assert_ne!(editor.image.materialize().unwrap().rgba, translated.rgba);
    }
}

#[test]
fn selection_capture_loss_preserves_translation_until_changed_release() {
    let screen = IntRect::new(0, 0, 900, 620);
    let window = NativeWindow::editor(screen).unwrap();
    let other = NativeWindow::editor(screen).unwrap();
    let mut e = fixture(screen);
    e.image.source = Source::Desktop(DesktopSnapshot {
        bounds: screen,
        width: screen.width as u32,
        height: screen.height as u32,
        rgba: e.image.source.pixels(screen),
    });
    let original = e.image.rect;
    let frame = CapturedFrame {
        width: original.width as u32,
        height: original.height as u32,
        rgba: [20, 50, 90, 255].repeat((original.width * original.height) as usize),
    };
    let pixels = frame.rgba.as_ptr();
    e.cache_translation(frame, ReadyText::sample(0));
    assert!(e.toggle_cached_translation());
    let edge = point(original.right(), original.y + original.height / 2);
    unsafe { SetPropW(window.0, w!("BS.OverlayInput"), 1usize as HANDLE) };

    e.pointer = edge;
    e.press(window.0).unwrap();
    assert!(matches!(
        e.drag,
        Some(Drag::Resize(_, _, ResizeHandle::Right))
    ));
    e.pointer.x += 24;
    e.motion();
    assert_ne!(e.image.rect, original);
    assert_eq!(e.cached_translation().unwrap().rgba.as_ptr(), pixels);
    unsafe { SetCapture(other.0) };
    let mut msg = MSG::default();
    assert_ne!(
        unsafe {
            PeekMessageW(
                &mut msg,
                window.0,
                POINTER_CANCELLED,
                POINTER_CANCELLED,
                PM_REMOVE,
            )
        },
        0
    );
    assert!(e.lost_capture(window.0));
    unsafe { ReleaseCapture() };
    assert_eq!(e.image.rect, original);
    assert_eq!(e.revision, 0);
    assert!(e.toggle_cached_translation());
    assert_eq!(e.visible_translation().unwrap().rgba.as_ptr(), pixels);
    assert!(e.toggle_cached_translation());

    e.pointer = edge;
    e.press(window.0).unwrap();
    e.pointer.x += 24;
    e.motion();
    e.pointer = edge;
    e.up(window.0).unwrap();
    assert_eq!(e.image.rect, original);
    assert_eq!(e.revision, 0);
    assert_eq!(e.cached_translation().unwrap().rgba.as_ptr(), pixels);

    e.press(window.0).unwrap();
    e.pointer.x += 24;
    e.up(window.0).unwrap();
    assert_eq!(e.image.rect.width, original.width + 24);
    assert_eq!(e.revision, 1);
    assert!(e.cached_translation().is_none());
}
