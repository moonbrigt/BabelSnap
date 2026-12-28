use bs_platform::diagnostics::{ErrorCode, Stage};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bs_core::{CoreError, HistoryRetention, HistorySourceKind, ModuleId, NewHistoryEntry};
use bs_ocr::{OcrPoolRouter, TranslationOcrTarget};
use bs_providers::{ProviderError, TranslationRequest, TranslationRouter};
use bs_storage::{
    AppDataPaths, JsonSettingsStore, ResultExportService, SqliteHistoryStore, sanitize_result_stem,
};
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    DocsError, ImageTranslationService, OfficeFormat, OpenXmlDocument, PdfDocumentTranslator,
    error::{cancellable, check_cancel},
    pdf::{PdfImage, PdfPlan},
};

const MAX_INPUT: u64 = 50 * 1024 * 1024;
pub const MAX_DOCUMENT_JOBS: usize = 3;

#[derive(Clone, Debug)]
pub struct DocumentRequest {
    pub source_language: String,
    pub target_language: String,
    pub model_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentStage {
    Queued,
    Extracting,
    Translating,
    Writing,
    Completed,
    Cancelled,
    Failed,
}

impl DocumentStage {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

#[derive(Clone, Debug)]
pub struct DocumentJobProgress {
    pub job_id: String,
    pub stage: DocumentStage,
    pub completed_units: usize,
    pub total_units: usize,
    pub output_path: Option<PathBuf>,
    pub error: Option<Arc<DocsError>>,
    pub history_warning: bool,
    pub cleanup_warning: bool,
}

pub struct DocumentJob {
    pub id: String,
    pub progress: watch::Receiver<DocumentJobProgress>,
}

/// A document is available as soon as it has been exported. A deferred
/// history failure can still update its progress after completion.
pub enum HistoryWrite {
    Finished(bool),
    Pending(tokio::sync::oneshot::Receiver<bool>),
}

pub struct DocumentJobQueue {
    inner: Arc<Queue>,
}

struct Queue {
    paths: AppDataPaths,
    settings: Arc<JsonSettingsStore>,
    router: Arc<TranslationRouter>,
    ocr: Arc<OcrPoolRouter>,
    write_history: Box<dyn Fn(NewHistoryEntry, HistoryRetention) -> HistoryWrite + Send + Sync>,
    slots: Arc<Semaphore>,
    worker: Semaphore,
    active: Mutex<HashMap<String, ActiveJob>>,
}

struct ActiveJob {
    stop: CancellationToken,
    progress: watch::Receiver<DocumentJobProgress>,
}

impl DocumentJobQueue {
    pub fn new(
        paths: AppDataPaths,
        settings: Arc<JsonSettingsStore>,
        router: Arc<TranslationRouter>,
        ocr: Arc<OcrPoolRouter>,
        history: Arc<SqliteHistoryStore>,
    ) -> Self {
        Self::with_history_writer(paths, settings, router, ocr, move |entry, retention| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            HistoryWrite::Finished(history.record(&entry, retention, now).is_ok())
        })
    }

