use super::{Result, image};
#[cfg(windows)]
use super::{
    coordinator::SessionLease,
    native::{hwnd, monitor_scale, wide, work_area},
    overlay_jobs::ReadyText,
    win_overlay,
};
#[cfg(windows)]
use crate::{I18n, view_model::tr};
use crate::{PinWindow, commands::Command};
#[cfg(windows)]
use bs_core::IntRect;
use bs_core::{IntPoint, ModuleId};
use bs_platform::CapturedFrame;
use slint::{ComponentHandle, PhysicalSize, winit_030::WinitWindowAccessor};
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};
use tokio::sync::mpsc::UnboundedSender;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[cfg(windows)]
struct PinTranslation {
    original: Arc<CapturedFrame>,
    translated: Option<Arc<CapturedFrame>>,
    review: Option<ReadyText>,
    showing_translated: bool,
}

#[cfg(windows)]
impl PinTranslation {
    fn new(original: Arc<CapturedFrame>) -> Self {
        Self {
            original,
            translated: None,
            review: None,
            showing_translated: false,
        }
    }

    fn label(&self, english: bool) -> &'static str {
        if self.showing_translated {
            tr(english, "查看原图", "Show original")
        } else if self.translated.is_some() {
            tr(english, "查看译图", "Show translation")
        } else {
            tr(english, "翻译图片", "Translate image")
        }
    }

    fn toggle(&mut self) -> Option<Arc<CapturedFrame>> {
        let translated = self.translated.as_ref()?;
        self.showing_translated = !self.showing_translated;
        Some(if self.showing_translated {
            translated.clone()
        } else {
            self.original.clone()
        })
    }

    fn hint(&self, english: bool) -> &'static str {
        self.review
            .as_ref()
            .filter(|_| self.showing_translated)
            .map_or("", |review| review.hint(english))
    }

    fn cached_review(&mut self, english: bool) -> Result<Option<(Arc<CapturedFrame>, ReadyText)>> {
        let Some(review) = &self.review else {
            return Ok(None);
        };
        if let Err(error) = review.submitted.verify(english) {
            *self = Self::new(self.original.clone());
            return Err(error);
        }
        Ok(Some((self.original.clone(), review.clone())))
    }

    fn complete(&mut self, translated: CapturedFrame, review: ReadyText) -> Arc<CapturedFrame> {
        let frame = Arc::new(translated);
        self.translated = Some(frame.clone());
        self.review = Some(review);
        self.showing_translated = true;
        frame
    }

    fn apply_edit(
        &mut self,
        before: &CapturedFrame,
        edited: CapturedFrame,
    ) -> Option<Arc<CapturedFrame>> {
        if (before.width, before.height) == (edited.width, edited.height)
            && before.rgba == edited.rgba
        {
            return None;
        }
        let original = Arc::new(edited);
        *self = Self::new(original.clone());
        Some(original)
    }
}

