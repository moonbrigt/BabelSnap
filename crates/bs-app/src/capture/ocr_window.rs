use super::{CaptureWork, Result, image, work::RecognizedText};
use crate::{I18n, OcrResultWindow, commands::Command, view_model::tr};
#[cfg(not(windows))]
use bs_docs::ImageTranslationResult;
use bs_platform::CapturedFrame;
use slint::{ComponentHandle, Model};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

#[cfg(windows)]
pub(super) fn open_review(
    original: std::sync::Arc<CapturedFrame>,
    review: &super::overlay_jobs::ReadyText,
    module: bs_core::ModuleId,
    sender: UnboundedSender<Command>,
    english: bool,
) -> Result<OcrResultWindow> {
    review.submitted.verify(english)?;
    let ui = open_shared(original, &review.text, module, sender)?;
    ui.global::<I18n>().set_english(english);
    // The full-translation window otherwise assumes some lines did not fit.
    if review.omitted_blocks == Some(0) {
        ui.set_status(tr(english, "翻译完成", "Translation complete").into());
    }
    Ok(ui)
}

#[cfg(windows)]
pub(super) fn open_with_pin(
    frame: CapturedFrame,
    review: super::overlay_jobs::ReadyText,
    origin: bs_core::IntPoint,
    directory: std::path::PathBuf,
    sender: UnboundedSender<Command>,
    english: bool,
) -> Result<OcrResultWindow> {
    let original = std::sync::Arc::new(frame);
    let ui = open_review(
        original.clone(),
        &review,
        bs_core::ModuleId::Capture,
        sender.clone(),
        english,
    )?;
    let Some(partial) = review.text.partial.clone() else {
        return Ok(ui);
    };
    let weak = ui.as_weak();
    ui.set_can_pin_partial(true);
    let owner = ui.as_weak();
    ui.on_discard_partial(move || {
        if let Some(ui) = owner.upgrade() {
            // Free the old full-resolution buffer as soon as the text changes.
            ui.on_pin_partial(|| {});
        }
    });
    ui.on_pin_partial(move || {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_can_pin_partial() || ui.get_busy() {
            return;
        }
        let english = ui.global::<I18n>().get_english();
        match super::pin_window::open_for(
            bs_core::ModuleId::Capture,
            (*original).clone(),
            Some(((*partial).clone(), true)),
            None,
            origin,
            directory.clone(),
            sender.clone(),
        ) {
            Ok(pin) => pin.global::<I18n>().set_english(english),
            Err(error) => ui.set_status(error.into()),
        }
    });
    Ok(ui)
}

#[cfg(any(not(windows), test))]
pub fn open(
    frame: CapturedFrame,
    result: RecognizedText,
    sender: UnboundedSender<Command>,
) -> Result<OcrResultWindow> {
    open_for(frame, result, bs_core::ModuleId::Capture, sender)
}

pub(crate) fn open_for(
    frame: CapturedFrame,
    result: RecognizedText,
    module: bs_core::ModuleId,
    sender: UnboundedSender<Command>,
) -> Result<OcrResultWindow> {
    open_shared(frame.into(), &result, module, sender)
}

pub(super) fn open_shared(
    frame: std::sync::Arc<CapturedFrame>,
    result: &RecognizedText,
    module: bs_core::ModuleId,
    sender: UnboundedSender<Command>,
) -> Result<OcrResultWindow> {
    let ui = crate::desktop::auxiliary_window(OcrResultWindow::new).map_err(|e| e.to_string())?;
    ui.set_original(image::display(&frame));
    let rows: Vec<_> = result
        .lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let (x, y, w, h) = line.bounds.bounding_rect();
            let (fw, fh) = (f64::from(frame.width), f64::from(frame.height));
            let (left, top, right, bottom) = (
                (x / fw).clamp(0., 1.),
                (y / fh).clamp(0., 1.),
                ((x + w) / fw).clamp(0., 1.),
                ((y + h) / fh).clamp(0., 1.),
            );
            crate::OcrRow {
                text: line.text.as_str().into(),
                left: left as _,
                top: top as _,
                w: (right - left) as _,
                h: (bottom - top) as _,
                paragraph: i > 0 && bs_core::paragraph_before(&result.lines[i - 1], line),
            }
        })
        .collect();
    if !rows.is_empty()
        && result.lines.iter().all(|line| !line.bounds.estimated)
        && rows.iter().all(|row| row.w > 0. && row.h > 0.)
    {
        bind_rows(&ui, rows);
    }
    if let Some(translation) = &result.translation {
        ui.set_text_only(result.text.is_empty());
        ui.set_full_translation(true);
        ui.set_translated_text(translation.as_str().into());
        ui.set_reading_translation(true);
    }
    ui.set_source_text(result.text.as_str().into());
    #[cfg(windows)]
    {
        ui.set_native_preview(true);
        if !result.engine.is_empty() {
            ui.set_engine_label(engine_label(&result.engine).into());
        }
    }
    bind_copy(&ui, |text| {
        crate::ui_bridge::write_clipboard_text(text).is_ok()
    });
    bind_translation(&ui, module, sender);
    bind_events(
        &ui,
        #[cfg(windows)]
        frame,
    );
    ui.show().map_err(|e| e.to_string())?;
    result.trace.step(if ui.get_full_translation() {
        bs_platform::diagnostics::Stage::ImageDelivered
    } else {
        bs_platform::diagnostics::Stage::OcrEditable
    });
    Ok(ui)
}