    /// Invoked only after the file is published. A rejected write reports a
    /// warning and must not turn a successful export into a failed job.
    pub fn with_history_writer(
        paths: AppDataPaths,
        settings: Arc<JsonSettingsStore>,
        router: Arc<TranslationRouter>,
        ocr: Arc<OcrPoolRouter>,
        write_history: impl Fn(NewHistoryEntry, HistoryRetention) -> HistoryWrite
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Queue {
                paths,
                settings,
                router,
                ocr,
                write_history: Box::new(write_history),
                slots: Arc::new(Semaphore::new(MAX_DOCUMENT_JOBS)),
                worker: Semaphore::new(1),
                active: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub async fn submit_file(
        &self,
        source: &Path,
        request: DocumentRequest,
        stop: CancellationToken,
    ) -> Result<DocumentJob, DocsError> {
        self.submit_file_with_history(source, request, stop, true)
            .await
    }

    /// The caller may only narrow recording eligibility. Recheck at staging
    /// and publication even if history was enabled when the command arrived.
    pub async fn submit_file_with_history(
        &self,
        source: &Path,
        request: DocumentRequest,
        stop: CancellationToken,
        allowed_at_submission: bool,
    ) -> Result<DocumentJob, DocsError> {
        check_cancel(&stop)?;
        let submitted = self
            .inner
            .settings
            .pool_for_translation(ModuleId::IoTranslate)?;
        self.submit_snapshot(source, request, stop, allowed_at_submission, &submitted)
            .await
    }

    /// Keep the caller's original service selection across deferred staging.
    /// The live pool can veto the job, but cannot supply a replacement target.
    pub async fn submit_snapshot(
        &self,
        source: &Path,
        request: DocumentRequest,
        stop: CancellationToken,
        allowed_at_submission: bool,
        submitted: &bs_core::ModelPoolState,
    ) -> Result<DocumentJob, DocsError> {
        let trace = bs_providers::current_trace();
        trace.outcome(Stage::DocumentSubmit, ErrorCode::Started);
        bs_providers::with_trace(
            trace,
            self.prepare(source, request, stop, allowed_at_submission, submitted),
        )
        .await
        .inspect_err(|e| e.diagnose(trace, Stage::DocumentSubmit))
    }

    async fn prepare(
        &self,
        source: &Path,
        mut request: DocumentRequest,
        stop: CancellationToken,
        allowed_at_submission: bool,
        submitted: &bs_core::ModelPoolState,
    ) -> Result<DocumentJob, DocsError> {
        let trace = bs_providers::current_trace();
        let queue = &self.inner;
        check_cancel(&stop)?;
        let extension = source
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let office = match extension.as_str() {
            "docx" => Some(OfficeFormat::Word),
            "pptx" => Some(OfficeFormat::PowerPoint),
            "xlsx" => Some(OfficeFormat::Excel),
            "pdf" => None,
            _ => return Err(DocsError::DocumentFormat),
        };
        let module = ModuleId::IoTranslate;
        let current = queue.settings.pool_for_translation(module)?;
        let route = submitted
            .resolve_module_translation(module)
            .ok_or(CoreError::InvalidBinding)?;
        let model_id = request
            .model_id
            .get_or_insert_with(|| route.asset.id.clone());
        let model = submitted.asset(model_id)?.clone();
        if current.resolve_module_translation(module) != Some(route)
            || current.asset(model_id)? != &model
        {
            return Err(DocsError::Cancelled);
        }
        // A text-only PDF can proceed without OCR. If there are images, never
        // adopt a service that was unavailable or unconfirmed at submission.
        let ocr_target = if office.is_none() {
            TranslationOcrTarget::capture(submitted, module)
        } else {
            None
        };
        let history_enabled = allowed_at_submission
            && queue.settings.general()?.history_retention != HistoryRetention::Off;
        let slot = queue
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| DocsError::QueueFull)?;
        let jobs = queue.paths.data_root.join("jobs");
        tokio::fs::create_dir_all(&jobs).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let workspace = tempfile::Builder::new()
            .prefix(&id)
            .rand_bytes(0)
            .tempdir_in(jobs)?;
        let input = workspace.path().join(format!("input.{extension}"));
        let source_path = source.to_owned();
        let stage_stop = stop.clone();
        let workspace = tokio::task::spawn_blocking(move || {
            stage(&source_path, &input, &stage_stop)?;
            Ok::<_, DocsError>(workspace)
        })
        .await??;
        check_cancel(&stop)?;

        let stem = sanitize_result_stem(
            source
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("document"),
            36,
        );
        let (progress, receiver) = watch::channel(DocumentJobProgress {
            job_id: id.clone(),
            stage: DocumentStage::Queued,
            completed_units: 0,
            total_units: 0,
            output_path: None,
            error: None,
            history_warning: false,
            cleanup_warning: false,
        });
        queue.active.lock().expect("document queue lock").insert(
            id.clone(),
            ActiveJob {
                stop: stop.clone(),
                progress: receiver.clone(),
            },
        );
        let job = Job {
            queue: queue.clone(),
            progress,
            stop,
            request,
            workspace,
            extension,
            office,
            stem,
            model,
            ocr_target,
            history_enabled,
        };
        tokio::spawn(async move {
            let _slot = slot;
            bs_providers::with_trace(trace, job.finish()).await;
        });
        Ok(DocumentJob {
            id,
            progress: receiver,
        })
    }

    pub fn cancel(&self, id: &str) {
        if let Some(job) = self
            .inner
            .active
            .lock()
            .expect("document queue lock")
            .get(id)
        {
            job.stop.cancel();
        }
    }

    pub async fn cancel_all_and_wait(&self) {
        let jobs: Vec<_> = self
            .inner
            .active
            .lock()
            .expect("document queue lock")
            .values()
            .map(|job| {
                job.stop.cancel();
                job.progress.clone()
            })
            .collect();
        for mut progress in jobs {
            let _ = progress.wait_for(|event| event.stage.is_terminal()).await;
        }
    }
}

fn stage(source: &Path, destination: &Path, stop: &CancellationToken) -> Result<(), DocsError> {
    check_cancel(stop)?;
    let metadata = fs::metadata(source)?;
    if !metadata.is_file() || !(1..=MAX_INPUT).contains(&metadata.len()) {
        return Err(DocsError::DocumentSize);
    }
    let mut input = File::open(source)?.take(MAX_INPUT + 1);
    let mut output = File::options()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let mut buffer = vec![0; 64 * 1024];
    let mut total = 0;
    loop {
        check_cancel(stop)?;
        let size = input.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        total += size as u64;
        if total > MAX_INPUT {
            return Err(DocsError::DocumentSize);
        }
        output.write_all(&buffer[..size])?;
    }
    if total == 0 {
        return Err(DocsError::DocumentSize);
    }
    Ok(())
}

struct Job {
    queue: Arc<Queue>,
    progress: watch::Sender<DocumentJobProgress>,
    stop: CancellationToken,
    request: DocumentRequest,
    workspace: tempfile::TempDir,
    extension: String,
    office: Option<OfficeFormat>,
    stem: String,
    model: bs_core::ModelAsset,
    ocr_target: Option<TranslationOcrTarget>,
    history_enabled: bool,
}

impl Job {
    async fn finish(self) {
        let trace = bs_providers::current_trace();
        trace.step(Stage::DocumentRun);
        let result = self.run().await;
        match &result {
            Ok(_) => trace.outcome(Stage::DocumentRun, ErrorCode::Ok),
            Err(error) => error.diagnose(trace, Stage::DocumentRun),
        }
        let mut pending = None;
        let cleanup_warning = self
            .workspace
            .close()
            .inspect_err(|e| trace.io(Stage::DocumentCleanup, e))
            .is_err();
        let id = self.progress.borrow().job_id.clone();
        self.progress.send_modify(|state| {
            state.cleanup_warning = cleanup_warning;
            match result {
                Ok((path, warning)) => {
                    state.stage = DocumentStage::Completed;
                    state.completed_units = state.total_units;
                    state.output_path = Some(path);
                    match warning {
                        HistoryWrite::Finished(saved) => {
                            if !saved {
                                trace.outcome(Stage::DocumentHistory, ErrorCode::Storage);
                            }
                            state.history_warning = !saved;
                        }
                        HistoryWrite::Pending(receipt) => pending = Some(receipt),
                    }
                }
                Err(DocsError::Cancelled) => state.stage = DocumentStage::Cancelled,
                Err(error) => {
                    state.stage = DocumentStage::Failed;
                    state.error = Some(Arc::new(error));
                }
            }
        });
        self.queue
            .active
            .lock()
            .expect("document queue lock")
            .remove(&id);
        if let Some(receipt) = pending {
            let progress = self.progress;
            tokio::spawn(async move {
                if !receipt.await.unwrap_or(false) {
                    trace.outcome(Stage::DocumentHistory, ErrorCode::Storage);
                    progress.send_modify(|state| state.history_warning = true);
                }
            });
        }
    }

