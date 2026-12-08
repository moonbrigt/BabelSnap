use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use bs_core::{CoreError, HistorySourceKind, ModuleId, NewHistoryEntry};
use bs_docs::{
    DocsError, DocumentJob, DocumentJobProgress, DocumentJobQueue, DocumentRequest,
    ImageTranslationResult, ImageTranslationService, InPlaceImageRenderer, MAX_DOCUMENT_JOBS,
};
use bs_storage::{ResultExportService, sanitize_result_stem};
use tokio::{sync::mpsc::UnboundedSender, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::controller::{AppError, AppResult, AppService};

pub enum ImageInput {
    File {
        path: PathBuf,
        bytes: Vec<u8>,
    },
    Clipboard {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

/// Read one bounded snapshot for both the initial preview and the OCR request.
pub fn read_image_file(path: &Path) -> AppResult<Vec<u8>> {
    use std::io::Read;
    const MAX_BYTES: u64 = 20 * 1024 * 1024;
    let file = std::fs::File::open(path).map_err(DocsError::from)?;
    let meta = file.metadata().map_err(DocsError::from)?;
    if !meta.is_file() || !(1..=MAX_BYTES).contains(&meta.len()) {
        return Err(CoreError::InvalidImageSize.into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(DocsError::from)?;
    bs_core::validate_image_payload(&bytes)?;
    Ok(bytes)
}

pub enum IoCommand {
    TranslateImage(i32, ImageInput, DocumentRequest),
    CancelImage,
    SaveImage(ImageExport),
    SaveOriginal(String, bs_platform::CapturedFrame),
    SubmitDocument(i32, PathBuf, DocumentRequest),
    CancelDocument(i32, Option<String>),
}

pub enum IoUpdate {
    Image(i32, String, String, AppResult<Box<ImageTranslationResult>>),
    Document(i32, AppResult<DocumentJobProgress>),
    Saved(AppResult<PathBuf>),
}

pub enum IoEvent {
    Image(i32, AppResult<Box<ImageOutcome>>),
    Document(i32, AppResult<DocumentJobProgress>),
}

pub struct ImageOutcome {
    pub result: ImageTranslationResult,
    pub export: ImageExport,
    pub history_warning: bool,
}

#[derive(Clone)]
pub struct ImageExport {
    pub png: Arc<[u8]>,
    pub stem: String,
    pub history_id: Option<String>,
}

#[derive(Default)]
pub struct IoWork {
    image: Option<Running>,
    documents: HashMap<i32, Running>,
}

struct Running {
    ticket: i32,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl IoWork {
    pub fn handle(
        &mut self,
        command: IoCommand,
        service: &Arc<AppService>,
        completed: UnboundedSender<IoUpdate>,
    ) {
        let service = service.clone();
        match command {
            IoCommand::TranslateImage(ticket, input, request) => {
                self.cancel_image();
                let stop = CancellationToken::new();
                let token = stop.clone();
                let task = tokio::spawn(async move {
                    let stem = match &input {
                        ImageInput::File { path, .. } => path
                            .file_stem()
                            .and_then(|part| part.to_str())
                            .unwrap_or("image"),
                        ImageInput::Clipboard { .. } => "clipboard",
                    };
                    let stem = format!("{}_translated", sanitize_result_stem(stem, 36));
                    let result = match input {
                        ImageInput::File { bytes, .. } => {
                            service.translate_image_bytes(bytes, &request, &token).await
                        }
                        ImageInput::Clipboard {
                            width,
                            height,
                            rgba,
                        } => {
                            service
                                .translate_clipboard(width, height, rgba, &request, &token)
                                .await
                        }
                    };
                    let _ = completed.send(IoUpdate::Image(
                        ticket,
                        request.target_language,
                        stem,
                        result.map(Box::new),
                    ));
                });
                self.image = Some(Running { ticket, stop, task });
            }
            IoCommand::CancelImage => self.cancel_image(),
            IoCommand::SaveOriginal(stem, frame) => {
                tokio::spawn(async move {
                    let saved = tokio::task::spawn_blocking(move || {
                        let png = InPlaceImageRenderer::encode_rgba(
                            frame.width,
                            frame.height,
                            frame.rgba,
                        )?;
                        service.save_translated_image(&ImageExport {
                            stem,
                            png: png.into(),
                            history_id: None,
                        })
                    })
                    .await
                    .map_err(DocsError::from)
                    .map_err(AppError::from)
                    .and_then(|r| r);
                    let _ = completed.send(IoUpdate::Saved(saved));
                });
            }
            IoCommand::SaveImage(export) => {
                tokio::spawn(async move {
                    let saved =
                        tokio::task::spawn_blocking(move || service.save_translated_image(&export))
                            .await
                            .map_err(DocsError::from)
                            .map_err(AppError::from)
                            .and_then(|result| result);
                    let _ = completed.send(IoUpdate::Saved(saved));
                });
            }
            IoCommand::SubmitDocument(ticket, path, request) => {
                if self.documents.len() >= MAX_DOCUMENT_JOBS {
                    let _ = completed
                        .send(IoUpdate::Document(ticket, Err(DocsError::QueueFull.into())));
                    return;
                }
                let stop = CancellationToken::new();
                let token = stop.clone();
                let task = tokio::spawn(async move {
                    match service.submit_document(&path, request, token).await {
                        Ok(mut job) => loop {
                            let state = job.progress.borrow_and_update().clone();
                            let terminal = state.stage.is_terminal();
                            let _ = completed.send(IoUpdate::Document(ticket, Ok(state)));
                            if terminal {
                                break;
                            }
                            if job.progress.changed().await.is_err() {
                                let _ = completed.send(IoUpdate::Document(
                                    ticket,
                                    Err(AppError::Message("document-interrupted")),
                                ));
                                break;
                            }
                        },
                        Err(error) => {
                            let _ = completed.send(IoUpdate::Document(ticket, Err(error)));
                        }
                    }
                });
                self.documents
                    .insert(ticket, Running { ticket, stop, task });
            }
            IoCommand::CancelDocument(ticket, id) => {
                if let Some(id) = id {
                    service.cancel_document(&id);
                }
                if let Some(running) = self.documents.get(&ticket) {
                    running.stop.cancel();
                }
            }
        }
    }

    pub fn finish_image(&mut self, ticket: i32) -> bool {
        if self.image.as_ref().is_some_and(|job| job.ticket == ticket) {
            self.image = None;
            true
        } else {
            false
        }
    }

    pub fn finish_document(&mut self, ticket: i32) {
        self.documents.remove(&ticket);
    }

    fn cancel_image(&mut self) {
        if let Some(job) = self.image.take() {
            job.stop.cancel();
            job.task.abort();
        }
    }

    pub async fn shutdown(&mut self) {
        self.cancel_image();
        for job in self.documents.values() {
            job.stop.cancel();
        }
        for (_, job) in self.documents.drain() {
            let _ = job.task.await;
        }
    }
}

impl AppService {
    pub async fn translate_image_bytes(
        &self,
        png_bytes: Vec<u8>,
        request: &DocumentRequest,
        stop: &CancellationToken,
    ) -> AppResult<ImageTranslationResult> {
        self.settings.pool_for_translation(ModuleId::IoTranslate)?;
        let network = self.network()?;
        let service = ImageTranslationService::new(&self.settings, &network.ocr, &network.router);
        Ok(service
            .translate(
                png_bytes,
                &request.source_language,
                &request.target_language,
                stop,
            )
            .await?)
    }

    async fn translate_clipboard(
        &self,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        request: &DocumentRequest,
        stop: &CancellationToken,
    ) -> AppResult<ImageTranslationResult> {
        self.settings.pool_for_translation(ModuleId::IoTranslate)?;
        let bytes = tokio::task::spawn_blocking(move || {
            InPlaceImageRenderer::encode_rgba(width, height, rgba)
        })
        .await
        .map_err(DocsError::from)??;
        self.translate_image_bytes(bytes, request, stop).await
    }

    pub fn finish_image(
        &self,
        mut result: ImageTranslationResult,
        target: String,
        stem: String,
    ) -> ImageOutcome {
        let history_id = self.record_translation(&NewHistoryEntry {
            source_kind: HistorySourceKind::IoImage,
            source_app: Some("BabelSnap".into()),
            source_language: result.detected_source_language.clone(),
            target_language: target,
            source_text: result.source_text.clone(),
            translated_text: result.translated_text.clone(),
            translation_model: result.model_name.clone(),
            ocr_engine_name: Some(result.ocr_name.clone()),
            latency_ms: result.latency_ms as i64,
            result_file_path: None,
        });
        let history_warning = history_id.is_err();
        let export = ImageExport {
            png: std::mem::take(&mut result.translated_png).into(),
            stem,
            history_id: history_id.unwrap_or_default(),
        };
        ImageOutcome {
            result,
            export,
            history_warning,
        }
    }

    pub fn save_translated_image(&self, export: &ImageExport) -> AppResult<PathBuf> {
        let path = ResultExportService::save_binary(
            &self.settings.general()?.results_directory,
            &export.stem,
            "png",
            &export.png,
        )?;
        if let Some(id) = &export.history_id {
            self.history()?
                .set_result_file(id, &path)
                .map_err(|error| AppError::ExportHistoryLink(path.clone(), error))?;
        }
        Ok(path)
    }

    pub async fn submit_document(
        &self,
        path: &Path,
        request: DocumentRequest,
        stop: CancellationToken,
    ) -> AppResult<DocumentJob> {
        self.settings.pool_for_translation(ModuleId::IoTranslate)?;
        let network = self.network()?;
        let history = self.history()?;
        let queue = self.documents.get_or_init(|| {
            DocumentJobQueue::new(
                self.paths.clone(),
                self.settings.clone(),
                network.router.clone(),
                network.ocr.clone(),
                history,
            )
        });
        Ok(queue.submit_file(path, request, stop).await?)
    }

    pub fn cancel_document(&self, job: &str) {
        if let Some(queue) = self.documents.get() {
            queue.cancel(job);
        }
    }
}