#[cfg(windows)]
fn menu(ui: &PinWindow, translate_label: &str) {
    let en = ui.global::<I18n>().get_english();
    let Some(hwnd) = hwnd(ui.window()) else {
        return;
    };
    let Some(p) = bs_platform::cursor_position() else {
        return;
    };
    let action = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (id, text) in [
            (2, tr(en, "复制 (Ctrl+C)", "Copy (Ctrl+C)")),
            (1, tr(en, "编辑标注", "Edit annotations")),
            (5, tr(en, "提取文字", "Extract text")),
            (6, translate_label),
            (7, tr(en, "重置 100%", "Reset to 100%")),
            (3, tr(en, "另存为 (Ctrl+S)", "Save as (Ctrl+S)")),
            (4, tr(en, "关闭 (Esc)", "Close (Esc)")),
        ] {
            AppendMenuW(
                menu,
                if ui.get_busy() && matches!(id, 1 | 5 | 6) {
                    MF_GRAYED
                } else {
                    MF_STRING
                },
                id,
                wide(text).as_ptr(),
            );
        }
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        id
    };
    match action {
        1 => ui.invoke_edit(),
        2 => ui.invoke_copy_from_menu(),
        3 => ui.invoke_save(),
        4 => ui.invoke_close_pin(),
        5 => ui.invoke_extract(),
        6 => ui.invoke_translate_image(),
        7 => ui.invoke_reset_zoom(),
        _ => {}
    }
}
#[cfg(windows)]
fn bind_edit(
    ui: &PinWindow,
    frame: Rc<RefCell<Arc<CapturedFrame>>>,
    translation: Rc<RefCell<PinTranslation>>,
    directory: PathBuf,
    sender: UnboundedSender<Command>,
) {
    let weak = ui.as_weak();
    let menu_translation = translation.clone();
    ui.on_context_menu(move || {
        if let Some(ui) = weak.upgrade() {
            let label = menu_translation
                .borrow()
                .label(ui.global::<I18n>().get_english());
            menu(&ui, label);
        }
    });
    let weak = ui.as_weak();
    ui.on_edit(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_busy() {
            return;
        }
        let Some(lease) = SessionLease::acquire() else {
            return;
        };
        let pos = ui.window().position();
        let size = ui.window().size();
        let bounds = IntRect::new(pos.x, pos.y, size.width as _, size.height as _);
        let viewport = work_area(bounds, bounds);
        let snapshot = frame.borrow().clone();
        let source = image::Source::Pinned(snapshot.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let english = ui.global::<I18n>().get_english();
        let directory = directory.clone();
        let sender = sender.clone();
        let run = std::thread::Builder::new()
            .name("pin-editor".into())
            .spawn(move || {
                let _typing = super::win_input::AnnotationFocus::bind(sender);
                let edited = win_overlay::edit_pinned(source, viewport, &directory, english)
                    .and_then(|result| result.map(|(_, image)| image.materialize()).transpose());
                let _ = tx.send(edited);
            });
        if run.is_err() {
            ui.set_message(
                tr(
                    english,
                    "无法启动钉图编辑器",
                    "Unable to open the pin editor.",
                )
                .into(),
            );
            return;
        }
        ui.set_busy(true);
        let frame = frame.clone();
        let translation = translation.clone();
        let weak = ui.as_weak();
        let _ = slint::spawn_local(async move {
            let result = rx.await.unwrap_or_else(|_| {
                Err(tr(english, "钉图编辑器已关闭", "Pin editor closed.").into())
            });
            if let Some(ui) = weak.upgrade() {
                ui.set_busy(false);
                match result {
                    Ok(Some(updated)) => {
                        if let Some(updated) =
                            translation.borrow_mut().apply_edit(&snapshot, updated)
                        {
                            ui.set_photo(image::display(&updated));
                            frame.replace(updated);
                            ui.set_is_translated(false);
                            ui.set_can_switch_frame(false);
                        }
                        ui.set_message(translation.borrow().hint(english).into());
                    }
                    Err(e) => ui.set_message(e.into()),
                    Ok(None) => {}
                }
            }
            drop(lease);
        });
    });
}

/// Keep both the full-resolution frames and their owning model/permission scope on an IO pin.
pub(crate) fn open_frames(
    original: CapturedFrame,
    translated: Option<(CapturedFrame, bool)>,
    origin: IntPoint,
    directory: PathBuf,
    sender: UnboundedSender<Command>,
) -> Result<PinWindow> {
    open_for(
        ModuleId::IoTranslate,
        original,
        translated,
        #[cfg(windows)]
        None,
        origin,
        directory,
        sender,
    )
}

