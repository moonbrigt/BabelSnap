use super::super::win_text::{self, Surface};
use super::*;
use crate::{OcrResultWindow, PinWindow, capture::image};
use bs_capture::CaptureRenderer;
use bs_core::{AnnotationKind, OcrLine, OcrQuad, RgbaColor};
use bs_docs::InPlaceImageRenderer;
use bs_platform::{CapturedFrame, DesktopSnapshot};
use slint::{
    BackendSelector, ComponentHandle, PhysicalSize,
    winit_030::winit::{event_loop::EventLoop, platform::windows::EventLoopBuilderExtWindows},
};
use std::{fs, path::Path, sync::Arc};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_ACTIVECAPTION, DC_ACTIVE, DC_ICON, DC_TEXT, DrawCaption, GdiFlush, GetSysColor,
};

#[path = "ocr_review.rs"]
mod ocr_review;
#[path = "win_text_tests.rs"]
mod text_tests;

const LINES: [(&str, &str, i32, f32); 5] = [
    ("Coastal walking guide", "海岸步行指南", 58, 34.),
    (
        "Follow the path from the harbour to the lighthouse.",
        "从港口沿步道走到灯塔。",
        132,
        21.,
    ),
    (
        "Allow about 45 minutes for the walk.",
        "全程步行约需 45 分钟。",
        172,
        21.,
    ),
    (
        "Check the tide before setting out.",
        "出发前请查看潮汐时间。",
        212,
        21.,
    ),
    ("Map key: walking route", "图例：步行路线", 269, 15.),
];

fn blank(width: u32, height: u32, color: [u8; 4]) -> CapturedFrame {
    CapturedFrame {
        width,
        height,
        rgba: color.repeat(width as usize * height as usize),
    }
}

fn paste(target: &mut CapturedFrame, source: &CapturedFrame, x: i32, y: i32) {
    let stride = target.width as usize * 4;
    for (row, pixels) in source
        .rgba
        .chunks_exact(source.width as usize * 4)
        .enumerate()
    {
        let start = (row + y as usize) * stride + x as usize * 4;
        target.rgba[start..start + pixels.len()].copy_from_slice(pixels);
    }
}

fn sample() -> (CapturedFrame, CapturedFrame) {
    let mut original = blank(656, 312, [251, 252, 252, 255]);
    paste(&mut original, &blank(656, 9, [31, 112, 111, 255]), 0, 0);
    paste(&mut original, &blank(564, 1, [194, 218, 215, 255]), 46, 113);
    let mut doc = AnnotationDocument::default();
    let mut lines = Vec::new();
    for (i, (source, translation, y, size)) in LINES.into_iter().enumerate() {
        assert!(doc.push_gesture(AnnotationItem {
            id: i as u64 + 1,
            kind: AnnotationKind::Text {
                origin: IntPoint::new(46, y),
                text: source.into(),
                font_size: size,
            },
            style: AnnotationStyle {
                color: RgbaColor {
                    r: 29,
                    g: 59,
                    b: 65,
                    a: 255
                },
                ..Default::default()
            },
        }));
        lines.push((
            OcrLine {
                text: source.into(),
                bounds: OcrQuad::from_rect(44., f64::from(y - 3), 565., f64::from(size + 6.)),
                confidence: None,
            },
            translation.into(),
        ));
    }
    CaptureRenderer::render_rgba(original.width, original.height, &mut original.rgba, &doc)
        .unwrap();
    let mut png = Vec::new();
    image::encode(&mut png, &original).unwrap();
    let rendered = InPlaceImageRenderer::render(&png, &lines).unwrap();
    (
        original,
        CapturedFrame {
            width: rendered.width,
            height: rendered.height,
            rgba: rendered.rgba_bytes,
        },
    )
}

fn save(dir: &Path, name: &str, frame: &CapturedFrame) {
    image::encode(fs::File::create(dir.join(name)).unwrap(), frame).unwrap();
}

fn slint_frame(window: &slint::Window) -> CapturedFrame {
    let snapshot = window.take_snapshot().unwrap();
    CapturedFrame {
        width: snapshot.width(),
        height: snapshot.height(),
        rgba: snapshot.as_bytes().to_vec(),
    }
}

