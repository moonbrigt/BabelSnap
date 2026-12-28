use std::{
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use bs_docs::{DocsError, DocumentJobProgress, DocumentRequest, DocumentStage, MAX_DOCUMENT_JOBS};
use slint::{
    ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer,
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            event::{ElementState, WindowEvent},
            keyboard::{Key, ModifiersState, NamedKey},
        },
    },
};

use crate::{
    IoFiles, MainWindow, UiPage,
    commands::Command,
    controller::{AppError, AppResult},
    feedback,
    io_work::{ImageExport, ImageInput, IoCommand, IoEvent},
    ui_bridge::{Bridge, english, path_from_input, toast},
    view_model::{language, list, tr},
};

#[derive(Default)]
pub(crate) struct FileUiState {
    image_file: Option<(PathBuf, Arc<Vec<u8>>)>,
    image_ticket: i32,
    document_ticket: i32,
    image_export: Option<ImageExport>,
    pub(crate) detected_source_language: String,
    #[cfg(windows)]
    ocr_engine: String,
    ocr_lines: Vec<bs_core::OcrLine>,
    overflow_translation: Option<String>,
    documents: Vec<DocumentView>,
}

struct DocumentView {
    ticket: i32,
    path: PathBuf,
    identity: PathBuf,
    pending: bool,
    cancelling: bool,
    state: Option<AppResult<DocumentJobProgress>>,
}

// Keep the selected path for display and submission. Only compare normalized
// keys, including when the file vanishes between validation and canonicalization.
fn document_identity(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().unwrap_or_else(|_| {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let mut normalized = PathBuf::new();
        for component in absolute.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir if normalized.file_name().is_some() => {
                    normalized.pop();
                }
                other => normalized.push(other),
            }
        }
        normalized
    });
    #[cfg(windows)]
    if let Some(path) = resolved.to_str() {
        // Windows canonicalize adds a verbatim prefix, whereas absolute does not.
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", unc.to_lowercase()));
        }
        return PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(path).to_lowercase());
    }
    resolved
}

impl DocumentView {
    fn progress(&self) -> Option<&DocumentJobProgress> {
        self.state.as_ref()?.as_ref().ok()
    }

    fn busy(&self) -> bool {
        match &self.state {
            None => !self.pending,
            Some(Ok(progress)) => !progress.stage.is_terminal(),
            Some(Err(_)) => false,
        }
    }

    fn failed(&self) -> bool {
        self.progress()
            .is_some_and(|state| state.stage == DocumentStage::Failed)
            || matches!(&self.state, Some(Err(error)) if !matches!(error, AppError::Docs(DocsError::Cancelled)))
    }

    fn status(&self, en: bool) -> String {
        if self.cancelling && self.busy() {
            return tr(en, "正在取消…", "Cancelling…").into();
        }
        match &self.state {
            None if self.pending => tr(en, "待翻译", "Ready").into(),
            None => tr(en, "正在暂存文件…", "Staging file…").into(),
            Some(Err(error)) => feedback::error(error, en),
            Some(Ok(progress)) => match progress.stage {
                DocumentStage::Queued => tr(en, "已排队", "Queued").into(),
                DocumentStage::Extracting => tr(en, "正在提取文档", "Extracting document").into(),
                DocumentStage::Translating => tr(en, "正在翻译", "Translating").into(),
                DocumentStage::Writing => tr(en, "正在生成译文", "Writing document").into(),
                DocumentStage::Completed if progress.history_warning => {
                    tr(en, "已导出，历史未写入", "Exported, history not saved").into()
                }
                DocumentStage::Completed => tr(en, "已完成", "Completed").into(),
                DocumentStage::Cancelled => tr(en, "已取消", "Cancelled").into(),
                DocumentStage::Failed => progress.error.as_deref().map_or_else(
                    || tr(en, "翻译失败", "Translation failed").into(),
                    |error| feedback::docs_error(error, en),
                ),
            },
        }
    }
}