    async fn run(&self) -> Result<(PathBuf, HistoryWrite), DocsError> {
        let _worker = tokio::select! {
            biased;
            () = self.stop.cancelled() => return Err(DocsError::Cancelled),
            permit = self.queue.worker.acquire() => permit.expect("document worker stays open"),
        };
        let started = Instant::now();
        let mut history = NewHistoryEntry {
            source_kind: HistorySourceKind::IoDocument,
            source_app: Some("BabelSnap".into()),
            source_language: self.request.source_language.clone(),
            target_language: self.request.target_language.clone(),
            source_text: String::new(),
            translated_text: String::new(),
            translation_model: self.model.name.clone(),
            ocr_engine_name: None,
            latency_ms: 0,
            result_file_path: None,
        };
        let root = self.workspace.path();
        let output = root.join(format!("output.{}", self.extension));
        self.update(DocumentStage::Extracting, 0, 0);
        if let Some(format) = self.office {
            let input = root.join(format!("input.{}", self.extension));
            let stop = self.stop.clone();
            bs_providers::current_trace().step(Stage::OfficeExtract);
            let mut package = tokio::task::spawn_blocking(move || {
                OpenXmlDocument::extract(&input, format, &stop)
            })
            .await??;
            let total = package.unit_count();
            if total == 0 {
                return Err(DocsError::NoDocumentText);
            }
            self.update(DocumentStage::Translating, 0, total);
            let detected = OnceLock::new();
            package
                .translate(&self.stop, |index, total, text| {
                    let request = self.translation_request(text);
                    self.translate_office_unit(index, total, request, &detected)
                })
                .await?;
            if let Some(source) = detected.into_inner() {
                history.source_language = source;
            }
            for (source, translated) in package.translated_units() {
                add_text(&mut history.source_text, source);
                add_text(&mut history.translated_text, translated);
            }
            self.update(DocumentStage::Writing, 0, 0);
            let stop = self.stop.clone();
            let path = output.clone();
            bs_providers::current_trace().step(Stage::OfficeRefill);
            tokio::task::spawn_blocking(move || package.refill(&path, &stop)).await??;
        } else {
            self.translate_pdf(root, &mut history).await?;
        }
        check_cancel(&self.stop)?;
        history.latency_ms = started.elapsed().as_millis() as i64;
        let queue = self.queue.clone();
        let stop = self.stop.clone();
        let trace = bs_providers::current_trace();
        trace.step(Stage::DocumentExport);
        let stem = format!("{}_translated", self.stem);
        let extension = self.extension.clone();
        let history_enabled = self.history_enabled;
        tokio::task::spawn_blocking(move || {
            bs_providers::with_trace_sync(trace, || {
                queue.publish(&stem, &extension, &output, &stop, history_enabled, history)
            })
        })
        .await?
    }

