use super::*;
use crate::{
    capture::{ocr_window, work::RecognizedText},
    tests::Fixture,
};
use bs_core::{ModuleId, catalog::RAPID_DEFAULT};
use slint::{
    LogicalPosition, LogicalSize, Model,
    platform::{PointerEventButton, WindowEvent},
};
use std::time::Duration;

#[path = "ocr_timing.rs"]
mod timing;

fn settle(ms: u64) {
    slint::Timer::single_shot(Duration::from_millis(ms), || {
        slint::quit_event_loop().unwrap()
    });
    slint::run_event_loop_until_quit().unwrap();
}

// Locate the rendered single-line labels in the fixed 1040 × 600 fixture.
// No hover events are sent while searching for the text.
fn row_centers(window: &slint::Window) -> Vec<f32> {
    let frame = slint_frame(window);
    let dpi = window.scale_factor();
    let px = |logical: f32| (logical * dpi).round() as usize;
    let mut bands: Vec<(usize, usize)> = Vec::new();
    let rows = frame
        .rgba
        .as_chunks::<4>()
        .0
        .chunks_exact(frame.width as usize);
    for (y, row) in rows.enumerate().take(px(390.)).skip(px(65.)) {
        if !row[px(626.)..px(950.)].iter().any(|p| p[0] < 128) {
            continue;
        }
        if let Some((_, end)) = bands.last_mut()
            && y - *end < px(10.)
        {
            *end = y;
        } else {
            bands.push((y, y));
        }
    }
    bands
        .into_iter()
        .map(|(a, b)| (a + b) as f32 / (2. * dpi))
        .collect()
}

pub(super) fn window_pixels(hwnd: HWND) -> CapturedFrame {
    let mut r = RECT::default();
    assert_ne!(unsafe { GetWindowRect(hwnd, &mut r) }, 0);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mut pixels = Surface::new(w, h).unwrap();
    assert_ne!(
        unsafe { windows_sys::Win32::Storage::Xps::PrintWindow(hwnd, pixels.dc, 2) },
        0
    );
    unsafe { GdiFlush() };
    let mut rgba = pixels.pixels().to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    CapturedFrame {
        width: w as u32,
        height: h as u32,
        rgba,
    }
}

fn cursor_evidence(dir: &Path) {
    // USER32 owns cursor composition. Draw the selected handle at native size
    // on both backgrounds, then enlarge those same pixels without filtering.
    let bounds = IntRect::new(100, 100, 440, 150);
    let window = NativeWindow::popup(bounds, WS_EX_TOPMOST).unwrap();
    let surface = Surface::new(bounds.width, bounds.height).unwrap();
    window.show(false);
    let (picture, bitmap) = unsafe {
        set_cursor(window.0, IDC_CROSS);
        SendMessageW(window.0, WM_SETCURSOR, window.0 as usize, HTCLIENT as isize);
        let cursor = GetCursor();
        assert_eq!(cursor, capture_cursor());
        for (x, color) in [(0, 0xffffff), (220, 0)] {
            fill(surface.dc, IntRect::new(x, 0, 220, 150), color);
            assert_ne!(
                DrawIconEx(
                    surface.dc,
                    x + 24,
                    63,
                    cursor,
                    25,
                    25,
                    0,
                    null_mut(),
                    DI_NORMAL
                ),
                0
            );
        }
        SetStretchBltMode(surface.dc, COLORONCOLOR);
        for x in [0, 220] {
            assert_ne!(
                StretchBlt(
                    surface.dc,
                    x + 74,
                    13,
                    125,
                    125,
                    surface.dc,
                    x + 24,
                    63,
                    25,
                    25,
                    SRCCOPY
                ),
                0
            );
        }
        // A native STATIC can print its retained bitmap on non-interactive desktops.
        use windows_sys::Win32::System::SystemServices::SS_BITMAP;
        let picture = CreateWindowExW(
            0,
            w!("STATIC"),
            null(),
            WS_CHILD | WS_VISIBLE | SS_BITMAP,
            0,
            0,
            440,
            150,
            window.0,
            null_mut(),
            null_mut(),
            null_mut(),
        );
        assert!(!picture.is_null());
        let bitmap = CopyImage(
            GetCurrentObject(surface.dc, OBJ_BITMAP as u32),
            IMAGE_BITMAP,
            0,
            0,
            LR_CREATEDIBSECTION,
        );
        assert!(!bitmap.is_null());
        SendMessageW(
            picture,
            STM_SETIMAGE,
            IMAGE_BITMAP as usize,
            bitmap as isize,
        );
        UpdateWindow(window.0);
        GdiFlush();
        (picture, bitmap)
    };
    std::thread::sleep(Duration::from_millis(180));
    let pixels = window_pixels(window.0);
    unsafe {
        let retained = SendMessageW(picture, STM_SETIMAGE, IMAGE_BITMAP as usize, 0) as HBITMAP;
        if !retained.is_null() && retained != bitmap {
            DeleteObject(retained);
        }
        DeleteObject(bitmap);
    }
    assert_eq!(&pixels.rgba[0..3], &[255, 255, 255]);
    assert_eq!(&pixels.rgba[(439 * 4)..(439 * 4 + 3)], &[0, 0, 0]);
    assert!(
        pixels
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[..3] == [24, 24, 27])
    );
    save(dir, "01-capture-black-cursor.png", &pixels);
}

