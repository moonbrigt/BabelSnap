use super::*;
use crate::capture::{Launch, coordinator};

pub fn run(
    (snapshot, surface): (bs_platform::DesktopSnapshot, bs_platform::CaptureSurface),
    launch: Launch,
    mode: Mode,
    english: bool,
    bindings: crate::shortcuts::Bindings,
    service: tokio::sync::mpsc::UnboundedSender<crate::commands::Command>,
    export: impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
) -> Result<Option<(Action, SelectionImage)>> {
    let guard = launch.guard(mode);
    if !guard.is_current() {
        return Ok(None);
    }
    let desktop = snapshot.bounds;
    let mut editor = Editor::new(Source::Desktop(snapshot), desktop, String::new());
    editor.session_guard = Some(guard);
    editor.mode = mode;
    editor.bindings = bindings;
    editor.english = english;
    editor.candidates = bs_platform::capture_window_candidates(desktop);
    launch.trace.step(Stage::WindowCandidates);
    editor.first_frame = Some(launch.trace);
    editor.early = launch.early;
    let window = NativeWindow::popup(desktop, 0)?;
    session(
        editor,
        window,
        Canvas::with_surface(desktop, surface)?,
        (mode == Mode::Normal).then_some(service),
        export,
    )
}
pub(super) fn session(
    mut s: Editor,
    window: NativeWindow,
    canvas: Canvas,
    service: Option<tokio::sync::mpsc::UnboundedSender<crate::commands::Command>>,
    export: impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
) -> Result<Option<(Action, SelectionImage)>> {
    let hwnd = window.0;
    let restore_focus = s.mode != Mode::Normal;
    let previous = unsafe { GetForegroundWindow() };
    if !s.current() {
        return Ok(None);
    }
    if !s.editing_image() {
        // Refresh once after allocation. Subsequent frames derive all geometry
        // and samples from the same queued mouse coordinate.
        if let Some(p) = bs_platform::cursor_position() {
            s.pointer = IntPoint::new(p.x - s.desktop.x, p.y - s.desktop.y);
        }
        unsafe {
            SetPropW(hwnd, w!("BS.DesktopOverlay"), 1usize as HANDLE);
        }
    }
    if let Some(input) = &s.early
        && !input.prepare(hwnd)?
    {
        return Ok(None);
    }
    window.show(true);
    if let Some(input) = &s.early {
        input.shown();
    }
    unsafe {
        SetFocus(hwnd);
        InvalidateRect(hwnd, null(), 0);
    }
    let result = message_loop(s, &window, canvas, service, export);
    if restore_focus && !previous.is_null() && unsafe { GetForegroundWindow() } == hwnd {
        unsafe {
            SetForegroundWindow(previous);
        }
    }
    result
}

/// The standalone editor works in display coordinates. Only committed gestures are
/// projected back onto the original resolution, so opening it never resamples an export.
pub fn edit_pinned(
    source: Source,
    area: IntRect,
    directory: &std::path::Path,
    english: bool,
) -> Result<Option<(Action, SelectionImage)>> {
    let Source::Pinned(original) = source else {
        return Err("缺少待编辑图像".into());
    };
    edit_image(original, area, directory, false, english, None, |_| Ok(()))
}

pub fn edit_scroll(
    frame: CapturedFrame,
    area: IntRect,
    directory: &std::path::Path,
    english: bool,
    guard: coordinator::SessionGuard,
    copy: impl FnMut(&CapturedFrame) -> Result<()>,
) -> Result<Option<(Action, SelectionImage)>> {
    if !guard.is_current() {
        return Ok(None);
    }
    edit_image(
        std::sync::Arc::new(frame),
        area,
        directory,
        true,
        english,
        Some(guard),
        copy,
    )
}

pub(super) fn editor_viewport(
    area: IntRect,
    source_width: u32,
    source_height: u32,
    dpi: f32,
    crop: bool,
) -> (IntRect, IntRect, f64) {
    let max_w = (area.width - px(32., dpi)).max(1);
    let max_h = (area.height - px(68., dpi)).max(1);
    let toolbar = px(if crop { 144. } else { 108. }, dpi).min(max_h - 1);
    let zoom = (f64::from((max_w - px(24., dpi)).max(1)) / f64::from(source_width))
        .min(f64::from((max_h - toolbar - px(24., dpi)).max(1)) / f64::from(source_height))
        .min(1.);
    let w = (f64::from(source_width) * zoom).round().max(1.) as i32;
    let h = (f64::from(source_height) * zoom).round().max(1.) as i32;
    let width = (w + px(24., dpi)).max(px(680., dpi)).min(max_w);
    let height = (h + toolbar + px(24., dpi)).max(px(360., dpi)).min(max_h);
    let area = IntRect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let image_rect = IntRect::new((width - w) / 2, toolbar + (height - toolbar - h) / 2, w, h);
    (area, image_rect, zoom)
}