    async fn translate(
        &self,
        text: &str,
        history: &mut NewHistoryEntry,
    ) -> Result<String, DocsError> {
        let request = self.translation_request(text.to_owned());
        let reply = cancellable(
            &self.stop,
            self.queue
                .router
                .translate_with_model(&request, &self.model),
        )
        .await?;
        history.source_language = reply.detected_source_language;
        add_text(&mut history.source_text, text);
        add_text(&mut history.translated_text, &reply.translated_text);
        Ok(reply.translated_text)
    }

    fn translation_request(&self, text: String) -> TranslationRequest {
        TranslationRequest {
            text,
            source_language: self.request.source_language.clone(),
            target_language: self.request.target_language.clone(),
            model_id: self.request.model_id.clone(),
            module_id: Some(ModuleId::IoTranslate),
        }
    }

    async fn translate_office_unit(
        &self,
        index: usize,
        total: usize,
        request: TranslationRequest,
        detected: &OnceLock<String>,
    ) -> Result<String, DocsError> {
        let reply = self
            .queue
            .router
            .translate_with_model(&request, &self.model)
            .await?;
        if index == 0 {
            let _ = detected.set(reply.detected_source_language);
        }
        self.update(DocumentStage::Translating, index + 1, total);
        Ok(reply.translated_text)
    }