fn source_frame() -> CapturedFrame {
    let mut frame = blank(690, 324, [255, 255, 255, 255]);
    let mut doc = AnnotationDocument::default();
    for (i, (text, y, size)) in [
        ("Component library", 24, 30.),
        ("Downloads: 1.5K", 96, 24.),
        ("ORT_DYLIB_PATH", 126, 24.),
        ("Components, layouts, motion, etc.", 202, 24.),
        ("New skill: extract-taste.", 232, 24.),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(doc.push_gesture(AnnotationItem {
            id: i as u64 + 1,
            kind: AnnotationKind::Text {
                origin: IntPoint::new(28, y),
                text: text.into(),
                font_size: size
            },
            style: AnnotationStyle {
                color: RgbaColor {
                    r: 24,
                    g: 24,
                    b: 27,
                    a: 255
                },
                ..Default::default()
            }
        }));
    }
    CaptureRenderer::render_rgba(frame.width, frame.height, &mut frame.rgba, &doc).unwrap();
    frame
}

async fn import_rapid(fixture: &Fixture, models: std::ffi::OsString) {
    let (commands, mut events, task) = fixture.start();
    commands
        .send(crate::commands::Command::ImportModel(
            bs_core::ModelKind::Ocr,
            models.into(),
        ))
        .unwrap();
    crate::tests::next(&mut events, |event| {
        matches!(event, crate::commands::Event::Notice("rapid-activated"))
    })
    .await;
    commands.send(crate::commands::Command::Stop).unwrap();
    task.await.unwrap();
}