pub(super) fn open_for(
    module: ModuleId,
    original: CapturedFrame,
    translated: Option<(CapturedFrame, bool)>,
    #[cfg(windows)] review: Option<ReadyText>,
    origin: IntPoint,
    directory: PathBuf,
    sender: UnboundedSender<Command>,
) -> Result<PinWindow> {
    let ui = crate::desktop::auxiliary_window(PinWindow::new).map_err(|e| e.to_string())?;
    let (width, height) = (original.width, original.height);
    let original = Arc::new(original);
    let (translated, show_translated) = translated
        .map(|(f, show)| (Some(Arc::new(f)), show))
        .unwrap_or_default();
    let shown = translated
        .as_ref()
        .filter(|_| show_translated)
        .unwrap_or(&original);
    ui.set_photo(image::display(shown));
    ui.set_is_translated(show_translated);
    let frame = Rc::new(RefCell::new(shown.clone()));
    #[cfg(windows)]
    {
        ui.set_windows_chrome(true);
        ui.set_can_switch_frame(translated.is_some());
        bind_caption(&ui);
        let translation = Rc::new(RefCell::new(PinTranslation {
            original,
            translated,
            review,
            showing_translated: show_translated,
        }));
        bind_edit(
            &ui,
            frame.clone(),
            translation.clone(),
            directory.clone(),
            sender.clone(),
        );
        bind_work(&ui, module, frame.clone(), translation, sender);
    }
    #[cfg(not(windows))]
    {
        let _ = (module, origin, sender);
        ui.set_action_bar(true);
        super::slint_overlay::bind_pin_editor(&ui, frame.clone());
        if let Some(translated) = translated {
            let weak = ui.as_weak();
            let frame = frame.clone();
            ui.set_can_switch_frame(true);
            ui.on_translate_image(move || {
                let Some(ui) = weak.upgrade() else { return };
                if !Arc::ptr_eq(&frame.borrow(), &original)
                    && !Arc::ptr_eq(&frame.borrow(), &translated)
                {
                    ui.set_can_switch_frame(false);
                    return;
                }
                let next = if ui.get_is_translated() {
                    &original
                } else {
                    &translated
                };
                ui.set_is_translated(!ui.get_is_translated());
                ui.set_photo(image::display(next));
                frame.replace(next.clone());
            });
        }
    }
    let weak = ui.as_weak();
    ui.on_drag(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        }
    });
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    #[cfg(windows)]
    let zoom = Rc::new(std::cell::Cell::new(1.0));
    #[cfg(windows)]
    let resized_zoom = zoom.clone();
    let resize = Rc::new(move |factor: f64| {
        let Some(ui) = weak.upgrade() else { return };
        #[cfg(windows)]
        if ui.window().is_maximized() {
            ui.window().set_maximized(false);
        }
        #[cfg(windows)]
        resized_zoom.set(factor);
        ui.window()
            .set_size(pin_size(width, height, factor, header_px(&ui)));
        ui.set_zoom_label(format!("{:.0}%", factor * 100.).into());
        let label = ui.as_weak();
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(1200),
            move || {
                if let Some(ui) = label.upgrade() {
                    ui.set_zoom_label("".into());
                }
            },
        );
    });
    let reset = resize.clone();
    ui.on_reset_zoom(move || reset(1.));
    let weak = ui.as_weak();
    ui.on_zoom(move |up| {
        if let Some(ui) = weak.upgrade() {
            let factor = f64::from(ui.window().size().width) / f64::from(width);
            resize((factor + if up { 0.1 } else { -0.1 }).clamp(0.2, 4.));
        }
    });
    let weak = ui.as_weak();
    let copied = frame.clone();
    ui.on_copy(move || {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        match image::copy(&copied.borrow()) {
            Ok(()) => {
                ui.set_message("".into());
                true
            }
            Err(e) => {
                ui.set_message(e.into());
                false
            }
        }
    });
    let weak = ui.as_weak();
    let saved = frame.clone();
    ui.on_save(move || {
        if let Some(ui) = weak.upgrade() {
            #[cfg(windows)]
            let result = super::native::save_png_dialog(&directory, &saved.borrow());
            #[cfg(not(windows))]
            let result = image::save(&directory, |out| image::encode(out, &saved.borrow()))
                .map(|p| p.display().to_string());
            ui.set_message(result.unwrap_or_else(|e| e).into());
        }
    });
    #[cfg(not(windows))]
    {
        let weak = ui.as_weak();
        ui.on_close_pin(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.hide();
            }
        });
    }
    #[cfg(windows)]
    {
        zoom.set(show_at_capture(&ui, width, height, origin)?);
        let weak = ui.as_weak();
        // Slint can create the native HWND after show() returns.
        let mut icon_pending = true;
        ui.window().on_winit_window_event(move |window, event| {
            use slint::winit_030::{EventResult, winit::event::WindowEvent};
            if icon_pending
                && matches!(event, WindowEvent::RedrawRequested)
                && let Some(handle) = hwnd(window)
            {
                super::native::set_brand_icon(handle);
                icon_pending = false;
            }
            if matches!(event, WindowEvent::ScaleFactorChanged { .. }) {
                icon_pending = true;
                // Winit applies the monitor's suggested logical size after this
                // callback. Keep the source zoom and resize only the caption.
                let weak = weak.clone();
                let zoom = zoom.clone();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    if let Some(ui) = weak.upgrade()
                        && !ui.window().is_maximized()
                    {
                        ui.window()
                            .set_size(pin_size(width, height, zoom.get(), header_px(&ui)));
                    }
                });
            }
            EventResult::Propagate
        });
    }
    #[cfg(not(windows))]
    {
        let initial = (700. / f64::from(width))
            .min(600. / f64::from(height))
            .min(1.);
        ui.show().map_err(|e| e.to_string())?;
        ui.window().set_size(pin_size(width, height, initial, 0));
    }
    Ok(ui)
}