impl FileUiState {
    pub(crate) fn invalidate_image(&mut self, ui: &MainWindow) -> bool {
        let cancelled = self.cancel_pending_image(ui);
        clear_translation(&ui.global::<IoFiles>(), self);
        cancelled
    }

    pub(crate) fn cancel_pending_image(&mut self, ui: &MainWindow) -> bool {
        let files = ui.global::<IoFiles>();
        if !files.get_image_busy() {
            return false;
        }
        self.image_ticket = self.image_ticket.wrapping_add(1);
        files.set_image_busy(false);
        true
    }

    fn add_document(&mut self, path: PathBuf, identity: PathBuf) {
        self.document_ticket = self.document_ticket.wrapping_add(1);
        self.documents.push(DocumentView {
            ticket: self.document_ticket,
            path,
            identity,
            pending: true,
            cancelling: false,
            state: None,
        });
    }

    fn can_submit(&self) -> bool {
        self.documents.iter().filter(|job| job.busy()).count() < MAX_DOCUMENT_JOBS
    }
}

impl Bridge {
    pub fn bind_io_files(
        self: &Rc<Self>,
        ui: &MainWindow,
        clipboard_image: impl Fn() -> Result<arboard::ImageData<'static>, arboard::Error> + 'static,
        copy_image: impl Fn(&bs_platform::CapturedFrame) -> Result<(), String> + 'static,
    ) {
        let files = ui.global::<IoFiles>();
        bind_preview(ui);
        files.on_show_frame(self.listen(|_, ui, original| {
            let files = ui.global::<IoFiles>();
            if original || files.get_has_image() {
                show_frame(&files, original);
            }
        }));
        files.set_native_picker(cfg!(windows));
        files.on_pick_image(self.listen0(|bridge, ui| bridge.pick_file(ui, true)));
        files.on_pick_document(self.listen0(|bridge, ui| bridge.pick_file(ui, false)));
        let choose_path = self.listen(|bridge, ui, (path, image): (slint::SharedString, bool)| {
            if let Some(path) = path_from_input(&path) {
                if image {
                    bridge.select_image(ui, Some(path));
                } else {
                    bridge.select_document(ui, path);
                }
            }
        });
        files.on_choose_path(move |path, image| choose_path((path, image)));
        files.on_paste_image(
            self.listen0(move |bridge, ui| bridge.paste_image(ui, clipboard_image())),
        );
        files.on_clear_image(self.listen0(|bridge, ui| bridge.select_image(ui, None)));
        files.on_translate_image(self.listen0(|bridge, ui| {
            if ui.global::<IoFiles>().get_image_busy() {
                bridge.stop_image(ui);
                ui.global::<IoFiles>()
                    .set_image_status(tr(english(ui), "已取消", "Cancelled").into());
            } else {
                bridge.start_image(ui);
            }
        }));
        files.on_submit_document(self.listen(Self::start_document));
        files.on_cancel_document(self.listen(Self::cancel_document));
        files.on_remove_document(self.listen(|bridge, ui, ticket| {
            let mut state = bridge.state.lock().expect("UI state poisoned");
            state
                .files
                .documents
                .retain(|job| job.ticket != ticket || job.busy());
            paint_documents(ui, &state.files);
        }));
        files.on_clear_completed(self.listen0(|bridge, ui| {
            let mut state = bridge.state.lock().expect("UI state poisoned");
            state.files.documents.retain(|job| {
                !job.progress()
                    .is_some_and(|p| p.stage == DocumentStage::Completed)
            });
            paint_documents(ui, &state.files);
        }));
        files.on_extract_text(self.listen0(|bridge, ui| {
            let files = ui.global::<IoFiles>();
            let text = files.get_image_source();
            if text.is_empty() {
                return;
            }
            if let Some(original) = captured_frame(files.get_original_image()) {
                let state = bridge.state.lock().expect("UI state poisoned");
                let recognized = crate::capture::RecognizedText {
                    #[cfg(windows)]
                    partial: None,
                    translation: state.files.overflow_translation.clone(),
                    trace: Default::default(),
                    text: text.to_string(),
                    lines: state.files.ocr_lines.clone(),
                    #[cfg(windows)]
                    engine: state.files.ocr_engine.clone(),
                };
                drop(state);
                if let Err(error) = crate::capture::open_ocr_result(
                    original,
                    recognized,
                    bs_core::ModuleId::IoTranslate,
                    bridge.sender.clone(),
                )
                .map(|w| w.global::<crate::I18n>().set_english(english(ui)))
                {
                    toast(ui, error, true);
                }
            }
        }));
        files.on_copy_image(self.listen0(move |_, ui| {
            let files = ui.global::<IoFiles>();
            let Some(frame) = displayed_frame(&files) else {
                return false;
            };
            match copy_image(&frame) {
                Ok(()) => true,
                Err(_) => {
                    toast(
                        ui,
                        tr(
                            english(ui),
                            "无法将图片写入剪贴板",
                            "Could not copy the image to the clipboard.",
                        )
                        .into(),
                        true,
                    );
                    false
                }
            }
        }));
        files.on_save_image(self.listen0(|bridge, ui| {
            let files = ui.global::<IoFiles>();
            let state = bridge.state.lock().expect("UI state poisoned");
            let command = if files.get_show_original() {
                let stem = state
                    .files
                    .image_file
                    .as_ref()
                    .and_then(|(path, _)| path.file_stem()?.to_str())
                    .unwrap_or("clipboard");
                displayed_frame(&files).map(|f| {
                    IoCommand::SaveOriginal(
                        format!("{}_original", bs_storage::sanitize_result_stem(stem, 36)),
                        f,
                    )
                })
            } else {
                state.files.image_export.clone().map(IoCommand::SaveImage)
            };
            drop(state);
            if let Some(command) = command {
                bridge.send(ui, Command::Io(command));
            }
        }));
        files.on_pin_image(self.listen0(|bridge, ui| {
            let files = ui.global::<IoFiles>();
            let (Some(original), Some(translated)) = (
                captured_frame(files.get_original_image()),
                captured_frame(files.get_translated_image()),
            ) else {
                return;
            };
            let directory = {
                let state = bridge.state.lock().expect("UI state poisoned");
                let Some(snapshot) = state.snapshot.as_ref() else {
                    return;
                };
                snapshot.general.results_directory.clone()
            };
            let pos = ui.window().position();
            if let Err(error) = crate::capture::open_pin_frames(
                original,
                Some((translated, !files.get_show_original())),
                bs_core::IntPoint::new(pos.x + 36, pos.y + 72),
                directory,
                bridge.sender.clone(),
            )
            .map(|w| w.global::<crate::I18n>().set_english(english(ui)))
            {
                toast(ui, error, true);
            }
        }));
        files.on_open_document(self.listen(|bridge, ui, ticket| {
            let path = bridge
                .state
                .lock()
                .expect("UI state poisoned")
                .files
                .documents
                .iter()
                .find(|job| job.ticket == ticket)
                .and_then(DocumentView::progress)
                .filter(|progress| progress.stage == DocumentStage::Completed)
                .and_then(|state| state.output_path.clone());
            if let Some(path) = path {
                bridge.send(ui, Command::OpenPath(path));
            }
        }));
        files.on_open_results(self.listen0(|bridge, ui| bridge.send(ui, Command::OpenResults)));
        let bridge = self.clone();
        let weak = ui.as_weak();
        let modifiers = std::cell::Cell::new(ModifiersState::empty());
        ui.window().on_winit_window_event(move |_, event| {
            match event {
                WindowEvent::ModifiersChanged(keys) => modifiers.set(keys.state()),
                WindowEvent::Focused(false) => modifiers.set(ModifiersState::empty()),
                _ => {}
            }
            let Some(ui) = weak.upgrade() else {
                return EventResult::Propagate;
            };
            match event {
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    image_key(&ui, modifiers.get(), &event.logical_key, event.repeat)
                }
                WindowEvent::DroppedFile(path) => {
                    bridge.drop_file(&ui, path.clone());
                    EventResult::Propagate
                }
                _ => EventResult::Propagate,
            }
        });
    }

    pub(crate) fn drop_file(&self, ui: &MainWindow, path: PathBuf) {
        match active_file_tab(ui) {
            Some(1) => self.select_image(ui, Some(path)),
            Some(2) => self.select_document(ui, path),
            _ => {}
        }
    }

    fn pick_file(&self, ui: &MainWindow, image: bool) {
        if !ui.global::<IoFiles>().get_native_picker() {
            ui.invoke_show_path_chooser(image);
            return;
        }
        match pick_native_file(image) {
            Ok(Some(path)) if image => self.select_image(ui, Some(path)),
            Ok(Some(path)) => self.select_document(ui, path),
            Ok(None) => {}
            Err(()) => toast(
                ui,
                tr(
                    english(ui),
                    "无法打开文件选择器，请将文件拖入窗口",
                    "Could not open the file picker. Drop the file onto the window.",
                )
                .into(),
                true,
            ),
        }
    }

    fn select_image(&self, ui: &MainWindow, path: Option<PathBuf>) {
        let Some(path) = path else {
            self.stop_image(ui);
            let mut state = self.state.lock().expect("UI state poisoned");
            clear_image(&ui.global::<IoFiles>(), &mut state.files);
            return;
        };
        // A failed drop must not destroy a good preview or cancel its OCR.
        let bytes = match crate::io_work::read_image_file(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                use bs_platform::diagnostics::{Stage, Trace};
                error.diagnose(Trace::start(), Stage::ImageOpen);
                toast(ui, feedback::error(&error, english(ui)), true);
                return;
            }
        };
        // Freeze one still frame even for animated PNG/WebP inputs.
        let Some(original) = Image::load_from_data(&bytes, None)
            .ok()
            .and_then(|decoded| decoded.to_rgba8())
        else {
            use bs_platform::diagnostics::{ErrorCode, Stage, Trace};
            Trace::start().outcome(Stage::ImageOpen, ErrorCode::InvalidImage);
            toast(
                ui,
                tr(english(ui), "无法读取这张图片", "Could not read this image").into(),
                true,
            );
            return;
        };
        self.replace_image(ui, Image::from_rgba8(original), Some((path, bytes)));
    }

    fn replace_image(&self, ui: &MainWindow, original: Image, file: Option<(PathBuf, Vec<u8>)>) {
        self.stop_image(ui);
        let mut state = self.state.lock().expect("UI state poisoned");
        let files = ui.global::<IoFiles>();
        clear_image(&files, &mut state.files);
        state.files.image_file = file.map(|(path, bytes)| (path, Arc::new(bytes)));
        files.set_original_image(original);
        files.set_image_selected(true);
        drop(state);
        self.start_image(ui);
    }

    fn stop_image(&self, ui: &MainWindow) {
        if self
            .state
            .lock()
            .expect("UI state poisoned")
            .files
            .cancel_pending_image(ui)
        {
            self.send(ui, Command::Io(IoCommand::CancelImage));
        }
    }

    fn select_document(&self, ui: &MainWindow, path: PathBuf) {
        if let Err(error) = crate::io_work::check_document(&path) {
            use bs_platform::diagnostics::{Stage, Trace};
            error.diagnose(Trace::start(), Stage::DocumentSubmit);
            toast(ui, feedback::docs_error(&error, english(ui)), true);
            return;
        }
        let identity = document_identity(&path);
        let mut state = self.state.lock().expect("UI state poisoned");
        if state
            .files
            .documents
            .iter()
            .any(|job| job.identity == identity && (job.pending || job.busy()))
        {
            toast(
                ui,
                tr(
                    english(ui),
                    "该文档已在列表中",
                    "This document is already in the list.",
                )
                .into(),
                false,
            );
            return;
        }
        state.files.add_document(path, identity);
        paint_documents(ui, &state.files);
    }

    fn paste_image(
        &self,
        ui: &MainWindow,
        image: Result<arboard::ImageData<'static>, arboard::Error>,
    ) {
        match image {
            Ok(image)
                if image.width > 0
                    && image.height > 0
                    && image.width <= 16384
                    && image.height <= 16384
                    && image.width * image.height <= 100_000_000
                    && image.bytes.len() == image.width * image.height * 4 =>
            {
                let original = preview(&image.bytes, image.width as u32, image.height as u32);
                drop(image);
                self.replace_image(ui, original, None);
            }
            Ok(_) => toast(
                ui,
                tr(
                    english(ui),
                    "剪贴板图片尺寸超出限制",
                    "Clipboard image exceeds the size limit.",
                )
                .into(),
                true,
            ),
            Err(_) => toast(
                ui,
                tr(
                    english(ui),
                    "剪贴板中没有可读取的图片",
                    "No readable image on the clipboard.",
                )
                .into(),
                true,
            ),
        }
    }

    fn start_image(&self, ui: &MainWindow) {
        let files = ui.global::<IoFiles>();
        let mut state = self.state.lock().expect("UI state poisoned");
        if ui.get_pool_saving() || state.pending_languages.is_some() {
            crate::translation_ui::show_pending(ui);
            return;
        }
        clear_translation(&files, &mut state.files);
        if ui.get_binding().unconfirmed {
            files.set_image_status(confirm_model(ui).into());
            return;
        }
        let input = if let Some((path, bytes)) = &state.files.image_file {
            ImageInput::File {
                path: path.clone(),
                bytes: bytes.clone(),
            }
        } else if let Some(pixels) = files.get_original_image().to_rgba8() {
            ImageInput::Clipboard(pixels)
        } else {
            return;
        };
        state.files.image_ticket = state.files.image_ticket.wrapping_add(1);
        files.set_image_busy(true);
        self.send(
            ui,
            Command::Io(IoCommand::TranslateImage(
                state.files.image_ticket,
                input,
                request(ui),
            )),
        );
    }

    fn start_document(&self, ui: &MainWindow, ticket: i32) {
        let mut state = self.state.lock().expect("UI state poisoned");
        if ui.get_pool_saving() || state.pending_languages.is_some() {
            crate::translation_ui::show_pending(ui);
            return;
        }
        if ui.get_binding().unconfirmed {
            toast(ui, confirm_model(ui).into(), true);
            return;
        }
        let files = &mut state.files;
        if !files.can_submit() {
            toast(
                ui,
                feedback::docs_error(&DocsError::QueueFull, english(ui)),
                true,
            );
            return;
        }
        let Some(job) = files
            .documents
            .iter_mut()
            .find(|job| job.ticket == ticket && job.pending)
        else {
            return;
        };
        // Retire the previous attempt before accepting any further progress.
        if job.state.take().is_some() {
            files.document_ticket = files.document_ticket.wrapping_add(1);
            job.ticket = files.document_ticket;
        }
        job.pending = false;
        let ticket = job.ticket;
        let path = job.path.clone();
        paint_documents(ui, &state.files);
        self.send(
            ui,
            Command::Io(IoCommand::SubmitDocument(ticket, path, request(ui))),
        );
    }

    fn cancel_document(&self, ui: &MainWindow, ticket: i32) {
        let mut state = self.state.lock().expect("UI state poisoned");
        if let Some(job) = state
            .files
            .documents
            .iter_mut()
            .find(|job| job.ticket == ticket)
            && job.busy()
            && !job.cancelling
        {
            job.cancelling = true;
            self.send(ui, Command::Io(IoCommand::CancelDocument(ticket)));
            paint_documents(ui, &state.files);
        }
    }
}