fn edit_image(
    original: std::sync::Arc<CapturedFrame>,
    area: IntRect,
    directory: &std::path::Path,
    crop: bool,
    english: bool,
    session_guard: Option<coordinator::SessionGuard>,
    mut copy_scroll: impl FnMut(&CapturedFrame) -> Result<()>,
) -> Result<Option<(Action, SelectionImage)>> {
    let dpi = monitor_scale(POINT {
        x: area.x + area.width / 2,
        y: area.y + area.height / 2,
    });
    let (area, image_rect, zoom) =
        editor_viewport(area, original.width, original.height, dpi, crop);
    let (width, height) = (area.width, area.height);
    let (w, h) = (image_rect.width, image_rect.height);
    let mut pixels =
        bs_capture::overlay_ui::palette::SHELL.repeat(width as usize * height as usize);
    for y in 0..h {
        let sy = y as usize * original.height as usize / h as usize;
        for x in 0..w {
            let src = (sy * original.width as usize
                + x as usize * original.width as usize / w as usize)
                * 4;
            let dst =
                ((image_rect.y + y) as usize * width as usize + (image_rect.x + x) as usize) * 4;
            pixels[dst..dst + 4].copy_from_slice(&original.rgba[src..src + 4]);
        }
    }
    let display = bs_platform::CapturedFrame {
        width: width as _,
        height: height as _,
        rgba: pixels,
    };
    let mut editor = Editor::new(
        Source::Pinned(std::sync::Arc::new(display)),
        area,
        String::new(),
    );
    editor.image.rect = image_rect;
    editor.session_guard = session_guard;
    editor.english = english;
    editor.text_raster_scale = 1. / zoom as f32;
    editor.tool = Some(Tool::Rectangle);
    if crop {
        editor.crop_bounds = Some(image_rect);
    }
    let project =
        |image: &SelectionImage| project_image(image, &original, image_rect, 1. / zoom as f32);
    let result = session(
        editor,
        NativeWindow::editor(area)?,
        Canvas::new(area)?,
        None,
        |action, image, _| {
            let mut projected = project(image);
            validate_projected_image(&projected)?;
            let check_session = || {
                if session_guard.is_some_and(|guard| !guard.is_current()) {
                    return Err("截图已关闭".to_string());
                }
                Ok(())
            };
            if action == Action::Save
                && save_png_as(directory, |out| {
                    check_session()?;
                    projected.write(out)?;
                    check_session()
                })?
                .is_none()
            {
                return Ok(Export::Cancelled);
            }
            // Commit before closing the editor. A clipboard failure leaves
            // the annotations and crop open, so the user can retry or save.
            if session_guard.is_some() && action == Action::Copy {
                let frame = projected.materialize()?;
                check_session()?;
                copy_scroll(&frame)?;
            }
            Ok(Export::Done)
        },
    )?;
    Ok(result.map(|(a, image)| (a, project(&image))))
}

pub(super) fn project_image(
    image: &SelectionImage,
    original: &std::sync::Arc<CapturedFrame>,
    viewport: IntRect,
    scale: f32,
) -> SelectionImage {
    let row = |y: i32| {
        (i64::from(y - viewport.y) * i64::from(original.height) / i64::from(viewport.height)) as i32
    };
    let top = row(image.rect.y);
    let bottom = row(image.rect.bottom()).max(top + 1);
    SelectionImage {
        rect: IntRect::new(0, top, original.width as _, bottom - top),
        source: Source::Pinned(original.clone()),
        translated: None,
        document: image
            .document
            .offset_copy(-viewport.x, -viewport.y)
            .scaled_copy(scale),
    }
}

pub(super) fn validate_projected_image(image: &SelectionImage) -> Result<()> {
    bs_capture::CaptureRenderer::validate_annotations(&image.document).map_err(|e| e.to_string())
}
