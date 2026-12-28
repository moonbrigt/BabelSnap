use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use bs_core::{
    ModelAsset, OcrLine,
    catalog::{
        RAPID_BASE_FILES, RAPID_DIRECTORY, RAPID_MULTILANG, RapidOcrDownload, rapid_package,
    },
};
use bs_platform::{CapturedFrame, diagnostics::Stage};
use bs_providers::ProviderError;
use tokio::sync::{Mutex, watch};

use crate::onnx::OnnxRapidOcr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RapidOcrStatus {
    pub loaded: bool,
    pub model_id: Option<String>,
    pub idle_unload_secs: u64,
}

pub use bs_storage::RapidOcrFiles;

pub trait RapidOcrBackend: Send + Sync {
    fn load(&self, files: &RapidOcrFiles) -> Result<Box<dyn RapidOcrSession>, ProviderError>;
}

pub trait RapidOcrSession: Send {
    fn recognize(&mut self, bytes: &[u8]) -> Result<Vec<OcrLine>, ProviderError>;

    fn recognize_frame(&mut self, frame: &CapturedFrame) -> Result<Vec<OcrLine>, ProviderError> {
        self.recognize(&crate::encode_frame(frame)?)
    }
}

struct Resident {
    id: String,
    files: RapidOcrFiles,
    extension: bool,
    session: Box<dyn RapidOcrSession>,
    last_used: Instant,
}

#[derive(Default)]
struct State {
    resident: Option<Resident>,
    reaper_running: bool,
}

struct Slot {
    directory: PathBuf,
    backend: Arc<dyn RapidOcrBackend>,
    state: Arc<Mutex<State>>,
    timeout: watch::Sender<Duration>,
    status: watch::Sender<RapidOcrStatus>,
}

#[derive(Clone)]
pub struct RapidOcrSlot(Arc<Slot>);

impl RapidOcrSlot {
    pub fn new(models_dir: &Path, idle_timeout: Duration) -> Self {
        Self::with_backend(models_dir, idle_timeout, Arc::new(OnnxRapidOcr))
    }

    pub fn with_backend(
        models_dir: &Path,
        idle_timeout: Duration,
        backend: Arc<dyn RapidOcrBackend>,
    ) -> Self {
        let (status, _) = watch::channel(RapidOcrStatus {
            loaded: false,
            model_id: None,
            idle_unload_secs: idle_timeout.as_secs(),
        });
        let (timeout, _) = watch::channel(idle_timeout);
        Self(Arc::new(Slot {
            directory: models_dir.join(RAPID_DIRECTORY),
            backend,
            state: Arc::default(),
            timeout,
            status,
        }))
    }

