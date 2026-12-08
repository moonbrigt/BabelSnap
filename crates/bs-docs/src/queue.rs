use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bs_core::{CoreError, HistorySourceKind, ModuleId, NewHistoryEntry};
use bs_ocr::OcrPoolRouter;
use bs_providers::{TranslationRequest, TranslationRouter};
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

pub struct DocumentJobQueue {
    inner: Arc<Queue>,
}

struct Queue {
    paths: AppDataPaths,
    settings: Arc<JsonSettingsStore>,
    router: Arc<TranslationRouter>,
    ocr: Arc<OcrPoolRouter>,
    history: Arc<SqliteHistoryStore>,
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
        Self {
            inner: Arc::new(Queue {
                paths,
                settings,
                router,
                ocr,
                history,
                slots: Arc::new(Semaphore::new(MAX_DOCUMENT_JOBS)),
                worker: Semaphore::new(1),
                active: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub async fn submit_file(
        &self,
        source: &Path,
        mut request: DocumentRequest,
        stop: CancellationToken,
    ) -> Result<DocumentJob, DocsError> {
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
        let pool = queue.settings.pool_for_translation(ModuleId::IoTranslate)?;
        let model_id = request.model_id.get_or_insert(
            pool.bindings()
                .get(&ModuleId::IoTranslate)
                .ok_or(CoreError::InvalidBinding)?
                .translation_model_id
                .clone(),
        );
        let model_name = pool.asset(model_id)?.name.clone();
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
            model_name,
        };
        tokio::spawn(async move {
            let _slot = slot;
            job.finish().await;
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
    model_name: String,
}

impl Job {
    async fn finish(self) {
        let result = self.run().await;
        let cleanup_warning = self.workspace.close().is_err();
        let id = self.progress.borrow().job_id.clone();
        self.progress.send_modify(|state| {
            state.cleanup_warning = cleanup_warning;
            match result {
                Ok((path, warning)) => {
                    state.stage = DocumentStage::Completed;
                    state.completed_units = state.total_units;
                    state.output_path = Some(path);
                    state.history_warning = warning;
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
    }

    async fn run(&self) -> Result<(PathBuf, bool), DocsError> {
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
            translation_model: self.model_name.clone(),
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
            tokio::task::spawn_blocking(move || package.refill(&path, &stop)).await??;
        } else {
            self.translate_pdf(root, &mut history).await?;
        }
        check_cancel(&self.stop)?;
        history.latency_ms = started.elapsed().as_millis() as i64;
        let queue = self.queue.clone();
        let stop = self.stop.clone();
        let stem = format!("{}_translated", self.stem);
        let extension = self.extension.clone();
        tokio::task::spawn_blocking(move || {
            let settings = queue.settings.general()?;
            check_cancel(&stop)?;
            let path = ResultExportService::save_file(
                &settings.results_directory,
                &stem,
                &extension,
                &output,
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
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            let warning = queue
                .history
                .record(&history, settings.history_retention, now)
                .is_err();
            Ok((path, warning))
        })
        .await?
    }

    async fn translate(
        &self,
        text: &str,
        history: &mut NewHistoryEntry,
    ) -> Result<String, DocsError> {
        let request = self.translation_request(text.to_owned());
        let reply = cancellable(&self.stop, self.queue.router.translate(&request)).await?;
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
        let reply = self.queue.router.translate(&request).await?;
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
                .translate_pdf_image(bytes, &self.request, &self.stop)
                .await
            {
                Ok(picture) => {
                    history.ocr_engine_name = Some(picture.ocr_name);
                    history.source_language = picture.detected_source_language;
                    add_text(&mut history.source_text, &picture.source_text);
                    add_text(&mut history.translated_text, &picture.translated_text);
                    replacements.push(PdfImage {
                        id: image.id,
                        png: STANDARD.encode(picture.translated_png),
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

fn add_text(acc: &mut String, text: &str) {
    if !acc.is_empty() {
        acc.push('\n');
    }
    acc.push_str(text);
}