fn active_file_tab(ui: &MainWindow) -> Option<i32> {
    (ui.get_ready()
        && ui.get_active_page() == UiPage::Io
        && !ui.get_pool_open()
        && !ui.get_update_open()
        && !ui.get_inspecting_disabled())
    .then(|| ui.get_io_tab())
}

pub(crate) fn image_key(
    ui: &MainWindow,
    modifiers: ModifiersState,
    key: &Key,
    repeat: bool,
) -> EventResult {
    if active_file_tab(ui) != Some(1) || ui.get_io_editing() {
        return EventResult::Propagate;
    }
    let files = ui.global::<IoFiles>();
    match key {
        Key::Named(NamedKey::Escape) if files.get_zoom() > 1.0 => files.set_zoom(1.0),
        Key::Character(c)
            if modifiers == ModifiersState::CONTROL && c.eq_ignore_ascii_case("v") =>
        {
            if !repeat {
                files.invoke_paste_image();
            }
        }
        _ => return EventResult::Propagate,
    }
    EventResult::PreventDefault
}

// Software rendering scales bitmap textures with nearest-neighbor sampling.
// Fit to physical pixels off the UI thread, coalescing resize and zoom requests.
fn bind_preview(ui: &MainWindow) {
    use std::sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    };
    type Request = (u64, SharedPixelBuffer<Rgba8Pixel>, u32, u32);
    // Only the newest pending frame owns pixels. Clearing the selection also
    // releases it synchronously, even while the worker is resizing another.
    let pending = Arc::new(Mutex::new(None::<Request>));
    // Posted callbacks hold only the slot. A new selection can discard even
    // a completed 8 MP preview while the UI thread is still processing events.
    let ready = Arc::new(Mutex::new(None));
    let worker = std::cell::OnceCell::new();
    let serial = Arc::new(AtomicU64::new(0));
    let weak = ui.as_weak();
    ui.global::<IoFiles>()
        .on_resize_preview(move |frame, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let files = ui.global::<IoFiles>();
            if frame.size().width != 0
                && (!files.get_image_selected() || frame != displayed_image(&files))
            {
                return;
            }
            let ticket = serial.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            pending.lock().expect("preview slot poisoned").take();
            ready.lock().expect("preview result poisoned").take();
            files.set_fitted_preview(Image::default());
            let size = frame.size();
            if w <= 0 || h <= 0 || size.width == 0 || size.height == 0 {
                return;
            }
            let scale = (w as f64 / size.width as f64).min(h as f64 / size.height as f64);
            // Limit the backing bitmap at high DPI / 4x zoom, independent of the export.
            let scale = scale.min((8_000_000. / (size.width as f64 * size.height as f64)).sqrt());
            let width = (size.width as f64 * scale).round().max(1.) as u32;
            let height = (size.height as f64 * scale).round().max(1.) as u32;
            if (width, height) == (size.width, size.height) {
                return;
            }
            let Some(pixels) = frame.to_rgba8() else {
                return;
            };
            let sender = worker.get_or_init(|| {
                let (tx, rx) = mpsc::sync_channel(1);
                let pending = pending.clone();
                let ready = ready.clone();
                let weak = weak.clone();
                let serial = serial.clone();
                std::thread::Builder::new()
                    .name("image-preview".into())
                    .spawn(move || {
                        while let Ok(()) = rx.recv() {
                            let Some((ticket, pixels, width, height)) =
                                pending.lock().expect("preview slot poisoned").take()
                            else {
                                continue;
                            };
                            let Some(rgba) = bs_docs::InPlaceImageRenderer::resize_preview_rgba(
                                pixels.as_bytes(),
                                pixels.width(),
                                pixels.height(),
                                width,
                                height,
                            ) else {
                                continue;
                            };
                            drop(pixels);
                            if serial.load(Ordering::Relaxed) != ticket {
                                continue;
                            }
                            let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                                &rgba, width, height,
                            );
                            drop(rgba);
                            {
                                let mut slot = ready.lock().expect("preview result poisoned");
                                if serial.load(Ordering::Relaxed) != ticket {
                                    continue;
                                }
                                *slot = Some(buffer);
                            }
                            let ready = ready.clone();
                            let serial = serial.clone();
                            let _ = weak.upgrade_in_event_loop(move |ui| {
                                let files = ui.global::<IoFiles>();
                                if !files.get_image_selected()
                                    || serial.load(Ordering::Relaxed) != ticket
                                {
                                    return;
                                }
                                let result = ready.lock().expect("preview result poisoned").take();
                                if let Some(buffer) = result {
                                    files.set_fitted_preview(Image::from_rgba8(buffer));
                                }
                            });
                        }
                    })
                    .ok()
                    .map(|_| tx)
            });
            if let Some(sender) = sender {
                *pending.lock().expect("preview slot poisoned") =
                    Some((ticket, pixels, width, height));
                let _ = sender.try_send(());
            }
        });
}