fn captioned(window: &NativeWindow, client: &CapturedFrame) -> CapturedFrame {
    let height = unsafe { GetSystemMetrics(SM_CYCAPTION) };
    let area = IntRect::new(0, 0, client.width as i32, height);
    let mut surface = Surface::new(area.width, height).unwrap();
    unsafe {
        fill(surface.dc, area, GetSysColor(COLOR_ACTIVECAPTION));
        assert_ne!(
            DrawCaption(
                window.0,
                surface.dc,
                &rect(area),
                DC_ACTIVE | DC_ICON | DC_TEXT,
            ),
            0
        );
        GdiFlush();
    }
    let mut rgba = surface.pixels().to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    rgba.extend_from_slice(&client.rgba);
    CapturedFrame {
        width: client.width,
        height: client.height + height as u32,
        rgba,
    }
}

#[test]
fn export_review_wechat_pngs() {
    if std::env::var("BABELSNAP_EXPORT_WECHAT_PNG").as_deref() != Ok("1") {
        return;
    }
    let dir = std::env::var_os("BABELSNAP_TRANSLATED_REVIEW_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/review-wechat"));
    fs::create_dir_all(&dir).unwrap();
    let (original, translated) = sample();
    let screen = IntRect::new(0, 0, 1000, 640);
    let region = IntRect::new(172, 114, original.width as _, original.height as _);
    let mut desktop = blank(1000, 640, [221, 234, 234, 255]);
    paste(&mut desktop, &blank(816, 470, [237, 244, 244, 255]), 92, 57);
    paste(&mut desktop, &original, region.x, region.y);
    let window = NativeWindow::popup(screen, 0).unwrap();
    let mut editor = Editor::new(
        Source::Desktop(DesktopSnapshot {
            bounds: screen,
            width: desktop.width,
            height: desktop.height,
            rgba: desktop.rgba,
        }),
        screen,
        String::new(),
    );
    editor.image.rect = region;
    let mut canvas = Canvas::new(screen).unwrap();
    editor.cache_translation(translated, ReadyText::sample(0));
    let toolbar = editor.toolbar();
    let restore = toolbar
        .cells
        .iter()
        .find(|c| c.button == Button::Action(Action::Translate))
        .unwrap();
    assert_eq!(restore.label, "查看原图");
    editor.pointer = IntPoint::new(
        restore.area.x + restore.area.width / 2,
        restore.area.y + restore.area.height / 2,
    );
    canvas.paint(window.0, &editor).unwrap();
    save(
        &dir,
        "01-overlay-in-place-translated.png",
        &canvas.review_frame(),
    );

    assert!(editor.toggle_cached_translation());
    editor.tool = Some(Tool::Text);
    editor.style.font_size = 19.;
    editor.style.color = color(0);
    editor.pointer = IntPoint::new(region.x + 46, region.y + 244);
    editor.click(window.0).unwrap();
    let edit = editor.edit.as_ref().unwrap().0;
    unsafe {
        SetWindowTextW(edit, w!("出发前请查看潮汐时间。\r\n沿海岸步道前往灯塔。"));
    }
    win_text::layout(&mut editor, false).unwrap();
    canvas.paint(window.0, &editor).unwrap();
    let mut text = canvas.review_frame();
    // Composite the EDIT control's native glyph coverage onto the existing desktop pixels.
    let kind = win_text::committed(edit, editor.pointer, 1., None)
        .unwrap()
        .unwrap();
    assert!(
        matches!(&kind, AnnotationKind::LaidOutText { coverage, .. } if coverage.iter().any(|&p| p > 0))
    );
    let mut doc = AnnotationDocument::default();
    assert!(doc.push_gesture(AnnotationItem {
        id: 1,
        style: editor.style,
        kind,
    }));
    CaptureRenderer::render_rgba(text.width, text.height, &mut text.rgba, &doc).unwrap();
    save(&dir, "02-overlay-transparent-text-input.png", &text);

    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(crate::selection::window_attributes)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let ocr = OcrResultWindow::new().unwrap();
    ocr.set_original(image::display(&original));
    ocr.set_source_text(LINES.map(|(source, _, _, _)| source).join("\n\n").into());
    ocr.window().set_size(PhysicalSize::new(1040, 600));
    let ocr_chrome = NativeWindow::editor(IntRect::new(0, 0, 1040, 600)).unwrap();
    unsafe { SetWindowTextW(ocr_chrome.0, w!("提取文字 · BabelSnap")) };
    save(
        &dir,
        "03-ocr-result-window.png",
        &captioned(&ocr_chrome, &slint_frame(ocr.window())),
    );

    let pin = PinWindow::new().unwrap();
    pin.set_photo(image::display(&original));
    pin.set_zoom_label("125%".into());
    pin.window().set_size(PhysicalSize::new(
        original.width * 5 / 4,
        original.height * 5 / 4,
    ));
    save(&dir, "04-pin-window.png", &slint_frame(pin.window()));

    let area = IntRect::new(0, 0, 720, 460);
    let x = (area.width - original.width as i32) / 2;
    let y = 108 + (area.height - 108 - original.height as i32) / 2;
    let mut display = blank(
        area.width as _,
        area.height as _,
        bs_capture::overlay_ui::palette::SHELL,
    );
    paste(&mut display, &original, x, y);
    let window = NativeWindow::editor(area).unwrap();
    let mut editor = Editor::new(Source::Pinned(Arc::new(display)), area, String::new());
    editor.image.rect = IntRect::new(x, y, original.width as _, original.height as _);
    editor.tool = Some(Tool::Rectangle);
    editor.pointer = IntPoint::new(x, y);
    let mut canvas = Canvas::new(area).unwrap();
    canvas.paint(window.0, &editor).unwrap();
    save(
        &dir,
        "05-pin-editor-window.png",
        &captioned(&window, &canvas.review_frame()),
    );
}

