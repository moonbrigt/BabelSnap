use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bs_core::{
    CoreError, GeneralSettings, HistoryEntry, HistoryQuery, HistoryRetention, LabsState,
    ModelAsset, ModelInstallState, ModelKind, ModelPoolState, ModelSource, ModuleBinding, ModuleId,
    NewHistoryEntry, ProviderRegistry, ResolvedBinding, UiLanguage, catalog::RAPID_MULTILANG,
};
use bs_docs::{DocsError, DocumentJobQueue};
use bs_ocr::{OcrPoolRouter, RapidOcrSlot};
use bs_platform::{OsAutoStart, PlatformError};
use bs_providers::{
    LocalLlamaRuntime, ModelDiscoveryService, ModelDownloadError, ModelDownloadService,
    ProviderError, TranslationHttpClient, TranslationRouter,
};
use bs_storage::{
    AppDataPaths, JsonSettingsStore, MarkdownExport, ResultExportService, SecretStore,
    SqliteHistoryStore, StorageError,
};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Download(#[from] ModelDownloadError),
    #[error(transparent)]
    Docs(#[from] DocsError),
    #[error("无法更新开机启动设置：{0}")]
    AutoStart(#[from] PlatformError),
    #[error("已保存到 {}。历史记录中的文件链接更新失败。", .0.display())]
    ExportHistoryLink(PathBuf, #[source] StorageError),
    #[error("{0}")]
    Message(&'static str),
}

impl AppError {
    pub(crate) fn diagnose(
        &self,
        trace: bs_platform::diagnostics::Trace,
        stage: bs_platform::diagnostics::Stage,
    ) {
        use bs_platform::diagnostics::{ErrorCode, Stage};
        let code = match self {
            Self::Docs(error) => return error.diagnose(trace, stage),
            Self::ExportHistoryLink(_, error) | Self::Storage(error) => {
                let (code, detail) = error.diagnostic();
                let stage = if matches!(self, Self::ExportHistoryLink(..)) {
                    Stage::HistoryLink
                } else {
                    stage
                };
                return trace.report(stage, code, detail);
            }
            Self::Core(bs_core::CoreError::InvalidImageSize) => ErrorCode::PayloadTooLarge,
            Self::Core(bs_core::CoreError::InvalidImageFormat) => ErrorCode::InvalidImage,
            Self::Core(_) => ErrorCode::Config,
            Self::Provider(error) => error.diagnostic_code(),
            Self::Download(error) => error.diagnostic_code(),
            Self::Message("history-busy") => ErrorCode::Busy,
            Self::Message("settings-unavailable") => ErrorCode::Config,
            Self::Message("module-disabled") => ErrorCode::Cancelled,
            _ => ErrorCode::Failed,
        };
        trace.outcome(stage, code);
    }
}

pub type AppResult<T> = Result<T, AppError>;

pub struct AppSnapshot {
    pub capture: bs_core::CaptureSettings,
    pub selection: bs_core::SelectionSettings,
    pub general: GeneralSettings,
    pub labs: LabsState,
    pub pool: ModelPoolState,
    pub(crate) model_files: ModelFiles,
    pub configured: BTreeSet<String>,
    pub verified_images: BTreeSet<String>,
    pub unconfirmed_translation_modules: BTreeSet<ModuleId>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ModelFiles {
    pub rapid_missing: BTreeMap<String, Vec<&'static str>>,
    pub rapid_recognizers: BTreeSet<String>,
    pub vision_downloads: BTreeSet<String>,
    unavailable: BTreeSet<String>,
}

pub(crate) struct EffectiveOcr<'a> {
    pub binding: ResolvedBinding<'a>,
    pub fallback: Option<(&'static str, &'static str)>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct ModuleRoute {
    pub text: (String, String, Option<ModelAsset>),
    pub ocr: Option<ModelAsset>,
    pub vision: Option<Option<ModelAsset>>,
}

impl AppSnapshot {
    pub(crate) fn io_route(&self) -> ModuleRoute {
        self.module_route(ModuleId::IoTranslate)
    }

    pub(crate) fn module_route(&self, module: ModuleId) -> ModuleRoute {
        let binding = self.pool.bindings().get(&module);
        let model = self
            .pool
            .resolve_module_translation(module)
            .map(|b| b.asset.clone());
        ModuleRoute {
            text: (
                binding
                    .map(|b| b.source_language.clone())
                    .unwrap_or_default(),
                binding
                    .map(|b| b.target_language.clone())
                    .unwrap_or_default(),
                model,
            ),
            vision: binding
                .filter(|b| b.capture_mode == bs_core::CaptureTranslationMode::Vision)
                .map(|_| self.pool.capture_vision_model().cloned()),
            ocr: self.ocr_engine(module).map(|o| {
                o.fallback
                    .and_then(|(id, _)| self.pool.asset(id).ok())
                    .unwrap_or(o.binding.asset)
                    .clone()
            }),
        }
    }

    pub(crate) fn model_ready(&self, asset: &ModelAsset) -> bool {
        ProviderRegistry::supports_asset(asset)
            && matches!(
                asset.install_state,
                ModelInstallState::Ready | ModelInstallState::Imported
            )
            && !self.model_files.unavailable.contains(&asset.id)
            && (ProviderRegistry::required_keys(asset).is_empty()
                || self.configured.contains(&asset.id))
    }

    pub(crate) fn ocr_engine(&self, module: ModuleId) -> Option<EffectiveOcr<'_>> {
        let binding = self.pool.resolve_module_ocr(module)?;
        let fallback = if self.model_files.unavailable.contains(&binding.asset.id)
            && (module != ModuleId::SilentOcr
                || self.pool.bindings()[&module].allow_native_fallback
                || binding.follows_default)
        {
            OcrPoolRouter::missing_files_fallback(binding.asset)
        } else {
            None
        };
        Some(EffectiveOcr { binding, fallback })
    }
}

pub enum GeneralChange {
    Language(UiLanguage),
    StartOnLogin(bool),
    CloseToTray(bool),
    AutoCheckUpdates(bool),
    ResultsDirectory(PathBuf),
    Retention(HistoryRetention),
}

pub struct AppService {
    pub(crate) paths: AppDataPaths,
    pub(crate) settings: Arc<JsonSettingsStore>,
    pub(crate) secrets: Arc<SecretStore>,
    pub(crate) downloads: Arc<ModelDownloadService>,
    pub(crate) image_checks: Mutex<BTreeMap<String, ModelAsset>>,
    pub(crate) rapid_ocr: RapidOcrSlot,
    pub(crate) history_work: OnceLock<crate::history_work::Queue>,
    history: Mutex<Option<Arc<SqliteHistoryStore>>>,
    http: Mutex<Option<Arc<TranslationHttpClient>>>,
    network: OnceLock<Arc<Network>>,
    pub(crate) documents: OnceLock<DocumentJobQueue>,
}

pub(crate) struct Network {
    pub http: Arc<TranslationHttpClient>,
    pub router: Arc<TranslationRouter>,
    pub ocr: Arc<OcrPoolRouter>,
    pub runtime: Arc<LocalLlamaRuntime>,
    pub discovery: ModelDiscoveryService,
}

impl AppService {
    pub fn open(paths: AppDataPaths) -> AppResult<Self> {
        let secrets = SecretStore::using_platform(&paths);
        Self::with_store(paths, secrets)
    }

    pub(crate) fn with_store(paths: AppDataPaths, secrets: SecretStore) -> AppResult<Self> {
        let settings = Arc::new(JsonSettingsStore::open_with_labs(&paths, |labs| {
            // A thread creation failure cannot prevent startup. The controller
            // retries and reports diagnostics-unavailable once the UI is attached.
            if labs.is_enabled(ModuleId::Developer) {
                let _ = bs_platform::diagnostics::set_developer(&paths.data_root, true);
            }
        })?);
        let general = settings.general()?;
        if !paths.is_isolated && general.start_on_login {
            let migration = std::env::current_exe()
                .map_err(PlatformError::from)
                .and_then(|exe| OsAutoStart::new(bs_core::APP_NAME, exe, false).migrate_enabled());
            if migration.is_err() {
                eprintln!("BabelSnap: 无法更新开机启动项，保留原设置");
            }
        }
        let downloads = Arc::new(ModelDownloadService::new(&paths, settings.clone()));
        let rapid_ocr = RapidOcrSlot::new(
            &paths.models_dir,
            Duration::from_secs(general.rapidocr_idle_unload_secs),
        );
        let service = Self {
            paths,
            settings,
            secrets: Arc::new(secrets),
            downloads,
            image_checks: Mutex::default(),
            rapid_ocr,
            history_work: OnceLock::new(),
            history: Mutex::new(None),
            http: Mutex::new(None),
            network: OnceLock::new(),
            documents: OnceLock::new(),
        };
        service.restore_installed_rapid()?;
        Ok(service)
    }

    pub(crate) fn translation_http(&self) -> AppResult<Arc<TranslationHttpClient>> {
        let mut slot = self.http.lock().map_err(|_| StorageError::LockPoisoned)?;
        if let Some(http) = slot.as_ref() {
            return Ok(http.clone());
        }
        let timing = bs_platform::selection_diag::Timer::start();
        let http = TranslationHttpClient::new().map(Arc::new);
        timing.finish("client_init", if http.is_ok() { "ready" } else { "failed" });
        let http = http?;
        *slot = Some(http.clone());
        Ok(http)
    }

    pub(crate) fn network(&self) -> AppResult<Arc<Network>> {
        // The workbench can open and read local settings without initializing TLS.
        if let Some(network) = self.network.get() {
            return Ok(network.clone());
        }
        let http = self.translation_http()?;
        let runtime = Arc::new(LocalLlamaRuntime::new(
            &self.paths.data_root,
            http.clone(),
            &self.settings.general()?,
        ));
        let router = TranslationRouter::new(
            self.settings.clone(),
            self.secrets.clone(),
            http.clone(),
            runtime.clone(),
        );
        Ok(self
            .network
            .get_or_init(|| {
                Arc::new(Network {
                    http: http.clone(),
                    router: Arc::new(router),
                    ocr: Arc::new(OcrPoolRouter::new(
                        self.settings.clone(),
                        self.secrets.clone(),
                        http.clone(),
                        self.rapid_ocr.clone(),
                    )),
                    runtime,
                    discovery: ModelDiscoveryService::new(http),
                })
            })
            .clone())
    }

    pub(crate) fn current_network(&self) -> Option<&Arc<Network>> {
        self.network.get()
    }

    pub(crate) fn history(&self) -> AppResult<Arc<SqliteHistoryStore>> {
        self.history_for(HistoryRetention::Off)
    }

    pub(crate) fn history_for(
        &self,
        retention: HistoryRetention,
    ) -> AppResult<Arc<SqliteHistoryStore>> {
        let mut ready = self
            .history
            .lock()
            .map_err(|_| StorageError::LockPoisoned)?;
        if let Some(history) = ready.as_ref() {
            return Ok(history.clone());
        }
        let history = Arc::new(SqliteHistoryStore::new(&self.paths));
        history.initialize()?;
        history.purge_expired(retention, now_ms())?;
        *ready = Some(history.clone());
        Ok(history)
    }

    pub(crate) fn model_files(&self) -> AppResult<(ModelPoolState, ModelFiles)> {
        let pool = self.settings.pool()?;
        let files = self.inspect_model_files(&pool);
        Ok((pool, files))
    }

    fn inspect_model_files(&self, pool: &ModelPoolState) -> ModelFiles {
        // Packages share files. Reuse metadata within this scan only, so the
        // next snapshot still detects external repairs and deletions.
        let rapid_dir = self
            .paths
            .models_dir
            .join(bs_core::catalog::RAPID_DIRECTORY);
        let rapid_absent = matches!(rapid_dir.try_exists(), Ok(false));
        let mut present = BTreeMap::new();
        let rapid_missing: BTreeMap<_, Vec<_>> = pool
            .assets()
            .iter()
            .filter_map(|asset| {
                let manifest = bs_core::catalog::rapid_package(&asset.id)?;
                let missing = manifest
                    .iter()
                    .filter(|file| {
                        rapid_absent
                            || !*present
                                .entry((file.file_name, file.size))
                                .or_insert_with(|| bs_storage::rapid_file_present(&rapid_dir, file))
                    })
                    .map(|file| file.file_name)
                    .collect();
                Some((asset.id.clone(), missing))
            })
            .collect();
        let unavailable = pool
            .assets()
            .iter()
            .filter(|asset| asset.source == ModelSource::LocalManaged)
            .filter(|asset| {
                if asset.has_rapid_package() {
                    return !rapid_missing[&asset.id].is_empty();
                }
                if asset.vision_package().is_some() {
                    return !bs_providers::downloads::vision_files_present(asset);
                }
                if asset.provider_key == RAPID_MULTILANG {
                    return !self.rapid_ocr.extension_files_present(asset);
                }
                !asset.local_file_path.as_ref().is_some_and(|path| {
                    path.metadata()
                        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
                })
            })
            .map(|asset| asset.id.clone())
            .collect();
        ModelFiles {
            rapid_missing,
            vision_downloads: pool
                .assets()
                .iter()
                .filter_map(|asset| {
                    let pair = asset.vision_package()?;
                    let dir = self.paths.models_dir.join(&asset.id);
                    if matches!(dir.try_exists(), Ok(false)) {
                        return None;
                    }
                    [pair.model, pair.projector]
                        .iter()
                        .any(|file| {
                            let path = dir.join(file.name);
                            path.is_file() || path.with_added_extension("part").is_file()
                        })
                        .then(|| asset.id.clone())
                })
                .collect(),
            rapid_recognizers: pool
                .assets()
                .iter()
                .filter(|asset| {
                    asset.provider_key == RAPID_MULTILANG
                        && bs_providers::downloads::rapid_recognizer_present(asset)
                })
                .map(|asset| asset.id.clone())
                .collect(),
            unavailable,
        }
    }

    pub fn snapshot(&self) -> AppResult<AppSnapshot> {
        let (pool, files) = self.model_files()?;
        self.snapshot_with_files(pool, files)
    }

    pub(crate) fn snapshot_with_files(
        &self,
        pool: ModelPoolState,
        model_files: ModelFiles,
    ) -> AppResult<AppSnapshot> {
        let pool = pool.with_install_states(|asset| {
            if asset.is_downloadable() && self.downloads.is_downloading(&asset.id) {
                ModelInstallState::Downloading
            } else if asset.has_rapid_package() {
                if model_files.unavailable.contains(&asset.id) {
                    ModelInstallState::NotInstalled
                } else {
                    ModelInstallState::Ready
                }
            } else {
                asset.install_state
            }
        });
        let configured = self.secrets.configured_models(Some(pool.assets()))?;
        let verified_images = {
            let mut checks = self
                .image_checks
                .lock()
                .map_err(|_| StorageError::LockPoisoned)?;
            checks.retain(|id, asset| pool.asset(id).ok() == Some(asset));
            checks.keys().cloned().collect()
        };
        let mut unconfirmed_translation_modules = pool.unconfirmed_translation_modules().clone();
        if pool.bindings()[&ModuleId::Capture].capture_mode
            == bs_core::CaptureTranslationMode::Vision
        {
            unconfirmed_translation_modules.remove(&ModuleId::Capture);
        }
        Ok(AppSnapshot {
            capture: self.settings.capture()?,
            selection: self.settings.selection()?,
            general: self.settings.general()?,
            labs: self.settings.labs()?,
            unconfirmed_translation_modules,
            pool,
            model_files,
            configured,
            verified_images,
        })
    }

    pub fn set_lab(&self, module: ModuleId, enabled: bool) -> AppResult<()> {
        self.settings
            .save_labs(&self.settings.labs()?.with_toggle(module, enabled))?;
        if module == ModuleId::Developer {
            self.configure_diagnostics(enabled)?;
        }
        Ok(())
    }

    pub(crate) fn configure_diagnostics(&self, enabled: bool) -> AppResult<()> {
        bs_platform::diagnostics::set_developer(&self.paths.data_root, enabled)
            .map_err(|_| AppError::Message("diagnostics-unavailable"))
    }

    pub async fn update_general(&self, change: GeneralChange) -> AppResult<()> {
        let mut general = self.settings.general()?;
        let mut purge = false;
        match change {
            GeneralChange::Language(value) => general.ui_language = value,
            GeneralChange::StartOnLogin(value) => {
                general.start_on_login = value;
                if !self.paths.is_isolated {
                    let executable = std::env::current_exe().map_err(PlatformError::from)?;
                    let startup = OsAutoStart::new(bs_core::APP_NAME, executable, false);
                    return self.save_start_on_login(&startup, &general);
                }
            }
            GeneralChange::CloseToTray(value) => general.close_to_tray = value,
            GeneralChange::AutoCheckUpdates(value) => general.auto_check_updates = value,
            GeneralChange::ResultsDirectory(value) => {
                if !value.is_absolute() {
                    return Err(CoreError::InvalidResultsDirectory.into());
                }
                std::fs::create_dir_all(&value).map_err(StorageError::from)?;
                general.results_directory = value;
            }
            GeneralChange::Retention(value) => {
                general.history_retention = value;
                purge = true;
            }
        }
        self.settings.save_general(&general)?;
        let retention = general.history_retention;
        let changed_at = now_ms();
        if purge && retention.cutoff_utc_ms(changed_at).is_some() {
            if let Some(queue) = self.history_work.get() {
                queue.submit(crate::history_work::Work::Purge(retention, changed_at))?;
            } else {
                self.history()?.purge_expired(retention, changed_at)?;
            }
        }
        Ok(())
    }

    pub(crate) fn save_start_on_login(
        &self,
        startup: &OsAutoStart,
        general: &GeneralSettings,
    ) -> AppResult<()> {
        startup.persist_enabled(general.start_on_login, || {
            self.settings.save_general(general)?;
            Ok(())
        })
    }

    pub fn select_module_binding(
        &self,
        binding: ModuleBinding,
        confirm_translation: bool,
    ) -> AppResult<()> {
        self.select_module_binding_confirming(
            binding,
            confirm_translation.then_some(ModelKind::Translation),
        )
    }

    pub(crate) fn select_module_binding_confirming(
        &self,
        binding: ModuleBinding,
        confirm: Option<ModelKind>,
    ) -> AppResult<()> {
        if binding.ocr_model_id != self.binding(binding.module_id)?.ocr_model_id
            && let Some(id) = &binding.ocr_model_id
        {
            self.check_ocr_ready(id)?;
        }
        self.settings.bind_module_confirming(binding, confirm)?;
        Ok(())
    }

    fn check_ocr_ready(&self, id: &str) -> AppResult<()> {
        let snapshot = self.snapshot()?;
        let asset = snapshot.pool.asset(id)?;
        if asset.kind == ModelKind::Ocr && !snapshot.model_ready(asset) {
            return Err(AppError::Message("ocr-not-ready"));
        }
        Ok(())
    }

    /// Called synchronously when accepting a text job, before it can wait on
    /// the worker queue or clipboard. The router rechecks the complete asset.
    pub(crate) fn submitted_text(
        &self,
        module: ModuleId,
        chosen: Option<&str>,
    ) -> AppResult<(ModelAsset, String)> {
        let pool = self.settings.pool_for_translation(module)?;
        let model = pool
            .resolve_module_translation(module)
            .ok_or(CoreError::InvalidBinding)?
            .asset;
        if chosen.is_some_and(|id| id != model.id) {
            return Err(CoreError::InvalidBinding.into());
        }
        Ok((
            model.clone(),
            pool.bindings()[&module].source_language.clone(),
        ))
    }

    pub fn binding(&self, module: ModuleId) -> AppResult<ModuleBinding> {
        self.settings
            .pool()?
            .bindings()
            .get(&module)
            .cloned()
            .ok_or(CoreError::InvalidBinding.into())
    }

    pub fn record_translation(&self, entry: &NewHistoryEntry) -> AppResult<Option<String>> {
        let retention = self.settings.general()?.history_retention;
        if retention == HistoryRetention::Off {
            return Ok(None);
        }
        Ok(self
            .history_for(retention)?
            .record(entry, retention, now_ms())?)
    }

    #[cfg(test)]
    pub fn search_history(&self, query: &HistoryQuery) -> AppResult<Vec<HistoryEntry>> {
        self.search_with_retention(query, self.settings.general()?.history_retention)
    }

    pub(crate) fn search_with_retention(
        &self,
        query: &HistoryQuery,
        retention: HistoryRetention,
    ) -> AppResult<Vec<HistoryEntry>> {
        let history = self.history()?;
        history.purge_expired(retention, now_ms())?;
        Ok(history.search(query)?)
    }

    pub fn delete_history(&self, id: &str) -> AppResult<()> {
        self.history()?.delete(id)?;
        Ok(())
    }

    pub fn clear_history(&self) -> AppResult<()> {
        self.history()?.clear_all()?;
        Ok(())
    }

    pub fn save_text_markdown(
        &self,
        directory: &std::path::Path,
        entry: NewHistoryEntry,
        history_id: Option<&str>,
    ) -> AppResult<PathBuf> {
        let path = ResultExportService::save_markdown(
            directory,
            &MarkdownExport {
                created_at_utc_ms: now_ms(),
                source_language: entry.source_language,
                target_language: entry.target_language,
                model_name: entry.translation_model,
                source_text: entry.source_text,
                translated_text: entry.translated_text,
            },
        )?;
        self.link_export(path, history_id)
    }

    pub(crate) fn link_export(
        &self,
        path: PathBuf,
        history_id: Option<&str>,
    ) -> AppResult<PathBuf> {
        if let Some(id) = history_id {
            match self.history() {
                Ok(history) => history
                    .set_result_file(id, &path)
                    .map_err(|error| AppError::ExportHistoryLink(path.clone(), error))?,
                Err(AppError::Storage(error)) => {
                    return Err(AppError::ExportHistoryLink(path, error));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(path)
    }

    pub fn open_results_directory(&self) -> AppResult<()> {
        let directory = self.settings.general()?.results_directory;
        std::fs::create_dir_all(&directory).map_err(StorageError::from)?;
        Self::open_path_in_os(&directory)
    }

    pub fn open_external_url(url: &str) -> AppResult<()> {
        if !bs_core::is_allowed_release_url(url) {
            return Err(AppError::Message("open-path"));
        }
        #[cfg(windows)]
        {
            use std::{ffi::OsStr, os::windows::ffi::OsStrExt, ptr::null};
            use windows_sys::Win32::UI::{
                Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL,
            };
            let wide: Vec<_> = OsStr::new(url).encode_wide().chain([0]).collect();
            let result = unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    null(),
                    wide.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                )
            };
            if result as isize <= 32 {
                return Err(AppError::Message("open-path"));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            use std::process::Stdio;
            let mut child = std::process::Command::new(if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            })
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| AppError::Message("open-path"))?;
            tokio::task::spawn_blocking(move || {
                let _ = child.wait();
            });
            Ok(())
        }
    }

    pub fn open_path_in_os(path: &Path) -> AppResult<()> {
        let path = std::path::absolute(path).map_err(|_| AppError::Message("missing-path"))?;
        if !path.exists() {
            return Err(AppError::Message("missing-path"));
        }
        #[cfg(windows)]
        {
            use std::{os::windows::ffi::OsStrExt, ptr::null};
            use windows_sys::Win32::UI::{
                Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL,
            };
            let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
            // The path is a NUL-terminated UTF-16 string kept alive throughout the call.
            let result = unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    null(),
                    wide.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                )
            };
            if result as isize <= 32 {
                return Err(AppError::Message("open-path"));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            use std::process::Stdio;
            let mut child = std::process::Command::new(if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            })
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| AppError::Message("open-path"))?;
            tokio::task::spawn_blocking(move || {
                let _ = child.wait();
            });
            Ok(())
        }
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