fn confirm_model(ui: &MainWindow) -> &'static str {
    tr(
        english(ui),
        "请先确认翻译模型",
        "Confirm the translation model first.",
    )
}

fn request(ui: &MainWindow) -> DocumentRequest {
    DocumentRequest {
        source_language: language(ui.get_source_index()).into(),
        target_language: language(ui.get_target_index() + 1).into(),
        model_id: None,
    }
}

fn preview(bytes: &[u8], width: u32, height: u32) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        bytes, width, height,
    ))
}

fn captured_frame(image: Image) -> Option<bs_platform::CapturedFrame> {
    let buffer = image.to_rgba8()?;
    Some(bs_platform::CapturedFrame {
        width: buffer.width(),
        height: buffer.height(),
        rgba: buffer.as_bytes().to_vec(),
    })
}

fn displayed_frame(files: &IoFiles<'_>) -> Option<bs_platform::CapturedFrame> {
    captured_frame(displayed_image(files))
}

fn displayed_image(files: &IoFiles<'_>) -> Image {
    if files.get_show_original() {
        files.get_original_image()
    } else {
        files.get_translated_image()
    }
}

fn show_frame(files: &IoFiles<'_>, original: bool) {
    // Slint's changed request runs later. Retire both the displayed thumbnail
    // and any pending result before changing the source, even at equal sizes.
    if files.get_show_original() != original || !files.get_image_selected() {
        files.invoke_resize_preview(Image::default(), 0, 0);
        files.set_show_original(original);
    }
}