fn header_px(ui: &PinWindow) -> u32 {
    #[cfg(windows)]
    {
        (ui.get_header_height() * ui.window().scale_factor()).round() as u32
    }
    #[cfg(not(windows))]
    {
        let _ = ui;
        0
    }
}

fn pin_size(width: u32, height: u32, scale: f64, header: u32) -> PhysicalSize {
    PhysicalSize::new(
        (f64::from(width) * scale).round().max(1.) as u32,
        (f64::from(height) * scale).round().max(1.) as u32 + header,
    )
}

#[cfg(windows)]
fn show_at_capture(ui: &PinWindow, width: u32, height: u32, origin: IntPoint) -> Result<f64> {
    use windows_sys::Win32::Foundation::POINT;
    let anchor = IntRect::new(origin.x, origin.y, 1, 1);
    let area = work_area(
        anchor,
        IntRect::new(origin.x, origin.y, width as i32, height as i32),
    );
    let dpi = monitor_scale(POINT {
        x: origin.x,
        y: origin.y,
    });
    let header = (ui.get_caption_height() * dpi).round() as u32;
    let image_height = (0.9 * f64::from(area.height) - f64::from(header)).max(1.);
    let zoom = (0.9 * f64::from(area.width) / f64::from(width))
        .min(image_height / f64::from(height))
        .min(1.);
    let size = pin_size(width, height, zoom, header);
    let position = slint::PhysicalPosition::new(
        origin
            .x
            .clamp(area.x, (area.right() - size.width as i32).max(area.x)),
        (origin.y - header as i32).clamp(area.y, (area.bottom() - size.height as i32).max(area.y)),
    );
    ui.window().set_position(position);
    ui.window().set_size(size);
    ui.show().map_err(|e| e.to_string())?;
    // Slint initially reports a scale of 1 before Winit pumps its first
    // events. Keep the size calculated from the target Windows monitor.
    ui.window().set_position(position);
    ui.window().set_size(size);
    if let Some(hwnd) = hwnd(ui.window()) {
        super::native::pin_shadow(hwnd);
    }
    Ok(zoom)
}

#[cfg(windows)]
fn bind_caption(ui: &PinWindow) {
    let weak = ui.as_weak();
    ui.on_minimize(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_minimized(true);
        }
    });
    let weak = ui.as_weak();
    ui.on_maximize(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_maximized(!ui.window().is_maximized());
        }
    });
}