fn bind_translation(
    ui: &OcrResultWindow,
    module: bs_core::ModuleId,
    sender: UnboundedSender<Command>,
) {
    // Each OCR window owns its request. Aborting the local receiver also wakes reply.closed()
    // on the service, without affecting another open result or the editor's contents.
    let pending = super::work::WindowTask::default();
    let cancel = pending.clone();
    let weak = ui.as_weak();
    ui.on_cancel(move || {
        cancel.cancel();
        if let Some(ui) = weak.upgrade()
            && ui.get_busy()
        {
            ui.set_busy(false);
            ui.set_status(
                tr(
                    ui.global::<I18n>().get_english(),
                    "已取消，可重试",
                    "Cancelled. Retry when ready.",
                )
                .into(),
            );
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_cancel();
        }
        #[cfg(windows)]
        super::coordinator::schedule_tray_trim();
        slint::CloseRequestResponse::HideWindow
    });
    let weak = ui.as_weak();
    ui.on_translate_text(move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_invalidate_partial();
            ui.invoke_cancel();
            let english = ui.global::<I18n>().get_english();
            let source = ui.get_source_text();
            if source.trim().is_empty() {
                ui.set_status(
                    tr(english, "请先输入要翻译的文字", "Enter text to translate.").into(),
                );
                return;
            }
            let unavailable = tr(
                english,
                "翻译服务已关闭，请重启应用",
                "Translation service stopped. Restart the app.",
            );
            let (tx, rx) = oneshot::channel();
            let submitted = super::work::Submission::default();
            if sender
                .send(Command::CaptureWork(CaptureWork::Text(
                    module,
                    source.to_string(),
                    tx,
                    submitted.clone(),
                )))
                .is_err()
            {
                ui.set_status(unavailable.into());
                return;
            }
            ui.set_busy(true);
            ui.set_status(tr(english, "正在翻译…", "Translating…").into());
            let weak = ui.as_weak();
            let job = pending.start(async move {
                let result = rx.await;
                if let Some(ui) = weak.upgrade() {
                    ui.set_busy(false);
                    if let Err(message) = submitted.verify(english) {
                        ui.set_status(message.into());
                        return;
                    }
                    if ui.get_source_text() != source {
                        ui.set_status(
                            tr(
                                english,
                                "原文已修改，请重新翻译",
                                "Source changed. Translate again.",
                            )
                            .into(),
                        );
                        return;
                    }
                    match result {
                        Ok(Ok((text, trace))) => {
                            ui.set_translated_text(text.into());
                            ui.set_reading_translation(true);
                            ui.set_status(tr(english, "翻译完成", "Translation complete").into());
                            trace.step(bs_platform::diagnostics::Stage::OcrTranslateDelivered);
                        }
                        Ok(Err(e)) => ui.set_status(crate::feedback::error(&e, english).into()),
                        Err(_) => ui.set_status(unavailable.into()),
                    }
                }
            });
            if job.is_err() {
                ui.set_busy(false);
                ui.set_status(unavailable.into());
            }
        }
    });
}
fn bind_rows(ui: &OcrResultWindow, rows: Vec<crate::OcrRow>) {
    ui.set_line_comparison_available(true);
    ui.set_rows(std::rc::Rc::new(slint::VecModel::from(rows)).into());
    let weak = ui.as_weak();
    ui.on_sync_rows(move || {
        if let Some(ui) = weak.upgrade() {
            let previous: Vec<_> = ui.get_rows().iter().collect();
            let rows = edited_rows(&ui.get_source_text(), &previous);
            ui.set_rows(std::rc::Rc::new(slint::VecModel::from(rows)).into());
        }
    });
}