#[test]
fn installed_rapid_window_interactions() {
    let Some(models) = std::env::var_os("BS_REVIEW_058_BASE") else {
        return;
    };
    let sync_review = std::env::var_os("BABELSNAP_REVIEW_060").map(std::path::PathBuf::from);
    let feedback_review =
        std::env::var_os("BABELSNAP_FEEDBACK_REVIEW").map(std::path::PathBuf::from);
    let legacy_review = sync_review.is_none() && feedback_review.is_none();
    let dir = feedback_review
        .clone()
        .or(sync_review.clone())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/review-058"));
    fs::create_dir_all(&dir).unwrap();
    bs_platform::enable_per_monitor_dpi_awareness();
    if legacy_review {
        cursor_evidence(&dir);
    }
    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let frame = source_frame();
    let mut png = Vec::new();
    image::encode(&mut png, &frame).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = Fixture::new(false);
    let result = runtime.block_on(async {
        let mut io = fixture.service.binding(ModuleId::IoTranslate).unwrap();
        io.ocr_model_id = Some("baidu-ocr".into());
        let mut capture = fixture.service.binding(ModuleId::Capture).unwrap();
        capture.ocr_model_id = Some(bs_core::catalog::WINDOWS_NATIVE_OCR.into());
        fixture
            .service
            .settings
            .update_pool(|pool| pool.bind_module(io)?.bind_module(capture))
            .unwrap();
        import_rapid(&fixture, models).await;
        let service = crate::tests::open(&fixture.paths);
        assert_eq!(
            service
                .binding(ModuleId::IoTranslate)
                .unwrap()
                .ocr_model_id
                .as_deref(),
            Some("baidu-ocr")
        );
        // Installation leaves both explicit choices intact until the user selects a package.
        let mut capture = service.binding(ModuleId::Capture).unwrap();
        assert_eq!(
            capture.ocr_model_id.as_deref(),
            Some(bs_core::catalog::WINDOWS_NATIVE_OCR)
        );
        assert_eq!(
            service
                .settings
                .pool()
                .unwrap()
                .asset(RAPID_DEFAULT)
                .unwrap()
                .install_state,
            bs_core::ModelInstallState::Ready
        );
        capture.ocr_model_id = Some(RAPID_DEFAULT.into());
        service.select_module_binding(capture, false).unwrap();
        assert_eq!(
            service
                .binding(ModuleId::IoTranslate)
                .unwrap()
                .ocr_model_id
                .as_deref(),
            Some("baidu-ocr")
        );
        let result = service
            .network()
            .unwrap()
            .ocr
            .recognize(ModuleId::Capture, &png)
            .await
            .unwrap();
        assert_eq!(result.engine_id, RAPID_DEFAULT);
        assert!(result.lines.len() >= 4, "{}", result.full_text);
        result
    });
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ui = ocr_window::open(
        frame,
        RecognizedText {
            #[cfg(windows)]
            partial: None,
            translation: None,
            trace: Default::default(),
            text: result.full_text,
            lines: result.lines,
            engine: result.engine_name,
        },
        tx,
    )
    .unwrap();
    // Install the test sink before dispatching any window events. Only the
    // explicitly armed full-text action can reach the system clipboard.
    let received = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let sink = received.clone();
    let system_copy = std::rc::Rc::new(std::cell::Cell::new(None::<slint::SharedString>));
    let armed = system_copy.clone();
    ocr_window::bind_copy(&ui, move |s| {
        s.clone_into(&mut sink.borrow_mut());
        if let Some(expected) = armed.take() {
            assert_eq!(s, expected.as_str());
            crate::ui_bridge::write_clipboard_text(s).expect("copy OCR fixture to clipboard");
            let matches = crate::ui_bridge::with_clipboard(|c| c.get_text().map(|text| text == s));
            assert!(matches.unwrap(), "system copy did not match OCR fixture");
        }
        true
    });
    let window = ui.window();
    window.set_size(LogicalSize::new(1040., 600.));
    settle(500);
    let hwnd = crate::capture::native::hwnd(window).unwrap();
    let foreground = unsafe { GetForegroundWindow() };
    if !foreground.is_null() {
        assert_eq!(foreground, hwnd);
    }
    assert_eq!(unsafe { GetActiveWindow() }, hwnd);
    let focus = unsafe { GetFocus() };
    assert!(focus == hwnd || unsafe { IsChild(hwnd, focus) } != 0);
    eprintln!(
        "OCR window foreground={foreground:p} active={hwnd:p} focus={focus:p}, scale={}, size={:?}",
        window.scale_factor(),
        window.size()
    );
    assert!(ui.get_comparing());
    assert_eq!(ui.get_engine_label(), "RapidOCR (PP-OCRv6)");
    let hover = |x, y| {
        window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
        settle(25);
    };
    let click = |x, y| {
        hover(x, y);
        let position = LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
        settle(40);
    };
    let centers = row_centers(window);
    assert_eq!(centers.len(), ui.get_rows().row_count());
    let hover_line = |x, y, expected| {
        let started = std::time::Instant::now();
        loop {
            hover(x, y);
            if ui.get_active_line() == expected {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "expected OCR row {expected} at ({x}, {y}), got {}",
                ui.get_active_line()
            );
        }
    };
    hover_line(710., centers[1], 1);
    assert_eq!(ui.get_active_line(), 1);
    let target = ui.get_rows().row_data(1).unwrap();
    click(1000., centers[1]);
    assert_eq!(received.borrow().as_str(), target.text.as_str());
    // The untranslated preview fills the card down to its bottom padding.
    // Anchor there so a taller title cannot shift the probe into a different row.
    const INSET: f32 = 12. + 10.; // outer layout + card padding
    let preview_w = ui.get_preview_width();
    let preview_h = ui.get_preview_height();
    let dpi = window.scale_factor();
    let photo = ui.get_original().size();
    let aspect = photo.width as f32 / photo.height.max(1) as f32;
    let w = preview_w
        .min(preview_h * aspect)
        .min(photo.width as f32 / dpi);
    let h = w / aspect;
    let left = INSET + (preview_w - w) / 2.;
    let top = window.size().height as f32 / dpi - INSET - (preview_h + h) / 2.;
    let hover_box = |i| {
        let row = ui.get_rows().row_data(i).unwrap();
        hover_line(
            left + (row.left + row.w / 2.) * w,
            top + (row.top + row.h / 2.) * h,
            i as i32,
        );
    };
    hover_box(2);
    assert_eq!(ui.get_active_line(), 2);
    hover_box(3);
    assert_eq!(ui.get_active_line(), 3);
    hover_box(1);
    assert_eq!(ui.get_active_line(), 1);
    hover_box(2);
    assert_eq!(ui.get_active_line(), 2);
    hover_line(710., centers[1], 1);
    assert_eq!(ui.get_active_line(), 1);
    if legacy_review {
        save(&dir, "02-ocr-window-line-by-line.png", &window_pixels(hwnd));
    }
    click(974., 38.);
    assert!(!ui.get_comparing() && ui.get_editing());
    if legacy_review {
        save(&dir, "03-ocr-window-full-edit.png", &window_pixels(hwnd));
    }
    let original = ui.get_source_text();
    click(725., 83.);
    let key = |key: slint::platform::Key| {
        window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        settle(20);
    };
    use slint::platform::Key;
    let target_line = original
        .lines()
        .position(|line| line == "ORT_DYLIB_PATH")
        .expect("fixture OCR row");
    key(Key::Home);
    for _ in 0..target_line {
        key(Key::DownArrow);
    }
    key(Key::End);
    key(Key::Backspace);
    let edited = ui.get_source_text();
    assert_eq!(
        edited.as_str(),
        original.replacen("ORT_DYLIB_PATH", "ORT_DYLIB_PAT", 1)
    );
    ui.invoke_copy_all();
    assert_eq!(received.borrow().as_str(), edited.as_str());
    click(905., 38.);
    assert!(ui.get_comparing());
    assert_eq!(ui.get_content(), edited);
    let edited_lines: Vec<_> = edited
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let rows: Vec<_> = ui.get_rows().iter().collect();
    assert_eq!(
        rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
        edited_lines
    );
    // Check the actual ring painted by Slint before and after keyboard navigation.
    let ring_pixels = || {
        let frame = slint_frame(window);
        let stride = frame.width as usize * 4;
        frame
            .rgba
            .chunks_exact(stride)
            .take((55. * dpi) as usize)
            .flat_map(|row| row[(850. * dpi) as usize * 4..].as_chunks::<4>().0.iter())
            .filter(|pixel| pixel[..3] == bs_capture::overlay_ui::palette::ACCENT[..3])
            .count()
    };
    assert_eq!(ring_pixels(), 0);
    key(Key::Tab);
    assert!(ring_pixels() > 0);
    click(905., 38.);
    assert_eq!(ring_pixels(), 0);
    key(Key::Return);
    assert!(ui.get_comparing());
    hover_line(710., centers[2], 2);
    assert_eq!(ui.get_active_line(), 2);
    click(1000., centers[2]);
    assert_eq!(received.borrow().as_str(), "ORT_DYLIB_PAT");
    if feedback_review.is_some() || sync_review.is_some() {
        received.borrow_mut().clear();
        system_copy.set(feedback_review.as_ref().map(|_| edited.clone()));
        click(880., 564.);
        settle(160);
        assert!(system_copy.take().is_none());
        assert_eq!(received.borrow().as_str(), edited.as_str());
        save(&dir, "04-ocr-copy-microfeedback.png", &window_pixels(hwnd));
    }
    if sync_review.is_some() {
        save(&dir, "02-ocr-synced-airy.png", &window_pixels(hwnd));
    }
    ui.invoke_copy_all();
    assert_eq!(received.borrow().as_str(), edited.as_str());
    ui.invoke_translate_text();
    let mut take_request = || {
        let Ok(crate::commands::Command::CaptureWork(crate::capture::CaptureWork::Text(
            _,
            text,
            reply,
            _,
        ))) = rx.try_recv()
        else {
            panic!("missing OCR translation");
        };
        assert_eq!(text, ui.get_source_text().as_str());
        reply
    };
    let disabled = take_request();
    disabled
        .send(Err(crate::controller::AppError::Message("module-disabled")))
        .unwrap();
    settle(80);
    assert!(!ui.get_busy());
    assert!(ui.get_status().contains("功能中心"));
    assert_eq!(ui.get_source_text(), edited.as_str());
    ui.global::<crate::I18n>().set_english(true);
    for error in [
        bs_providers::ProviderError::Network("local fixture".into()),
        bs_providers::ProviderError::NotInstalled("local fixture".into()),
    ] {
        ui.invoke_translate_text();
        let failure = take_request();
        let error = crate::controller::AppError::from(error);
        let explanation = crate::feedback::error(&error, true);
        failure.send(Err(error)).unwrap();
        settle(80);
        assert!(!ui.get_busy());
        assert_eq!(ui.get_source_text(), edited.as_str());
        assert_eq!(ui.get_status(), explanation.as_str());
        assert!(!ui.get_status().contains("local fixture"));
    }
    ui.global::<crate::I18n>().set_english(false);
    ui.invoke_translate_text();
    let cancelled = take_request();
    ui.invoke_cancel();
    // No event-loop turn between pressing Cancel and the worker's delivery.
    assert!(
        cancelled
            .send(Ok(("too late".into(), Default::default())))
            .is_err()
    );
    ui.invoke_translate_text();
    let stale = take_request();
    assert!(ui.get_busy());
    // Real Win32 key repeat belongs to the same press; it must not close the editor after
    // the first Escape has cancelled the pending request.
    for (message, flags) in [
        (WM_KEYDOWN, 1),
        (WM_KEYDOWN, (1 << 30) | 1),
        (WM_KEYUP, (3isize << 30) | 1),
    ] {
        assert_ne!(
            unsafe { PostMessageW(hwnd, message, VK_ESCAPE as usize, flags) },
            0
        );
    }
    settle(100);
    assert!(ui.window().is_visible());
    assert!(!ui.get_busy());
    assert!(stale.is_closed());
    ui.set_editing(true);
    let reduced = edited_lines[1..].join("\n");
    ui.set_source_text(reduced.as_str().into());
    ui.invoke_show_comparison();
    ui.invoke_copy_all();
    assert_eq!(received.borrow().as_str(), reduced);
    assert_eq!(ui.get_rows().row_count(), edited_lines.len() - 1);
    ui.invoke_translate_text();
    let latest = take_request();
    latest
        .send(Ok(("second response".into(), Default::default())))
        .unwrap();
    settle(100);
    assert!(
        stale
            .send(Ok(("old response".into(), Default::default())))
            .is_err()
    );
    settle(50);
    assert!(!ui.get_busy());
    assert!(ui.get_reading_translation());
    assert_eq!(ui.get_content(), "second response");
    assert_eq!(ui.get_source_text(), reduced);
    ocr_window::bind_copy(&ui, |_| false);
    assert!(!ui.invoke_copy_all());
    assert!(ui.get_status().contains("重试"));
    ocr_window::bind_copy(&ui, |text| text == "second response");
    assert!(ui.invoke_copy_all());
    assert_eq!(ui.get_status(), "");
    ui.set_editing(true);
    ui.set_source_text("".into());
    ui.invoke_translate_text();
    assert!(!ui.get_busy() && ui.get_status().contains("请先输入"));
    assert!(rx.try_recv().is_err());
    ui.hide().unwrap();
}