fn clear_image(files: &IoFiles<'_>, state: &mut FileUiState) {
    state.image_file = None;
    files.set_image_selected(false);
    files.set_original_image(Image::default());
    clear_translation(files, state);
}

fn clear_translation(files: &IoFiles<'_>, state: &mut FileUiState) {
    state.image_export = None;
    state.detected_source_language.clear();
    files.set_has_image(false);
    show_frame(files, true);
    files.set_zoom(1.0);
    files.set_image_status("".into());
    files.set_translated_image(Image::default());
    state.ocr_lines = Vec::new();
    #[cfg(windows)]
    state.ocr_engine.clear();
    state.overflow_translation = None;
    files.set_has_overflow(false);
    files.set_image_source("".into());
}

pub(crate) fn on_io_event(ui: &MainWindow, state: &mut FileUiState, event: IoEvent) {
    let files = ui.global::<IoFiles>();
    let en = english(ui);
    match event {
        IoEvent::LanguagesSaved(source, target, saved) => {
            crate::translation_ui::finish_language_save(ui, &source, &target, saved);
        }
        IoEvent::Image(ticket, outcome)
            if ticket == state.image_ticket && files.get_image_busy() =>
        {
            files.set_image_busy(false);
            match outcome {
                Ok(outcome) => {
                    let result = outcome.result;
                    // The view already owns the original. Release the worker's
                    // pixels before allocating Slint's translated buffer.
                    drop(result.original_rgba);
                    files.set_translated_image(preview(
                        &result.translated_rgba,
                        result.translated_width,
                        result.translated_height,
                    ));
                    files.set_has_image(true);
                    show_frame(&files, false);
                    files.set_image_source(result.source_text.into());
                    state.detected_source_language = result.detected_source_language;
                    state.ocr_lines = result.source_lines;
                    #[cfg(windows)]
                    {
                        state.ocr_engine = result.ocr_name;
                    }
                    state.overflow_translation =
                        (result.omitted_blocks > 0).then_some(result.translated_text);
                    files.set_has_overflow(state.overflow_translation.is_some());
                    files.set_image_status(if state.overflow_translation.is_some() {
                        tr(en, "部分译文放不下，导出保留对应原文。点「完整译文」查看。", "Some translations did not fit. Export keeps the original in those areas. Open Full text to read them.")
                    } else { "" }.into());
                    state.image_export = Some(outcome.export);
                }
                Err(error) => files.set_image_status(feedback::error(&error, en).into()),
            }
        }
        IoEvent::Document(ticket, result) => {
            let Some(job) = state.documents.iter_mut().find(|job| job.ticket == ticket) else {
                return;
            };
            if job.pending {
                return;
            }
            if let Ok(progress) = &result {
                if progress.history_warning {
                    history_warning(ui);
                }
                if progress.cleanup_warning
                    && !job.progress().is_some_and(|old| old.cleanup_warning)
                {
                    toast(
                        ui,
                        tr(
                            en,
                            "未能完全清理此文档的临时文件",
                            "Some temporary document files could not be removed.",
                        )
                        .into(),
                        true,
                    );
                }
            }
            job.state = Some(result);
            if !job.busy() {
                job.cancelling = false;
                job.pending = !job
                    .progress()
                    .is_some_and(|p| p.stage == DocumentStage::Completed);
            }
            paint_documents(ui, state);
        }
        _ => {}
    }
}