#[cfg(windows)]
fn bind_work(
    ui: &PinWindow,
    module: ModuleId,
    frame: Rc<RefCell<Arc<CapturedFrame>>>,
    translation: Rc<RefCell<PinTranslation>>,
    sender: UnboundedSender<Command>,
) {
    use super::{CaptureWork, coordinator::receive};
    use tokio::sync::oneshot;
    let pending = super::work::WindowTask::default();
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_close_pin();
        }
        slint::CloseRequestResponse::HideWindow
    });
    let weak = ui.as_weak();
    let close = pending.clone();
    let closing = translation.clone();
    ui.on_close_pin(move || {
        close.cancel();
        closing.borrow_mut().review = None;
        if let Some(ui) = weak.upgrade() {
            ui.set_busy(false);
            if let Some(hwnd) = hwnd(ui.window()) {
                super::native::prepare_pin_close(hwnd);
            }
            let _ = ui.hide();
            super::coordinator::schedule_tray_trim();
        }
    });
    for translate in [false, true] {
        let pending = pending.clone();
        let weak = ui.as_weak();
        let sender = sender.clone();
        let frame = frame.clone();
        let translation = translation.clone();
        let action = move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            let english = ui.global::<I18n>().get_english();
            if translate {
                let mut state = translation.borrow_mut();
                if let Some(shown) = state.toggle() {
                    ui.set_photo(image::display(&shown));
                    frame.replace(shown);
                    ui.set_is_translated(state.showing_translated);
                    ui.set_message(state.hint(english).into());
                    return;
                }
            } else {
                let cached = translation.borrow_mut().cached_review(english);
                match cached {
                    Ok(Some((original, review))) => {
                        if let Err(error) = super::ocr_window::open_review(
                            original,
                            &review,
                            module,
                            sender.clone(),
                            english,
                        ) {
                            ui.set_message(error.into());
                        }
                        return;
                    }
                    Err(error) => {
                        let original = translation.borrow().original.clone();
                        ui.set_photo(image::display(&original));
                        frame.replace(original);
                        ui.set_is_translated(false);
                        ui.set_can_switch_frame(false);
                        ui.set_message(error.into());
                        return;
                    }
                    Ok(None) => {}
                }
            }
            // An imported pin can have a translated frame without OCR metadata.
            // Even then, recognition must use the original pixels.
            let snapshot = translation.borrow().original.clone();
            let sender = sender.clone();
            let weak = ui.as_weak();
            let translation = translation.clone();
            let frame = frame.clone();
            ui.set_busy(true);
            ui.set_message(
                if translate {
                    tr(english, "正在翻译…", "Translating…")
                } else {
                    tr(english, "正在识别文字…", "Recognizing text…")
                }
                .into(),
            );
            let submitted = super::work::Submission::default();
            let trace = submitted.trace;
            let job = pending.start(async move {
                let result: Result<()> = async {
                    if translate {
                        let (tx, rx) = oneshot::channel();
                        sender
                            .send(Command::CaptureWork(CaptureWork::translate_overlay(
                                module,
                                snapshot.clone(),
                                tx,
                                submitted.clone(),
                            )))
                            .map_err(|_| {
                                tr(english, "翻译服务已关闭", "Translation service stopped.")
                            })?;
                        let r = receive(rx, english).await?;
                        submitted.verify(english)?;
                        if let Some(ui) = weak.upgrade()
                            && ui.window().is_visible()
                            && Arc::ptr_eq(&snapshot, &frame.borrow())
                        {
                            let r = match r.for_display(trace, &snapshot) {
                                super::CaptureTranslation::Image(r) => r,
                                super::CaptureTranslation::Text(text) => {
                                    super::ocr_window::open_shared(
                                        snapshot, &text, module, sender,
                                    )?
                                    .global::<crate::I18n>()
                                    .set_english(english);
                                    return Ok(());
                                }
                            };
                            if (r.translated_width, r.translated_height)
                                != (snapshot.width, snapshot.height)
                            {
                                return Err(tr(
                                    english,
                                    "译图尺寸与钉图不符",
                                    "The translated image does not match the pin size.",
                                )
                                .into());
                            }
                            let (pixels, review) = ReadyText::from_image(*r, submitted);
                            let shown = translation.borrow_mut().complete(pixels, review);
                            ui.set_photo(image::display(&shown));
                            frame.replace(shown);
                            ui.set_is_translated(true);
                            ui.set_can_switch_frame(true);
                            trace.step(bs_platform::diagnostics::Stage::ImageDelivered);
                        }
                    } else {
                        let (tx, rx) = oneshot::channel();
                        sender
                            .send(Command::CaptureWork(CaptureWork::Recognize(
                                module,
                                snapshot.clone(),
                                tx,
                                submitted.clone(),
                            )))
                            .map_err(|_| tr(english, "识别服务已关闭", "OCR service stopped."))?;
                        let text = receive(rx, english).await?;
                        submitted.verify(english)?;
                        if let Some(ui) = weak.upgrade()
                            && ui.window().is_visible()
                            && Arc::ptr_eq(&snapshot, &translation.borrow().original)
                        {
                            let english = ui.global::<crate::I18n>().get_english();
                            super::ocr_window::open_shared(snapshot, &text, module, sender)?
                                .global::<crate::I18n>()
                                .set_english(english);
                        }
                    }
                    Ok(())
                }
                .await;
                if let Some(ui) = weak.upgrade() {
                    ui.set_busy(false);
                    ui.set_message(
                        result
                            .err()
                            .unwrap_or_else(|| translation.borrow().hint(english).into())
                            .into(),
                    );
                }
            });
            if job.is_err() {
                ui.set_busy(false);
                ui.set_message(
                    tr(
                        english,
                        "无法启动任务，请重试",
                        "Could not start. Try again.",
                    )
                    .into(),
                );
            }
        };
        if translate {
            ui.on_translate_image(action);
        } else {
            ui.on_extract(action);
        }
    }
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;

    #[test]
    fn extract_reuses_the_pin_review_without_resubmitting_pixels() {
        use slint::platform::{
            self, Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow,
        };
        use std::cell::Cell;

        struct Windows(Rc<Cell<usize>>);
        impl Platform for Windows {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                self.0.set(self.0.get() + 1);
                Ok(MinimalSoftwareWindow::new(Default::default()))
            }
        }

        let count = Rc::new(Cell::new(0));
        platform::set_platform(Box::new(Windows(count.clone()))).unwrap();
        let original = Arc::new(CapturedFrame {
            width: 2,
            height: 1,
            rgba: vec![255; 8],
        });
        let mut partial = (*original).clone();
        partial.rgba[0] = 12;
        let mut state = PinTranslation::new(original.clone());
        let shown = state.complete(partial, ReadyText::sample(1));
        let state = Rc::new(RefCell::new(state));
        let pin = PinWindow::new().unwrap();
        let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
        bind_work(
            &pin,
            ModuleId::Capture,
            Rc::new(RefCell::new(shown)),
            state.clone(),
            sender.clone(),
        );
        let before = count.get();
        pin.invoke_extract();
        assert_eq!(count.get(), before + 1);
        assert!(!pin.get_busy());
        assert!(requests.try_recv().is_err());
        let (frame, review) = state.borrow_mut().cached_review(false).unwrap().unwrap();
        assert!(Arc::ptr_eq(&frame, &original));
        let ui = crate::capture::ocr_window::open_review(
            frame,
            &review,
            ModuleId::Capture,
            sender,
            false,
        )
        .unwrap();
        assert_eq!(ui.get_source_text(), "Alpha Beta");
        assert_eq!(ui.get_content(), "甲 乙");
        assert_eq!(ui.get_engine_label(), "test");
        assert!(ui.get_reading_translation());
        ui.hide().unwrap();
    }

    #[test]
    fn invalidated_review_restores_the_original_for_an_explicit_retry() {
        let original = Arc::new(CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        });
        let mut pin = PinTranslation::new(original.clone());
        let review = ReadyText::sample(1);
        let submitted = review.submitted.clone();
        let mut translated = (*original).clone();
        translated.rgba[0] = 0;
        pin.complete(translated, review);
        submitted.cancel_for_test();
        assert!(pin.cached_review(true).is_err());
        assert!(pin.cached_review(true).unwrap().is_none());
        assert!(pin.toggle().is_none());
        assert!(Arc::ptr_eq(&pin.original, &original));
        assert!(!pin.showing_translated);
    }

    #[test]
    fn pin_translation_is_reused_and_only_an_actual_edit_invalidates_it() {
        let sample = |color| CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![color, color, color, 255],
        };
        let original = Arc::new(sample(35));
        let mut pin = PinTranslation::new(original.clone());
        let mut requests = 0;
        let mut translate = |pin: &mut PinTranslation| {
            pin.toggle().unwrap_or_else(|| {
                requests += 1;
                pin.complete(sample(78), ReadyText::sample(1))
            })
        };
        assert_eq!(pin.label(false), "翻译图片");
        assert_eq!(pin.label(true), "Translate image");
        let translated = translate(&mut pin);
        assert!(pin.hint(false).contains("提取文字"));
        let (source, review) = pin.cached_review(false).unwrap().unwrap();
        assert!(Arc::ptr_eq(&source, &original));
        assert_eq!(review.text.translation.as_deref(), Some("甲 乙"));
        assert_eq!(review.text.lines[0].text, "Beta");
        assert_eq!(pin.label(false), "查看原图");
        assert_eq!(pin.label(true), "Show original");
        assert!(Arc::ptr_eq(&translate(&mut pin), &original));
        assert_eq!(pin.label(false), "查看译图");
        assert_eq!(pin.label(true), "Show translation");
        assert!(Arc::ptr_eq(&translate(&mut pin), &translated));
        assert!(pin.apply_edit(&translated, sample(78)).is_none());
        assert!(pin.cached_review(false).unwrap().is_some());
        assert!(Arc::ptr_eq(&translate(&mut pin), &original));
        assert!(Arc::ptr_eq(&translate(&mut pin), &translated));
        assert!(pin.apply_edit(&translated, sample(120)).is_some());
        assert!(pin.cached_review(false).unwrap().is_none());
        assert!(pin.hint(false).is_empty());
        assert_eq!(pin.label(false), "翻译图片");
        assert!(!Arc::ptr_eq(&translate(&mut pin), &translated));
        assert_eq!(requests, 2);
    }
}