    pub fn status(&self) -> RapidOcrStatus {
        self.0.status.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<RapidOcrStatus> {
        self.0.status.subscribe()
    }

    pub fn set_idle_timeout(&self, timeout: Duration) {
        self.0
            .status
            .send_modify(|status| status.idle_unload_secs = timeout.as_secs());
        self.0.timeout.send_replace(timeout);
    }

    pub async fn unload(&self) {
        self.unload_if(|_| true).await;
    }

    pub async fn invalidate_extension(&self) {
        self.unload_if(|resident| resident.extension).await;
    }

    async fn unload_if(&self, should_unload: impl FnOnce(&Resident) -> bool + Send + 'static) {
        let mut state = self.0.state.clone().lock_owned().await;
        if state.resident.as_ref().is_some_and(should_unload) {
            let slot = self.0.clone();
            let _ = tokio::task::spawn_blocking(move || {
                state.resident = None;
                slot.publish(None);
            })
            .await;
        }
    }

    pub fn base_files_present(&self) -> bool {
        self.missing_base_files().next().is_none()
    }

    pub fn missing_base_files(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.missing_files(&RAPID_BASE_FILES)
    }

    pub fn missing_files(
        &self,
        files: &'static [RapidOcrDownload; 4],
    ) -> impl Iterator<Item = &'static str> + '_ {
        files
            .iter()
            .filter(|file| !bs_storage::rapid_file_present(&self.0.directory, file))
            .map(|file| file.file_name)
    }

    pub async fn update_base_files<T>(&self, operation: impl Future<Output = T>) -> T {
        let mut state = self.0.state.clone().lock_owned().await;
        if state.resident.is_some() {
            let slot = self.0.clone();
            state = tokio::task::spawn_blocking(move || {
                state.resident = None;
                slot.publish(None);
                state
            })
            .await
            .expect("dropping a resident OCR session must not panic");
        }
        let result = operation.await;
        drop(state);
        result
    }

    pub fn extension_files_present(&self, model: &ModelAsset) -> bool {
        self.resolve_files(model).is_ok()
    }

    fn resolve_files(&self, model: &ModelAsset) -> Result<RapidOcrFiles, ProviderError> {
        if model.provider_key == RAPID_MULTILANG
            && (model.install_state == bs_core::ModelInstallState::Error
                || !bs_providers::downloads::rapid_recognizer_present(model))
        {
            return Err(ProviderError::NotInstalled(
                "RapidOCR 识别文件缺失或校验失败，请重新下载或导入".into(),
            ));
        }
        if let Some(manifest) = rapid_package(&model.provider_key) {
            let missing = self.missing_files(manifest).collect::<Vec<_>>();
            if !missing.is_empty() {
                return Err(ProviderError::NotInstalled(format!(
                    "请在 OCR 模型池下载或导入所选 RapidOCR 模型包。缺少或不完整：{}",
                    missing.join("、")
                )));
            }
        }
        RapidOcrFiles::for_asset(&self.0.directory, model)
            .filter(|files| files.all_present())
            .ok_or_else(|| {
                ProviderError::NotInstalled("RapidOCR 缺少检测、方向分类、识别或字典文件".into())
            })
    }

    pub async fn recognize(
        &self,
        model: &ModelAsset,
        image: Vec<u8>,
    ) -> Result<Vec<OcrLine>, ProviderError> {
        self.run(model, move |session| session.recognize(&image))
            .await
            .map(|(lines, _)| lines)
    }

    pub async fn recognize_frame(
        &self,
        model: &ModelAsset,
        frame: Arc<CapturedFrame>,
    ) -> Result<Vec<OcrLine>, ProviderError> {
        self.recognize_frame_watched(model, frame)
            .await
            .map(|(lines, _)| lines)
    }

    pub(crate) async fn recognize_frame_watched(
        &self,
        model: &ModelAsset,
        frame: Arc<CapturedFrame>,
    ) -> Result<(Vec<OcrLine>, watch::Receiver<RapidOcrStatus>), ProviderError> {
        frame.validate_ocr_pixels()?;
        self.run(model, move |session| session.recognize_frame(&frame))
            .await
    }

    async fn run(
        &self,
        model: &ModelAsset,
        recognize: impl FnOnce(&mut dyn RapidOcrSession) -> Result<Vec<OcrLine>, ProviderError>
        + Send
        + 'static,
    ) -> Result<(Vec<OcrLine>, watch::Receiver<RapidOcrStatus>), ProviderError> {
        let trace = bs_providers::current_trace();
        let queued = Instant::now();
        let mut state = self.0.state.clone().lock_owned().await;
        let extension = model.provider_key == RAPID_MULTILANG;
        let files = self
            .resolve_files(model)
            .inspect_err(|e| trace.outcome(Stage::OcrModelLoad, e.diagnostic_code()))?;
        if !state.reaper_running {
            state.reaper_running = true;
            self.0.start_reaper();
        }
        let slot = self.0.clone();
        let id = model.id.clone();
        tokio::task::spawn_blocking(move || {
            trace.duration(Stage::OcrModelQueue, queued.elapsed());
            if state
                .resident
                .as_ref()
                .is_none_or(|loaded| loaded.id != id || loaded.files != files)
            {
                state.resident = None;
                slot.publish(None);
                let started = Instant::now();
                let session = slot
                    .backend
                    .load(&files)
                    .inspect_err(|e| trace.outcome(Stage::OcrModelLoad, e.diagnostic_code()));
                trace.duration(Stage::OcrModelLoad, started.elapsed());
                state.resident = Some(Resident {
                    id: id.clone(),
                    files,
                    extension,
                    session: session?,
                    last_used: Instant::now(),
                });
                slot.publish(Some(id));
            }
            let resident = state.resident.as_mut().expect("model was loaded");
            let started = Instant::now();
            let result = recognize(resident.session.as_mut())
                .inspect_err(|e| trace.outcome(Stage::OcrInfer, e.diagnostic_code()));
            trace.duration(Stage::OcrInfer, started.elapsed());
            resident.last_used = Instant::now();
            // Subscribe while the resident is still locked. Unload followed by
            // reloading the same model during layout must invalidate these lines.
            result.map(|lines| (lines, slot.status.subscribe()))
        })
        .await
        .map_err(|_| ProviderError::Upstream(502, "RapidOCR 工作线程异常，请重试".into()))?
    }
}

impl Slot {
    fn publish(&self, id: Option<String>) {
        self.status.send_modify(|status| {
            if status.loaded && id.is_none() {
                bs_platform::diagnostics::Trace::start().step(Stage::OcrUnload);
            }
            status.loaded = id.is_some();
            status.model_id = id;
        });
    }

    fn start_reaper(self: &Arc<Self>) {
        let slot = Arc::downgrade(self);
        let mut timeout = self.timeout.subscribe();
        tokio::spawn(async move {
            loop {
                let delay = {
                    let Some(slot) = slot.upgrade() else {
                        return;
                    };
                    let mut state = slot.state.clone().lock_owned().await;
                    let Some(resident) = state.resident.as_ref() else {
                        state.reaper_running = false;
                        return;
                    };
                    let idle = *timeout.borrow_and_update();
                    if !idle.is_zero() && resident.last_used.elapsed() >= idle {
                        let _ = tokio::task::spawn_blocking(move || {
                            state.resident = None;
                            state.reaper_running = false;
                            slot.publish(None);
                        })
                        .await;
                        return;
                    }
                    (!idle.is_zero()).then(|| idle.saturating_sub(resident.last_used.elapsed()))
                };
                tokio::select! {
                    _ = async {
                        if let Some(delay) = delay { tokio::time::sleep(delay).await; }
                        else { std::future::pending::<()>().await; }
                    } => (),
                    update = timeout.changed() => if update.is_err() { return; },
                }
            }
        });
    }
}