pub(crate) fn paint_documents(ui: &MainWindow, state: &FileUiState) {
    let files = ui.global::<IoFiles>();
    let en = english(ui);
    files.set_document_can_submit(state.can_submit());
    files.set_has_completed(state.documents.iter().any(|job| {
        job.progress()
            .is_some_and(|p| p.stage == DocumentStage::Completed)
    }));
    files.set_documents(list(state.documents.iter().map(|job| {
        let progress = job.progress();
        let mut status = job.status(en);
        if let Some(p) = progress
            && !p.stage.is_terminal()
            && p.total_units > 0
        {
            status.push_str(&format!(" · {} / {}", p.completed_units, p.total_units));
        }
        crate::slint_generatedMainWindow::DocumentRow {
            ticket: job.ticket,
            name: job
                .path
                .file_name()
                .unwrap_or(job.path.as_os_str())
                .to_string_lossy()
                .as_ref()
                .into(),
            format: job
                .path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_uppercase()
                .into(),
            status: status.into(),
            pending: job.pending,
            busy: job.busy(),
            cancelling: job.cancelling,
            complete: progress.is_some_and(|p| p.stage == DocumentStage::Completed),
            failed: job.failed(),
            retry: job.pending && job.state.is_some(),
        }
    })));
}

fn history_warning(ui: &MainWindow) {
    toast(
        ui,
        tr(
            english(ui),
            "翻译已完成，历史记录未能更新",
            "Translation complete. History could not be updated.",
        )
        .into(),
        true,
    );
}