fn edited_rows(text: &str, previous: &[crate::OcrRow]) -> Vec<crate::OcrRow> {
    let lines: Vec<_> = text
        .lines()
        .enumerate()
        .filter(|(_, s)| !s.trim().is_empty())
        .collect();
    let previous_text: Vec<_> = previous.iter().map(|row| row.text.as_str()).collect();
    let edited: Vec<_> = lines.iter().map(|&(_, text)| text).collect();
    let matches = row_matches(&previous_text, &edited);
    lines
        .iter()
        .enumerate()
        .map(|(i, &(number, line))| {
            let original = matches[i].map(|j| &previous[j]);
            crate::OcrRow {
                text: line.into(),
                paragraph: i > 0 && number > lines[i - 1].0 + 1,
                ..original.cloned().unwrap_or_default()
            }
        })
        .collect()
}

// For pure insertions/deletions, compare earliest and latest possible ordered
// matches. A repeated label keeps its box only when both alignments agree.
fn ordered_matches(short: &[&str], long: &[&str]) -> Option<Vec<Option<usize>>> {
    let mut forward = long.iter().enumerate();
    let mut matches: Vec<_> = short
        .iter()
        .map(|line| {
            forward
                .find(|(_, other)| *other == line)
                .map(|(i, _)| Some(i))
        })
        .collect::<Option<_>>()?;
    let mut backward = long.iter().enumerate().rev();
    for (slot, line) in matches.iter_mut().zip(short).rev() {
        let (latest, _) = backward.find(|(_, other)| *other == line)?;
        if *slot != Some(latest) {
            *slot = None;
        }
    }
    Some(matches)
}

fn row_matches(old: &[&str], new: &[&str]) -> Vec<Option<usize>> {
    if old.len() == new.len() {
        return (0..old.len()).map(Some).collect();
    }
    if new.len() < old.len() {
        if let Some(indices) = ordered_matches(new, old) {
            return indices;
        }
    } else if let Some(indices) = ordered_matches(old, new) {
        let mut matched = vec![None; new.len()];
        for (old_index, new_index) in indices.into_iter().enumerate() {
            if let Some(i) = new_index {
                matched[i] = Some(old_index);
            }
        }
        return matched;
    }
    // Mixed structural and textual edits: unchanged unique labels remain reliable.
    fn unique<'a>(lines: &[&'a str]) -> std::collections::HashMap<&'a str, Option<usize>> {
        let mut indices = std::collections::HashMap::new();
        for (i, &line) in lines.iter().enumerate() {
            indices
                .entry(line)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(i));
        }
        indices
    }
    let before = unique(old);
    let after = unique(new);
    new.iter()
        .map(|line| after[line].and(before.get(line).copied().flatten()))
        .collect()
}

pub(super) fn bind_copy(ui: &OcrResultWindow, write: impl Fn(&str) -> bool + Clone + 'static) {
    let weak = ui.as_weak();
    let copy = move |line: Option<slint::SharedString>| {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        let text = line.unwrap_or_else(|| ui.get_content());
        let warning = tr(
            ui.global::<I18n>().get_english(),
            "剪贴板正忙，请重试",
            "Clipboard busy. Try again.",
        );
        if text.is_empty() {
            return false;
        }
        if write(&text) {
            if ui.get_status() == warning {
                ui.set_status("".into());
            }
            true
        } else {
            ui.set_status(warning.into());
            false
        }
    };
    let copy_line = copy.clone();
    ui.on_copy_line(move |text| copy_line(Some(text)));
    ui.on_copy_all(move || copy(None));
}

#[cfg(not(windows))]
pub fn translated(r: ImageTranslationResult, english: bool) -> Result<()> {
    let ui = crate::desktop::auxiliary_window(OcrResultWindow::new).map_err(|e| e.to_string())?;
    ui.global::<I18n>().set_english(english);
    ui.set_has_translation(true);
    ui.set_original(image::display(&CapturedFrame {
        width: r.original_width,
        height: r.original_height,
        rgba: r.original_rgba,
    }));
    ui.set_translated(image::display(&CapturedFrame {
        width: r.translated_width,
        height: r.translated_height,
        rgba: r.translated_rgba,
    }));
    bind_events(&ui);
    ui.show().map_err(|e| e.to_string())
}

