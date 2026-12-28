use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use bs_core::{CoreError, HistorySourceKind, ModelPoolState, ModuleId, NewHistoryEntry};
use bs_docs::{
    DocsError, DocumentJob, DocumentJobProgress, DocumentJobQueue, DocumentRequest,
    ImageTranslationResult, ImageTranslationService, InPlaceImageRenderer, MAX_DOCUMENT_JOBS,
};
use bs_platform::diagnostics::{Stage, Trace};
use bs_storage::{ResultExportService, StorageError, sanitize_result_stem};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tokio::{
    sync::{Mutex, mpsc::UnboundedSender},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use crate::controller::{AppError, AppResult, AppService};

pub enum ImageInput {
    File { path: PathBuf, bytes: Arc<Vec<u8>> },
    Clipboard(SharedPixelBuffer<Rgba8Pixel>),
}

impl ImageInput {
    async fn into_bytes(self) -> Result<Arc<Vec<u8>>, DocsError> {
        match self {
            Self::File { bytes, .. } => Ok(bytes),
            Self::Clipboard(pixels) => tokio::task::spawn_blocking(move || {
                InPlaceImageRenderer::encode_rgba_slice(
                    pixels.width(),
                    pixels.height(),
                    pixels.as_bytes(),
                )
            })
            .await?
            .map(Arc::new),
        }
    }
}

/// Read one bounded snapshot for both the initial preview and the OCR request.
pub fn read_image_file(path: &Path) -> AppResult<Vec<u8>> {
    use std::io::Read;
    if !matches!(
        extension(path).as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "bmp"
    ) {
        return Err(CoreError::InvalidImageFormat.into());
    }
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

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

// Reject invalid drops before adding a row. The queue rechecks the file
// and enforces the same bound while staging, even if it changes on disk.
pub(crate) fn check_document(path: &Path) -> Result<(), DocsError> {
    if !matches!(extension(path).as_str(), "docx" | "pptx" | "xlsx" | "pdf") {
        return Err(DocsError::DocumentFormat);
    }
    let meta = path.metadata()?;
    if !meta.is_file() || !(1..=50 * 1024 * 1024).contains(&meta.len()) {
        return Err(DocsError::DocumentSize);
    }
    Ok(())
}

pub enum IoCommand {
    TranslateImage(i32, ImageInput, DocumentRequest),
    CancelImage,
    SaveImage(ImageExport),
    SaveOriginal(String, bs_platform::CapturedFrame),
    SubmitDocument(i32, PathBuf, DocumentRequest),
    CancelDocument(i32),
}

pub enum IoUpdate {
    Image(
        i32,
        String,
        String,
        Trace,
        AppResult<Box<ImageTranslationResult>>,
    ),
    Document(i32, AppResult<DocumentJobProgress>),
    Saved(AppResult<PathBuf>),
}

pub enum IoEvent {
    LanguagesSaved(String, String, bool),
    Image(i32, AppResult<Box<ImageOutcome>>),
    Document(i32, AppResult<DocumentJobProgress>),
}

pub struct ImageOutcome {
    pub result: ImageTranslationResult,
    pub export: ImageExport,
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
    image_lane: Arc<Mutex<()>>,
    pending_submissions: CancellationToken,
    documents: HashMap<i32, Running>,
}

struct Running {
    ticket: i32,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

// Aborting a JoinHandle does not stop a running blocking codec. Keep its slot
// until that codec returns. Superseded waiters must release their input now.
async fn run_image<T>(
    lane: &Mutex<()>,
    stop: &CancellationToken,
    work: impl Future<Output = T>,
) -> Option<T> {
    let _exclusive = tokio::select! {
        biased;
        () = stop.cancelled() => return None,
        guard = lane.lock() => guard,
    };
    let result = work.await;
    (!stop.is_cancelled()).then_some(result)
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
                let trace = Trace::start();
                trace.step(Stage::ImageQueue);
                let stop = CancellationToken::new();
                let token = stop.clone();
                // Freeze the route before the worker (including clipboard encoding) can yield.
                let submitted = service.settings.pool_for_translation(ModuleId::IoTranslate);
                let lane = self.image_lane.clone();
                let task = tokio::spawn(async move {
                    let stem = match &input {
                        ImageInput::File { path, .. } => path
                            .file_stem()
                            .and_then(|part| part.to_str())
                            .unwrap_or("image"),
                        ImageInput::Clipboard(_) => "clipboard",
                    };
                    let stem = format!("{}_translated", sanitize_result_stem(stem, 36));
                    let work =
                        service.translate_submitted_image(input, &request, submitted, &token);
                    let result =
                        run_image(&lane, &token, bs_providers::with_trace(trace, work)).await;
                    if let Some(result) = result {
                        let _ = completed.send(IoUpdate::Image(
                            ticket,
                            request.target_language,
                            stem,
                            trace,
                            result.map(Box::new),
                        ));
                    }
                });
                self.image = Some(Running { ticket, stop, task });
            }
            IoCommand::CancelImage => self.cancel_image(),
            IoCommand::SaveOriginal(stem, frame) => {
                let directory = service.settings.general().map(|s| s.results_directory);
                tokio::spawn(async move {
                    let saved = tokio::task::spawn_blocking(move || {
                        let png = InPlaceImageRenderer::encode_rgba(
                            frame.width,
                            frame.height,
                            frame.rgba,
                        )?;
                        service.save_translated_image(
                            &directory?,
                            &ImageExport {
                                stem,
                                png: png.into(),
                                history_id: None,
                            },
                        )
                    })
                    .await
                    .map_err(DocsError::from)
                    .map_err(AppError::from)
                    .and_then(|r| r);
                    let _ = completed.send(IoUpdate::Saved(saved));
                });
            }
            IoCommand::SaveImage(export) => {
                if let Err(error) =
                    service
                        .settings
                        .general()
                        .map_err(AppError::from)
                        .and_then(|s| {
                            service
                                .history_queue()
                                .submit(crate::history_work::Work::Image(
                                    export,
                                    s.results_directory,
                                ))
                        })
                {
                    let _ = completed.send(IoUpdate::Saved(Err(error)));
                }
            }
            IoCommand::SubmitDocument(ticket, path, request) => {
                // A repeated submit must not detach a running task or replace its token.
                if self.documents.contains_key(&ticket) {
                    return;
                }
                let trace = Trace::start();
                if self.documents.len() >= MAX_DOCUMENT_JOBS {
                    trace.outcome(
                        Stage::DocumentSubmit,
                        bs_platform::diagnostics::ErrorCode::Busy,
                    );
                    let _ = completed
                        .send(IoUpdate::Document(ticket, Err(DocsError::QueueFull.into())));
                    return;
                }
                let stop = CancellationToken::new();
                let token = stop.clone();
                let submission = service.submit_document(&path, request, token);
                let submitting = self.pending_submissions.clone();
                let task = tokio::spawn(async move {
                    // The controller may drain a second command before first polling us.
                    // A change after this check still cannot redirect the frozen submission.
                    if submitting.is_cancelled() {
                        trace.outcome(
                            Stage::DocumentSubmit,
                            bs_platform::diagnostics::ErrorCode::Cancelled,
                        );
                        let _ = completed
                            .send(IoUpdate::Document(ticket, Err(DocsError::Cancelled.into())));
                        return;
                    }
                    match bs_providers::with_trace(trace, submission).await {
                        Ok(mut job) => loop {
                            let state = job.progress.borrow_and_update().clone();
                            let terminal = state.stage.is_terminal();
                            let _ = completed.send(IoUpdate::Document(ticket, Ok(state)));
                            // Even after export the history writer may report a late failure.
                            if job.progress.changed().await.is_err() {
                                if terminal {
                                    break;
                                }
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
            IoCommand::CancelDocument(ticket) => {
                // Staging and the queue share this token throughout the attempt.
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

    pub(crate) fn cancel_image(&mut self) {
        if let Some(job) = self.image.take() {
            job.stop.cancel();
        }
    }

    pub fn route_changed(&mut self) {
        self.cancel_image();
        std::mem::take(&mut self.pending_submissions).cancel();
    }

    pub fn cancel_all(&mut self) {
        self.route_changed();
        for job in self.documents.values() {
            job.stop.cancel();
        }
    }

    pub async fn shutdown(&mut self) {
        self.cancel_all();
        // A cancelled image may still be inside a blocking decode or render.
        drop(self.image_lane.lock().await);
        for (_, job) in self.documents.drain() {
            let _ = job.task.await;
        }
    }
}

impl AppService {
    #[cfg(test)]
    pub fn translate_image_bytes(
        &self,
        png_bytes: Vec<u8>,
        request: &DocumentRequest,
        stop: &CancellationToken,
    ) -> impl Future<Output = AppResult<ImageTranslationResult>> {
        let submitted = self.settings.pool_for_translation(ModuleId::IoTranslate);
        let input = ImageInput::File {
            path: PathBuf::new(),
            bytes: Arc::new(png_bytes),
        };
        self.translate_submitted_image(input, request, submitted, stop)
    }

    async fn translate_submitted_image(
        &self,
        input: ImageInput,
        request: &DocumentRequest,
        submitted: Result<ModelPoolState, StorageError>,
        stop: &CancellationToken,
    ) -> AppResult<ImageTranslationResult> {
        // The document service owns diagnostics once it enters the pipeline.
        let (pool, bytes, network) = async {
            let pool = submitted?;
            let bytes = input.into_bytes().await?;
            Ok::<_, AppError>((pool, bytes, self.network()?))
        }
        .await
        .inspect_err(|error| error.diagnose(bs_providers::current_trace(), Stage::ImagePipeline))?;
        let service = ImageTranslationService::new(&self.settings, &network.ocr, &network.router);
        Ok(service
            .translate_workspace(bytes, request, &pool, stop)
            .await?)
    }

    pub fn finish_image(
        &self,
        mut result: ImageTranslationResult,
        target: String,
        stem: String,
        trace: Trace,
    ) -> ImageOutcome {
        let history_id = self.enqueue_history_traced(
            NewHistoryEntry {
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
            },
            trace,
        );
        let export = ImageExport {
            png: std::mem::take(&mut result.translated_png).into(),
            stem,
            history_id,
        };
        ImageOutcome { result, export }
    }

    pub fn save_translated_image(
        &self,
        directory: &Path,
        export: &ImageExport,
    ) -> AppResult<PathBuf> {
        let path = ResultExportService::save_binary(directory, &export.stem, "png", &export.png)?;
        self.link_export(path, export.history_id.as_deref())
    }

    pub fn submit_document(
        self: &Arc<Self>,
        path: &Path,
        request: DocumentRequest,
        stop: CancellationToken,
    ) -> impl Future<Output = AppResult<DocumentJob>> + use<> {
        // A subsequent model edit or history change can precede the first poll.
        let submitted = self.settings.pool_for_translation(ModuleId::IoTranslate);
        let allowed = self
            .settings
            .general()
            .map(|s| s.history_retention != bs_core::HistoryRetention::Off);
        let service = self.clone();
        let path = path.to_owned();
        async move {
            // The queue owns reporting after handoff, including staging failures.
            let prepare = || Ok::<_, AppError>((allowed?, submitted?, service.document_queue()?));
            let (allowed, submitted, queue) = prepare().inspect_err(|error| {
                error.diagnose(bs_providers::current_trace(), Stage::DocumentSubmit)
            })?;
            Ok(queue
                .submit_snapshot(&path, request, stop, allowed, &submitted)
                .await?)
        }
    }

    fn document_queue(self: &Arc<Self>) -> AppResult<&DocumentJobQueue> {
        let network = self.network()?;
        let queue = self.documents.get_or_init(|| {
            let service = Arc::downgrade(self);
            DocumentJobQueue::with_history_writer(
                self.paths.clone(),
                self.settings.clone(),
                network.router.clone(),
                network.ocr.clone(),
                move |entry, retention| {
                    service
                        .upgrade()
                        .map_or(bs_docs::HistoryWrite::Finished(false), |service| {
                            service.document_history(entry, retention)
                        })
                },
            )
        });
        Ok(queue)
    }

    #[cfg(test)]
    pub fn cancel_document(&self, job: &str) {
        if let Some(queue) = self.documents.get() {
            queue.cancel(job);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        sync::oneshot,
        time::{Duration, timeout},
    };

    #[tokio::test]
    async fn image_replacements_release_waiters_but_never_overlap_a_running_codec() {
        let lane = Arc::new(Mutex::new(()));
        let first = CancellationToken::new();
        let (started, active) = oneshot::channel();
        let (release, blocked) = oneshot::channel();
        let old = tokio::spawn({
            let lane = lane.clone();
            let stop = first.clone();
            async move {
                run_image(&lane, &stop, async {
                    tokio::task::spawn_blocking(move || {
                        started.send(()).unwrap();
                        blocked.blocking_recv().unwrap();
                    })
                    .await
                    .unwrap()
                })
                .await
            }
        });
        active.await.unwrap();
        first.cancel();

        timeout(Duration::from_secs(5), async {
            for _ in 0..256 {
                let stop = CancellationToken::new();
                let queued = run_image(&lane, &stop, async { panic!("cancelled codec ran") });
                let cancel = async {
                    tokio::task::yield_now().await;
                    stop.cancel();
                };
                let (result, ()) = tokio::join!(queued, cancel);
                assert!(result.is_none());
            }
        })
        .await
        .unwrap();

        let latest = CancellationToken::new();
        let job = run_image(&lane, &latest, async { 42 });
        tokio::pin!(job);
        tokio::select! {
            biased;
            _ = &mut job => panic!("started before old pixels were released"),
            () = tokio::task::yield_now() => (),
        }
        release.send(()).unwrap();
        assert!(old.await.unwrap().is_none());
        assert_eq!(job.await, Some(42));
    }

    #[tokio::test]
    async fn clipboard_png_preserves_shared_pixels_and_rejects_invalid_lengths() {
        let rgba = [12u8, 37, 189, 255, 32, 240, 121, 11];
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, 2, 1);
        let encoded = ImageInput::Clipboard(pixels.clone())
            .into_bytes()
            .await
            .unwrap();
        assert_eq!(
            encoded.as_slice(),
            InPlaceImageRenderer::encode_rgba(2, 1, rgba.to_vec()).unwrap()
        );
        assert_eq!(pixels.as_bytes(), rgba);
        assert!(InPlaceImageRenderer::encode_rgba_slice(2, 1, &rgba[..7]).is_err());
    }
}
