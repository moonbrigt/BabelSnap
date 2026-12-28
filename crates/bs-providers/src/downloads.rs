use bs_platform::diagnostics::{Detail, ErrorCode, Operation, OperationKind, Stage};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use bs_core::{
    APP_NAME, APP_VERSION, CoreError, ModelAsset, ModelDownloadProgress, ModelDownloadSource,
    ModelInstallState, ModelKind, ModelPoolCatalog, ModelSource,
};
use bs_storage::{AppDataPaths, JsonSettingsStore, StorageError};
use reqwest::{Client, StatusCode, Url, header, redirect::Policy};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use crate::{ProviderError, signing::random_hex};

use bs_core::catalog::{RAPID_MULTILANG, rapid_package as package_files};

mod rapid_package;
mod vision;
pub use vision::vision_files_present;

// A registered path can be replaced outside the app after import.
fn regular_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file() && !metadata.is_symlink()
}

pub fn rapid_recognizer_present(asset: &ModelAsset) -> bool {
    asset.local_file_path.as_ref().is_some_and(|path| {
        path.symlink_metadata()
            .is_ok_and(|meta| regular_file(&meta) && meta.len() > 0)
    })
}

const MAX_BYTES: u64 = 12 * 1024 * 1024 * 1024;

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum ModelDownloadError {
    #[error("此模型没有可用的下载来源")]
    Unavailable,
    #[error("此模型正在下载或修改")]
    Busy,
    #[error("无法下载模型，请检查网络后重试")]
    Network,
    #[error("下载超过模型文件大小限制")]
    TooLarge,
    #[error("模型文件 SHA-256 校验失败")]
    Checksum,
    #[error("目标位置有内容不同的文件")]
    Existing,
    #[error("模型下载已取消")]
    Cancelled,
    #[error("请选择有效的 GGUF 模型文件")]
    InvalidGguf,
    #[error("请选择有效的 ONNX 模型文件")]
    InvalidOnnx,
    #[error("请选择含所选 RapidOCR 模型包文件的文件夹，或选择其中一个文件")]
    InvalidRapidImport,
    #[error("{0} 校验失败，请选择 RapidAI v3.10.0 的对应文件")]
    RapidImportChecksum(&'static str),
    #[error("无法读写模型文件，请检查目录权限和剩余空间")]
    File,
    #[error("无法更新模型池，请检查配置目录权限")]
    Settings(#[from] StorageError),
    #[error(transparent)]
    Core(#[from] CoreError),
}

impl ModelDownloadError {
    pub fn diagnostic_code(&self) -> ErrorCode {
        match self {
            Self::Unavailable => ErrorCode::Unavailable,
            Self::Busy => ErrorCode::Busy,
            Self::Network => ErrorCode::Network,
            Self::TooLarge => ErrorCode::PayloadTooLarge,
            Self::Checksum | Self::RapidImportChecksum(_) => ErrorCode::Checksum,
            Self::Existing => ErrorCode::Conflict,
            Self::Cancelled => ErrorCode::Cancelled,
            Self::File => ErrorCode::Io,
            Self::Settings(e) => e.diagnostic().0,
            _ => ErrorCode::Validation,
        }
    }
}

impl From<io::Error> for ModelDownloadError {
    fn from(error: io::Error) -> Self {
        crate::current_trace().io(Stage::ModelDownload, &error);
        Self::File
    }
}

impl From<ProviderError> for ModelDownloadError {
    fn from(_: ProviderError) -> Self {
        Self::File
    }
}

type Result<T> = std::result::Result<T, ModelDownloadError>;

struct Active {
    cancel: CancellationToken,
    finished: watch::Receiver<bool>,
}

pub struct ModelDownloadService {
    directory: PathBuf,
    settings: Arc<JsonSettingsStore>,
    active: Mutex<BTreeMap<String, Active>>,
    progress: broadcast::Sender<ModelDownloadProgress>,
}

impl ModelDownloadService {
    pub fn new(paths: &AppDataPaths, settings: Arc<JsonSettingsStore>) -> Self {
        let (progress, _) = broadcast::channel(64);
        Self {
            directory: paths.models_dir.clone(),
            settings,
            active: Mutex::new(BTreeMap::new()),
            progress,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ModelDownloadProgress> {
        self.progress.subscribe()
    }

    pub fn is_downloading(&self, id: &str) -> bool {
        self.active
            .lock()
            .expect("model download lock poisoned")
            .contains_key(id)
    }

    /// Reserve the operation before returning so an immediate cancel can reach the job.
    pub fn start_download(
        self: &Arc<Self>,
        id: &str,
        prefer_mirror: bool,
    ) -> Result<JoinHandle<Result<PathBuf>>> {
        let model = self.settings.pool()?.asset(id)?.clone();
        self.start(model, prefer_mirror)
    }

    fn start(
        self: &Arc<Self>,
        model: ModelAsset,
        prefer_mirror: bool,
    ) -> Result<JoinHandle<Result<PathBuf>>> {
        let mut active = self.active.lock().expect("model download lock poisoned");
        if active.contains_key(&model.id) {
            return Err(ModelDownloadError::Busy);
        }
        let vision = model.vision_package();
        let single = if model.has_rapid_package() || vision.is_some() {
            None
        } else {
            let (source, path) = self.destination(&model)?;
            Some((source.clone(), path))
        };
        let file_lock = match &single {
            None if vision.is_some() => self.vision_lock()?,
            Some((_, path)) if model.provider_key != RAPID_MULTILANG => lock_file(path)?,
            _ => lock_file(&self.rapid_directory().join("package"))?,
        };
        let cancel = CancellationToken::new();
        let (done, finished) = watch::channel(false);
        active.insert(
            model.id.clone(),
            Active {
                cancel: cancel.clone(),
                finished,
            },
        );
        drop(active);

        let service = self.clone();
        let job = DownloadJob {
            service: service.clone(),
            id: model.id.clone(),
            done,
            file_lock: Some(file_lock),
            terminal: None,
        };
        let trace = crate::current_trace();
        Ok(tokio::spawn(crate::with_trace(trace, async move {
            let mut job = job;
            let mut operation = Operation::start_traced(
                trace,
                OperationKind::Download,
                None,
                std::time::Instant::now(),
            );
            if let Some(op) = &mut operation {
                op.model(&model);
                op.count(1);
            }
            trace.outcome(Stage::ModelDownload, ErrorCode::Started);
            let (result, terminal) = match single {
                Some((source, path)) if model.id == RAPID_MULTILANG => {
                    service
                        .download_rapid_package(
                            &model,
                            Some((&source, &path, prefer_mirror)),
                            cancel,
                        )
                        .await
                }
                Some((source, path)) => {
                    service
                        .run(&model, &source, &path, prefer_mirror, cancel)
                        .await
                }
                None if let Some(package) = vision => {
                    service
                        .download_vision(&model, package.sources(), cancel)
                        .await
                }
                None => service.download_rapid_package(&model, None, cancel).await,
            };
            job.terminal = Some(terminal);
            if let Some(op) = operation {
                op.finish(
                    result
                        .as_ref()
                        .err()
                        .map_or(ErrorCode::Ok, ModelDownloadError::diagnostic_code),
                );
            }
            result
        })))
    }

    pub fn cancel(&self, id: &str) {
        if let Some(active) = self
            .active
            .lock()
            .expect("model download lock poisoned")
            .get(id)
        {
            active.cancel.cancel();
        }
    }

    pub async fn cancel_and_wait(&self, id: &str) {
        let finished = self
            .active
            .lock()
            .expect("model download lock poisoned")
            .get(id)
            .map(|active| {
                active.cancel.cancel();
                active.finished.clone()
            });
        if let Some(mut finished) = finished {
            let _ = finished.wait_for(|value| *value).await;
        }
    }

    pub async fn delete_model(&self, id: &str) -> Result<()> {
        self.cancel_and_wait(id).await;
        let model = match self.settings.pool()?.asset(id) {
            Ok(model) if model.source == ModelSource::LocalManaged => model.clone(),
            Ok(_) => return Err(ModelDownloadError::Unavailable),
            Err(CoreError::UnknownModel) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if !model.is_built_in {
            self.settings
                .update_pool(|pool| match pool.remove_custom_asset(id) {
                    Err(CoreError::UnknownModel) => Ok(pool.clone()),
                    result => result,
                })?;
            return Ok(());
        }
        if let Some(package) = model.vision_package() {
            return self.delete_vision(&model, package);
        }
        if model.has_rapid_package() {
            return self.delete_rapid_package(&model);
        }
        let (_, destination) = self.destination(&model)?;
        let _lock = if model.provider_key == RAPID_MULTILANG {
            lock_file(&self.rapid_directory().join("package"))?
        } else {
            lock_file(&destination)?
        };
        remove_if_present(&destination.with_added_extension("part"))?;
        let staged = destination.with_added_extension("deleting");
        let moved = model.local_file_path.as_ref() == Some(&destination)
            && model.install_state == ModelInstallState::Ready
            && destination.is_file()
            && !(model.provider_key == RAPID_MULTILANG
                && self
                    .retained_rapid_files(&model.id)?
                    .contains(&fs::canonicalize(&destination)?));
        if moved {
            if staged.exists() {
                return Err(ModelDownloadError::Busy);
            }
            fs::rename(&destination, &staged)?;
        }
        if let Err(error) = set_download_state(
            &self.settings,
            &model,
            ModelInstallState::NotInstalled,
            None,
        ) {
            if moved {
                fs::rename(&staged, &destination)?;
            }
            return Err(error);
        }
        remove_if_present(&staged)
    }

    pub fn import_local_gguf(&self, path: &Path, display_name: &str) -> Result<ModelAsset> {
        let _lock = self.vision_lock()?;
        self.import(path, display_name, "local-gguf", ModelKind::Translation)
    }

    pub fn import_local_ocr(&self, path: &Path) -> Result<ModelAsset> {
        // Serialize new path claims with the package writer's ownership check.
        let _lock = lock_file(&self.rapid_directory().join("package"))?;
        self.import(path, "", "rapidocr-multilang", ModelKind::Ocr)
    }

    /// Keep existing built-in file registrations supported alongside separately imported models.
    pub async fn attach_local_file(&self, id: &str, path: &Path) -> Result<()> {
        let model = self.settings.pool()?.asset(id)?.clone();
        if model.has_rapid_package() {
            let directory = self.rapid_directory();
            let path = path.to_path_buf();
            let files = package_files(id).ok_or(ModelDownloadError::Unavailable)?;
            let settings = self.settings.clone();
            let package_lock = lock_file(&directory.join("package"))?;
            return tokio::task::spawn_blocking(move || {
                let _lock = package_lock;
                let pool = rapid_package::package_pool(&settings)?;
                if rapid_package::import(&directory, &path, files, pool.assets())? {
                    set_download_state(&settings, &model, ModelInstallState::Ready, None)?;
                }
                Ok(())
            })
            .await
            .map_err(|_| ModelDownloadError::File)?;
        }
        let _vision_lock = if model.kind == ModelKind::Translation {
            Some(self.vision_lock()?)
        } else {
            None
        };
        let (source, destination) = self.destination(&model)?;
        let _lock = if model.provider_key == RAPID_MULTILANG {
            lock_file(&self.rapid_directory().join("package"))?
        } else {
            lock_file(&destination)?
        };
        if model.kind == ModelKind::Ocr && !regular_file(&path.symlink_metadata()?) {
            return Err(ModelDownloadError::InvalidOnnx);
        }
        let (path, _) = validate_import(path, model.kind)?;
        if model.kind == ModelKind::Ocr {
            let mut file = tokio::fs::File::open(&path).await?;
            let hash = digest(&mut file).await?;
            if !matches_hash(hash, &source.sha256) {
                return Err(ModelDownloadError::Checksum);
            }
        }
        set_download_state(
            &self.settings,
            &model,
            ModelInstallState::Imported,
            Some(path),
        )
    }

    fn import(
        &self,
        path: &Path,
        name: &str,
        provider: &str,
        kind: ModelKind,
    ) -> Result<ModelAsset> {
        let (path, size) = validate_import(path, kind)?;
        let mut model = ModelPoolCatalog::default_assets()
            .into_iter()
            .find(|asset| asset.provider_key == provider)
            .expect("local import provider is catalogued");
        model.id = format!("{provider}-{}", random_hex::<16>()?);
        model.name = if name.trim().is_empty() {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        } else {
            name.trim().into()
        };
        model.local_file_path = Some(path);
        model.size_bytes = Some(size);
        model.is_built_in = false;
        model.is_mandatory = false;
        model.is_recommended = false;
        model.badge = None;
        model.install_state = ModelInstallState::Imported;
        model.download = None;
        self.settings.update_pool(|pool| {
            if let Some(existing) = pool.assets().iter().find(|asset| {
                !asset.is_built_in
                    && asset.source == ModelSource::LocalManaged
                    && asset.kind == kind
                    && asset.local_file_path == model.local_file_path
            }) {
                model = existing.clone();
                Ok(pool.clone())
            } else {
                pool.upsert_asset(model.clone())
            }
        })?;
        Ok(model)
    }

    fn destination<'a>(&self, asset: &'a ModelAsset) -> Result<(&'a ModelDownloadSource, PathBuf)> {
        let source = asset
            .download
            .as_ref()
            .filter(|_| {
                asset.is_built_in
                    && asset.source == ModelSource::LocalManaged
                    && !asset.is_mandatory
            })
            .ok_or(ModelDownloadError::Unavailable)?;
        let name = Path::new(&source.file_name);
        if name.file_name() != Some(name.as_os_str())
            || source.file_name.contains(':')
            || source.sha256.len() != 64
            || !source.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(ModelDownloadError::Unavailable);
        }
        let mut path = self.directory.join(name);
        if asset.provider_key == RAPID_MULTILANG && asset.local_file_path.as_ref() != Some(&path) {
            path = self.rapid_directory().join(name);
        }
        Ok((source, path))
    }

    async fn run(
        &self,
        model: &ModelAsset,
        source: &ModelDownloadSource,
        destination: &Path,
        mirror: bool,
        cancel: CancellationToken,
    ) -> (Result<PathBuf>, ModelDownloadProgress) {
        let mut progress = ModelDownloadProgress {
            model_id: model.id.clone(),
            bytes_downloaded: 0,
            total_bytes: model.size_bytes,
            percent: model.size_bytes.map(|_| 0),
            state: ModelInstallState::Downloading,
            error_message: None,
        };
        let _ = self.progress.send(progress.clone());
        let partial = destination.with_added_extension("part");
        let transfer = async {
            if destination.is_file() {
                let mut file = tokio::fs::File::open(destination).await?;
                if !matches_hash(digest(&mut file).await?, &source.sha256) {
                    return Err(ModelDownloadError::Existing);
                }
                let size = file.metadata().await?.len();
                return Ok(size);
            }
            let client = download_client()?;
            fetch(&client, source, &partial, mirror, |bytes, total| {
                progress.bytes_downloaded = bytes;
                progress.total_bytes = total;
                progress.percent = total
                    .filter(|&n| n > 0)
                    .map(|n| (bytes.saturating_mul(100) / n).min(99) as u8);
                let _ = self.progress.send(progress.clone());
            })
            .await
        };
        // The transfer owns the partial-file handle. Drop it before cleaning up or renaming.
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ModelDownloadError::Cancelled),
            result = transfer => result,
        };
        let result = result.and_then(|size| {
            if cancel.is_cancelled() {
                return Err(ModelDownloadError::Cancelled);
            }
            let installed = !destination.is_file();
            if installed {
                fs::rename(&partial, destination)?;
            }
            let retained_import = model.install_state == ModelInstallState::Imported
                && model.local_file_path.as_ref().is_some_and(|path| {
                    fs::canonicalize(destination).is_ok_and(|canonical| *path == canonical)
                });
            let state = if retained_import {
                ModelInstallState::Imported
            } else {
                if let Err(error) = set_download_state(
                    &self.settings,
                    model,
                    ModelInstallState::Ready,
                    Some(destination.into()),
                ) {
                    if installed {
                        fs::rename(destination, &partial)?;
                    }
                    return Err(error);
                }
                ModelInstallState::Ready
            };
            progress.bytes_downloaded = size;
            progress.total_bytes = Some(size);
            progress.state = state;
            Ok(destination.into())
        });
        let result = match result {
            Err(error) => {
                let cleanup = if matches!(
                    error,
                    ModelDownloadError::Cancelled | ModelDownloadError::Checksum
                ) {
                    remove_if_present(&partial)
                } else {
                    Ok(())
                };
                let state = if matches!(
                    model.install_state,
                    ModelInstallState::Ready | ModelInstallState::Imported
                ) {
                    model.install_state
                } else if matches!(error, ModelDownloadError::Cancelled) && cleanup.is_ok() {
                    ModelInstallState::NotInstalled
                } else {
                    ModelInstallState::Error
                };
                let persist =
                    set_download_state(&self.settings, model, state, model.local_file_path.clone());
                let error = cleanup.and(persist).err().unwrap_or(error);
                progress.state = state;
                if !matches!(error, ModelDownloadError::Cancelled) {
                    progress.error_message = Some(error.to_string());
                }
                Err(error)
            }
            ok => {
                progress.percent = Some(100);
                ok
            }
        };
        (result, progress)
    }
}

fn set_download_state(
    settings: &JsonSettingsStore,
    model: &ModelAsset,
    state: ModelInstallState,
    path: Option<PathBuf>,
) -> Result<()> {
    settings.update_pool(|pool| {
        let mut updated = pool.asset(&model.id)?.clone();
        if updated.local_file_path != model.local_file_path {
            return Err(CoreError::InvalidModelId);
        }
        updated.local_file_path = path;
        updated.install_state = state;
        pool.upsert_asset(updated)
    })?;
    Ok(())
}

struct DownloadJob {
    service: Arc<ModelDownloadService>,
    id: String,
    done: watch::Sender<bool>,
    file_lock: Option<File>,
    terminal: Option<ModelDownloadProgress>,
}

impl Drop for DownloadJob {
    fn drop(&mut self) {
        let mut active = self
            .service
            .active
            .lock()
            .expect("model download lock poisoned");
        drop(self.file_lock.take());
        active.remove(&self.id);
        if let Some(progress) = self.terminal.take() {
            let _ = self.service.progress.send(progress);
        }
        self.done.send_replace(true);
    }
}

fn validate_import(path: &Path, kind: ModelKind) -> Result<(PathBuf, u64)> {
    let (ext, error) = match kind {
        ModelKind::Translation => ("gguf", ModelDownloadError::InvalidGguf),
        ModelKind::Ocr => ("onnx", ModelDownloadError::InvalidOnnx),
    };
    let candidate = || -> Option<(PathBuf, u64)> {
        if !path.extension()?.eq_ignore_ascii_case(ext) {
            return None;
        }
        let path = fs::canonicalize(path).ok()?;
        let mut file = File::open(&path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        if kind == ModelKind::Translation {
            let mut magic = [0; 4];
            file.read_exact(&mut magic).ok()?;
            if magic != *b"GGUF" {
                return None;
            }
        }
        Some((path, meta.len()))
    };
    candidate().ok_or(error)
}

fn lock_file(path: &Path) -> Result<File> {
    fs::create_dir_all(path.parent().ok_or(ModelDownloadError::Unavailable)?)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_added_extension("lock"))?;
    file.try_lock().map_err(|_| ModelDownloadError::Busy)?;
    Ok(file)
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn loopback_http(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
}

fn valid_url(url: &Url) -> bool {
    (url.scheme() == "https" || loopback_http(url))
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
}

fn download_client() -> Result<Client> {
    Client::builder()
        .user_agent(format!("{APP_NAME}/{APP_VERSION}"))
        .referer(false)
        .connect_timeout(Duration::from_secs(8))
        .read_timeout(Duration::from_secs(30))
        .redirect(Policy::custom(|attempt| {
            if valid_url(attempt.url())
                && attempt.previous().len() < 8
                && (attempt.url().scheme() == "https"
                    || attempt.previous().first().is_some_and(|first| {
                        loopback_http(first) && first.origin() == attempt.url().origin()
                    }))
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|_| ModelDownloadError::Network)
}

enum TransferError {
    Fallback,
    Fatal(ModelDownloadError),
}

async fn fetch(
    client: &Client,
    source: &ModelDownloadSource,
    part: &Path,
    mirror: bool,
    mut report: impl FnMut(u64, Option<u64>),
) -> Result<u64> {
    let mut urls = vec![source.primary_url.as_str()];
    if let Some(mirror_url) = &source.mirror_url {
        if mirror {
            urls.insert(0, mirror_url);
        } else {
            urls.push(mirror_url);
        }
    }
    let attempts = urls.len();
    for (index, url) in urls.into_iter().enumerate() {
        crate::current_trace().report(
            Stage::DownloadTransfer,
            ErrorCode::Started,
            Detail::Index(index + 1),
        );
        match receive(client, url, part, source, index + 1 < attempts, &mut report).await {
            Err(TransferError::Fallback) => continue,
            Err(TransferError::Fatal(error)) => return Err(error),
            Ok(size) => return Ok(size),
        }
    }
    Err(ModelDownloadError::Network)
}

impl From<io::Error> for TransferError {
    fn from(error: io::Error) -> Self {
        Self::Fatal(error.into())
    }
}

fn check_length(bytes: u64) -> Result<()> {
    if bytes > MAX_BYTES {
        return Err(ModelDownloadError::TooLarge);
    }
    Ok(())
}

async fn receive(
    client: &Client,
    url: &str,
    part: &Path,
    source: &ModelDownloadSource,
    has_next_source: bool,
    mut report: impl FnMut(u64, Option<u64>),
) -> std::result::Result<u64, TransferError> {
    let url = Url::parse(url)
        .ok()
        .filter(valid_url)
        .ok_or(TransferError::Fatal(ModelDownloadError::Unavailable))?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(part)?;
    let mut size = file.metadata()?.len();
    if size > MAX_BYTES {
        file.set_len(0)?;
        size = 0;
    }
    let request = |offset| {
        let request = client.get(url.clone());
        let request = if offset > 0 {
            request.header(header::RANGE, format!("bytes={offset}-"))
        } else {
            request
        };
        async move {
            request.send().await.map_err(|e| {
                ProviderError::http(e);
                TransferError::Fallback
            })
        }
    };
    let trace = crate::current_trace();
    let record = |status: StatusCode, outcome| {
        trace.report(
            Stage::DownloadTransfer,
            outcome,
            Detail::Http(status.as_u16()),
        );
    };
    let mut response = request(size).await?;
    if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && size > 0 {
        let mut existing = tokio::fs::File::open(part).await?;
        if matches_hash(digest(&mut existing).await?, &source.sha256) {
            record(response.status(), ErrorCode::Ok);
            return Ok(size);
        }
        file.set_len(0)?;
        size = 0;
        record(response.status(), ErrorCode::Fallback);
        response = request(size).await?;
    }
    let status = response.status();
    let rejected = |retryable: bool| {
        if retryable && has_next_source {
            record(status, ErrorCode::Fallback);
            TransferError::Fallback
        } else {
            let code = if status.is_success() {
                ErrorCode::InvalidResponse
            } else {
                ProviderError::status(status.as_u16()).diagnostic_code()
            };
            record(status, code);
            TransferError::Fatal(ModelDownloadError::Network)
        }
    };
    let total = match status {
        StatusCode::OK => {
            file.set_len(0)?;
            size = 0;
            response.content_length()
        }
        StatusCode::PARTIAL_CONTENT if size > 0 => {
            let Some((offset, end, total)) = response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|value| content_range(value.to_str().ok()?))
            else {
                return Err(rejected(true));
            };
            if offset != size || end.checked_add(1) != Some(total) {
                return Err(rejected(true));
            }
            Some(total)
        }
        _ => {
            return Err(rejected(
                status.is_server_error()
                    || status == StatusCode::NOT_FOUND
                    || status == StatusCode::REQUEST_TIMEOUT,
            ));
        }
    };
    record(status, ErrorCode::Ok);
    if let Some(total) = total {
        check_length(total).map_err(TransferError::Fatal)?;
    }

    let mut hash = if size > 0 {
        let mut prefix = tokio::fs::File::open(part).await?;
        digest(&mut prefix).await?
    } else {
        Sha256::new()
    };
    file.seek(SeekFrom::Start(size))?;
    report(size, total);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| TransferError::Fallback)?
    {
        size += chunk.len() as u64;
        check_length(size).map_err(TransferError::Fatal)?;
        file.write_all(&chunk)?;
        hash.update(&chunk);
        report(size, total);
    }
    if total.is_some_and(|total| total != size) {
        return Err(TransferError::Fallback);
    }
    if !matches_hash(hash, &source.sha256) {
        return Err(TransferError::Fatal(ModelDownloadError::Checksum));
    }
    file.sync_all()?;
    Ok(size)
}

fn content_range(header: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = header.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

async fn digest(file: &mut tokio::fs::File) -> io::Result<Sha256> {
    use tokio::io::AsyncReadExt;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok(hash);
        }
        hash.update(&buffer[..read]);
    }
}

fn matches_hash(hash: Sha256, expected: &str) -> bool {
    format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected)
}