#[cfg(windows)]
fn pick_native_file(image: bool) -> Result<Option<PathBuf>, ()> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::UI::{
        Controls::Dialogs::{
            CommDlgExtendedError, GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST,
            OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
        },
        Input::KeyboardAndMouse::GetActiveWindow,
    };
    let filter: Vec<u16> = if image {
        "PNG, JPEG, WebP, BMP\0*.png;*.jpg;*.jpeg;*.webp;*.bmp\0\0"
    } else {
        "Word, PowerPoint, Excel, PDF\0*.docx;*.pptx;*.xlsx;*.pdf\0\0"
    }
    .encode_utf16()
    .collect();
    let mut buffer = vec![0u16; 32_768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        // This callback runs on the UI thread when the workbench is active.
        hwndOwner: unsafe { GetActiveWindow() },
        lpstrFilter: filter.as_ptr(),
        lpstrFile: buffer.as_mut_ptr(),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // The filter and output buffer live until the modal dialog returns.
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        return if unsafe { CommDlgExtendedError() } == 0 {
            Ok(None)
        } else {
            Err(())
        };
    }
    let end = buffer.iter().position(|ch| *ch == 0).ok_or(())?;
    Ok(Some(OsString::from_wide(&buffer[..end]).into()))
}

#[cfg(not(windows))]
fn pick_native_file(_image: bool) -> Result<Option<PathBuf>, ()> {
    Ok(None)
}