#[cfg(windows)]
fn engine_label(name: &str) -> &str {
    match name {
        bs_core::catalog::WINDOWS_NATIVE_OCR_NAME => "Windows 原生 OCR",
        "RapidOCR 本地离线 (PP-OCRv6)" => "RapidOCR (PP-OCRv6)",
        "RapidOCR 高精度版 (PP-OCRv6 medium)" => "RapidOCR (PP-OCRv6 medium)",
        "RapidOCR 服务端版 (PP-OCRv5 server)" | "RapidOCR 旗舰服务端版 (PP-OCRv5 server)" => {
            "RapidOCR (PP-OCRv5 server)"
        }
        _ => name,
    }
}

#[cfg(windows)]
fn update_preview(ui: &OcrResultWindow, frame: &CapturedFrame) {
    let dpi = ui.window().scale_factor();
    let size = |n: f32| (n * dpi).round() as u32;
    let (max_w, max_h) = (size(ui.get_preview_width()), size(ui.get_preview_height()));
    let scale =
        (f64::from(max_w) / f64::from(frame.width)).min(f64::from(max_h) / f64::from(frame.height));
    if scale == 0.0 {
        return;
    }
    let preview = if scale < 1.0 {
        let (width, height) = (
            (f64::from(frame.width) * scale).round().max(1.) as u32,
            (f64::from(frame.height) * scale).round().max(1.) as u32,
        );
        if let Some(rgba) = bs_docs::InPlaceImageRenderer::resize_preview_rgba(
            &frame.rgba,
            frame.width,
            frame.height,
            width,
            height,
        ) {
            image::display(&CapturedFrame {
                width,
                height,
                rgba,
            })
        } else {
            image::display(frame)
        }
    } else {
        image::display(frame)
    };
    ui.set_original(preview);
}

fn bind_events(ui: &OcrResultWindow, #[cfg(windows)] frame: std::sync::Arc<CapturedFrame>) {
    use slint::winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            event::{ElementState, Ime, WindowEvent},
            keyboard::{Key, NamedKey},
        },
    };
    let composing = std::cell::Cell::new(false);
    #[cfg(windows)]
    let refresh = {
        let weak = ui.as_weak();
        let timer = slint::Timer::default();
        move || {
            let frame = frame.clone();
            let weak = weak.clone();
            timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(60),
                move || {
                    if let Some(ui) = weak.upgrade() {
                        update_preview(&ui, &frame);
                    }
                },
            );
        }
    };
    let weak = ui.as_weak();
    #[cfg(windows)]
    let mut activate_on_first_frame = true;
    ui.window().on_winit_window_event(move |_window, event| {
        match event {
            #[cfg(windows)]
            WindowEvent::RedrawRequested if activate_on_first_frame => {
                if let Some(hwnd) = super::native::hwnd(_window) {
                    activate_on_first_frame = false;
                    super::native::set_brand_icon(hwnd);
                    super::native::bring_to_foreground(hwnd);
                    refresh();
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => composing.set(!text.is_empty()),
            WindowEvent::Ime(Ime::Commit(_) | Ime::Disabled) => composing.set(false),
            #[cfg(windows)]
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => refresh(),
            WindowEvent::KeyboardInput { event, .. }
                if !composing.get()
                    && event.state == ElementState::Pressed
                    && event.logical_key == Key::Named(NamedKey::Escape) =>
            {
                if !event.repeat
                    && let Some(ui) = weak.upgrade()
                {
                    if ui.get_busy() {
                        ui.invoke_cancel();
                    } else {
                        let _ = ui.hide();
                        #[cfg(windows)]
                        super::coordinator::schedule_tray_trim();
                    }
                }
                return EventResult::PreventDefault;
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

#[cfg(test)]
mod row_tests {
    use super::row_matches;
    #[test]
    fn repeated_labels_only_keep_unambiguous_geometry() {
        assert_eq!(
            row_matches(&["订正", "标题", "订正"], &["新增", "订正", "标题", "订正"]),
            [None, Some(0), Some(1), Some(2)]
        );
        assert_eq!(row_matches(&["A", "A", "B"], &["A", "B"]), [None, Some(2)]);
    }
}