#[test]
fn export_polish_windows() {
    use crate::capture::{ocr_window, pin_window, work::RecognizedText};
    use bs_platform::{NativeOcr, PlatformBundle};
    use std::time::Duration;
    if std::env::var_os("BABELSNAP_REVIEW_044").is_none() {
        return;
    }
    bs_platform::enable_per_monitor_dpi_awareness();
    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(crate::selection::window_attributes)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let dir = std::env::var_os("BABELSNAP_REVIEW_FLOATING_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/review-044"));
    fs::create_dir_all(&dir).unwrap();
    let (original, translated) = sample();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let review_translated =
        std::env::var_os("BABELSNAP_REVIEW_FLOATING_DIR").map(|_| (translated.clone(), false));
    let pin = pin_window::open_frames(
        original.clone(),
        review_translated,
        IntPoint::new(180, 150),
        dir.clone(),
        tx.clone(),
    )
    .unwrap();
    if std::env::var_os("BABELSNAP_REVIEW_FLOATING_DIR").is_some() {
        assert!(pin.get_can_switch_frame());
        pin.invoke_translate_image();
        assert!(pin.get_is_translated());
        pin.invoke_translate_image();
        assert!(!pin.get_is_translated());
    }
    let settle = || {
        // Allow the Windows 11 window opening animation to finish before
        // comparing desktop pixels. A DwmFlush alone only waits for one frame.
        slint::Timer::single_shot(Duration::from_millis(900), || {
            slint::quit_event_loop().unwrap()
        });
        slint::run_event_loop_until_quit().unwrap();
    };
    settle();
    if std::env::var_os("BABELSNAP_REVIEW_DPI_ONLY").is_some() {
        pin.invoke_zoom(true);
        assert_eq!(pin.get_zoom_label().as_str(), "110%");
        pin.invoke_reset_zoom();
        assert_eq!(pin.get_zoom_label().as_str(), "100%");
        slint::Timer::single_shot(Duration::from_millis(1300), || {
            slint::quit_event_loop().unwrap()
        });
        slint::run_event_loop_until_quit().unwrap();
    }
    let frame = slint_frame(pin.window());
    let header = (pin.get_header_height() * pin.window().scale_factor()).round() as u32;
    assert_eq!(
        (frame.width, frame.height),
        (original.width, original.height + header)
    );
    let content = &frame.rgba[(frame.width * header * 4) as usize..];
    let different = content
        .as_chunks::<4>()
        .0
        .iter()
        .zip(original.rgba.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    eprintln!(
        "Pin DPI scale {}, header {header}px, differing image pixels {different}",
        pin.window().scale_factor()
    );
    assert_eq!(different, 0, "100% pin must retain every source pixel");
    if std::env::var_os("BABELSNAP_REVIEW_DPI_ONLY").is_some() {
        pin.hide().unwrap();
        return;
    }
    if std::env::var_os("BABELSNAP_REVIEW_DESKTOP").is_some() {
        use bs_platform::ScreenCapturer;
        let hwnd = crate::capture::native::hwnd(pin.window()).unwrap();
        let mut origin = windows_sys::Win32::Foundation::POINT::default();
        assert_ne!(
            unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut origin) },
            0
        );
        unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
        let actual = PlatformBundle
            .capture_region_rgba(IntRect::new(
                origin.x,
                origin.y,
                frame.width as i32,
                frame.height as i32,
            ))
            .unwrap();
        let differences = actual.rgba[(frame.width * header * 4) as usize..]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(original.rgba.as_chunks::<4>().0)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| (i % frame.width as usize, i / frame.width as usize))
            .collect::<Vec<_>>();
        assert!(
            differences.is_empty(),
            "DWM changed {} image pixels, first {:?}",
            differences.len(),
            differences.first()
        );
        save(&dir, "01-pin-wechat-style.png", &actual);
    } else {
        save(&dir, "01-pin-wechat-style.png", &frame);
    }
    save(&dir, "03-translate-smart-font.png", &translated);
    let mut png = Vec::new();
    image::encode(&mut png, &original).unwrap();
    let lines = PlatformBundle.recognize_image(&png, "en-US").unwrap();
    let text = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.to_lowercase().contains("lighthouse"),
        "OCR text: {text}"
    );
    pin.invoke_extract();
    settle();
    assert!(pin.get_busy());
    let Ok(crate::commands::Command::CaptureWork(request)) = rx.try_recv() else {
        panic!("a file pin should request OCR from its own module");
    };
    assert_eq!(request.module(), bs_core::ModuleId::IoTranslate);
    request.disabled();
    settle();
    assert!(!pin.get_busy());
    assert!(pin.get_message().contains("功能中心"));
    pin.invoke_extract();
    settle();
    let Ok(crate::commands::Command::CaptureWork(crate::capture::CaptureWork::Recognize(
        bs_core::ModuleId::IoTranslate,
        _,
        pending,
        _,
    ))) = rx.try_recv()
    else {
        panic!("missing retry");
    };
    pin.invoke_close_pin();
    settle();
    assert!(!pin.window().is_visible() && !pin.get_busy());
    assert!(pending.is_closed());
    let ocr = ocr_window::open(
        original,
        RecognizedText {
            #[cfg(windows)]
            partial: None,
            translation: None,
            trace: Default::default(),
            text,
            lines,
            engine: "Windows 系统原生 OCR".into(),
        },
        tx,
    )
    .unwrap();
    // Exercise the filtered downsampling path at a narrower window size.
    ocr.window().set_size(PhysicalSize::new(1040, 620));
    settle();
    if std::env::var_os("BABELSNAP_REVIEW_DESKTOP").is_some() {
        let hwnd = crate::capture::native::hwnd(ocr.window()).unwrap();
        assert_eq!(
            unsafe { GetForegroundWindow() },
            hwnd,
            "OCR result must be foreground"
        );
        let focus = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        assert!(
            focus == hwnd || unsafe { IsChild(hwnd, focus) } != 0,
            "OCR result must have keyboard focus"
        );
    }
    save(&dir, "02-ocr-crisp-preview.png", &slint_frame(ocr.window()));
    ocr.hide().unwrap();

    if std::env::var_os("BABELSNAP_REVIEW_FLOATING_DIR").is_some() {
        let popup = crate::SelectionPopup::new().unwrap();
        popup.set_cjk_font_family("Microsoft YaHei UI".into());
        popup.set_translation_models(
            std::rc::Rc::new(slint::VecModel::from(vec!["本地模型".into()])).into(),
        );
        popup.set_model_index(0);
        popup.set_source(LINES[1].0.into());
        popup.set_translated(LINES[1].1.into());
        popup.window().set_size(slint::LogicalSize::new(
            popup.get_initial_width(),
            popup.get_content_height(),
        ));
        popup.show().unwrap();
        settle();
        save(&dir, "selection-popup.png", &slint_frame(popup.window()));
        let short = popup.get_content_height();
        popup.set_translated(LINES[1].1.repeat(60).into());
        let long = popup.get_content_height();
        assert!((192.0..long).contains(&short) && long <= 430.);
        popup.hide().unwrap();
    }
}