    async fn translate_pdf(
        &self,
        root: &Path,
        history: &mut NewHistoryEntry,
    ) -> Result<(), DocsError> {
        let worker = PdfDocumentTranslator::resolve(&self.queue.paths.data_root)?;
        let mut data = worker
            .extract(root, &self.stop, |done, total| {
                self.update(DocumentStage::Extracting, done, total)
            })
            .await?;
        let total = data.units.len() + data.images.len();
        if !data.images.is_empty() {
            let target = self.ocr_target.as_ref().ok_or_else(|| {
                ProviderError::Validation(
                    "提交时未确认 OCR 服务，请确认识别设置后重新提交文档".into(),
                )
            })?;
            target.verify(&self.queue.settings)?;
        }
        self.update(DocumentStage::Translating, 0, total);
        let mut done = 0;
        for unit in &mut data.units {
            let translated = self.translate(&unit.text, history).await?;
            unit.source_text = Some(std::mem::replace(&mut unit.text, translated));
            done += 1;
            self.update(DocumentStage::Translating, done, total);
        }
        let images =
            ImageTranslationService::new(&self.queue.settings, &self.queue.ocr, &self.queue.router);
        let mut replacements = Vec::new();
        for image in data.images {
            check_cancel(&self.stop)?;
            let bytes = STANDARD
                .decode(image.png)
                .map_err(|_| DocsError::PdfExtract)?;
            match images
                .translate_pdf_image(
                    bytes,
                    &self.request,
                    &self.model,
                    self.ocr_target.as_ref().ok_or(CoreError::InvalidBinding)?,
                    &self.stop,
                )
                .await
            {
                Ok((picture, continuation)) => {
                    history.ocr_engine_name = Some(picture.ocr_name);
                    history.source_language = picture.detected_source_language;
                    add_text(&mut history.source_text, &picture.source_text);
                    add_text(&mut history.translated_text, &picture.translated_text);
                    replacements.push(PdfImage {
                        id: image.id,
                        png: STANDARD.encode(picture.translated_png),
                        continuation,
                    });
                }
                Err(DocsError::NoImageText) => {}
                Err(error) => return Err(error),
            }
            done += 1;
            self.update(DocumentStage::Translating, done, total);
        }
        if history.source_text.is_empty() {
            return Err(DocsError::NoDocumentText);
        }
        self.update(DocumentStage::Writing, 0, 0);
        worker
            .refill(
                root,
                PdfPlan {
                    text: data.units,
                    images: replacements,
                },
                &self.stop,
                |done, total| self.update(DocumentStage::Writing, done, total),
            )
            .await
    }

    fn update(&self, stage: DocumentStage, completed_units: usize, total_units: usize) {
        self.progress.send_modify(|state| {
            state.stage = stage;
            state.completed_units = completed_units;
            state.total_units = total_units;
        });
    }
}

impl Queue {
    fn publish(
        &self,
        stem: &str,
        extension: &str,
        output: &Path,
        stop: &CancellationToken,
        history_enabled: bool,
        mut history: NewHistoryEntry,
    ) -> Result<(PathBuf, HistoryWrite), DocsError> {
        let settings = self.settings.general()?;
        check_cancel(stop)?;
        let path = ResultExportService::save_file(
            &settings.results_directory,
            stem,
            extension,
            output,
            || stop.is_cancelled(),
        )
        .map_err(|error| match error {
            bs_storage::StorageError::Io(ref io)
                if io.kind() == std::io::ErrorKind::Interrupted && stop.is_cancelled() =>
            {
                DocsError::Cancelled
            }
            error => error.into(),
        })?;
        // The file is published. Finish linking it to history when cancellation comes late.
        history.result_file_path = Some(path.clone());
        let write = self.published_history(
            history_enabled && settings.history_retention != HistoryRetention::Off,
            history,
        );
        Ok((path, write))
    }

    fn published_history(&self, allowed: bool, history: NewHistoryEntry) -> HistoryWrite {
        // Copy and sync may take seconds. A change to Off during that time
        // must not be bypassed by the settings used to choose the directory.
        if !allowed {
            return HistoryWrite::Finished(true);
        }
        match self.settings.general() {
            Ok(settings) if settings.history_retention == HistoryRetention::Off => {
                HistoryWrite::Finished(true)
            }
            Ok(settings) => (self.write_history)(history, settings.history_retention),
            Err(_) => HistoryWrite::Finished(false),
        }
    }
}

fn add_text(acc: &mut String, text: &str) {
    if !acc.is_empty() {
        acc.push('\n');
    }
    acc.push_str(text);
}

#[cfg(test)]
mod tests;
