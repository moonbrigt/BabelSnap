use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use bs_core::{
    CaptureSettings, CoreError, GeneralSettings, HistoryRetention, LabsState, ModelAsset,
    ModelDefaults, ModelInstallState, ModelKind, ModelPoolCatalog, ModelPoolState, ModelSource,
    ModuleBinding, ModuleId, SelectionSettings, validate_endpoint_url,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

use crate::{AppDataPaths, StorageError};

const GENERAL: &str = "general.json";
const CAPTURE: &str = "capture.json";
const SELECTION: &str = "selection.json";
const LABS: &str = "labs.json";
const MODEL_POOL: &str = "model-pool.json";
const POOL_MARKER: &str = ".model-pool-initialized";

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staged = stage_file(parent, bytes)?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn stage_file(directory: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    fs::create_dir_all(directory)?;
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

pub fn backup_corrupt_file(path: &Path) -> Result<Option<PathBuf>, StorageError> {
    use bs_platform::diagnostics::{ErrorCode, Stage, Trace};
    let trace = Trace::start();
    trace.outcome(Stage::SettingsRecovery, ErrorCode::Config);
    let mut timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    loop {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".corrupt.{timestamp}"));
        let backup = PathBuf::from(name);
        if backup.try_exists()? {
            timestamp += 1;
            continue;
        }
        if path.file_name().is_some_and(|name| name == MODEL_POOL) && path.try_exists()? {
            // Only this particular archive may resume a repair after a crash.
            atomic_write(
                &path.with_file_name(POOL_MARKER),
                timestamp.to_string().as_bytes(),
            )?;
        }
        return match fs::rename(path, &backup) {
            Ok(()) => {
                trace.outcome(Stage::SettingsRecovery, ErrorCode::Recovered);
                Ok(Some(backup))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        };
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn newest_backup(path: &Path) -> io::Result<Option<PathBuf>> {
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let prefix = format!("{name}.corrupt.");
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut newest = None;
    for entry in entries {
        let entry = entry?;
        let timestamp = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|suffix| suffix.parse::<u128>().ok());
        if let Some(timestamp) = timestamp
            && newest
                .as_ref()
                .is_none_or(|&(current, _)| timestamp > current)
        {
            newest = Some((timestamp, entry.path()));
        }
    }
    Ok(newest.map(|(_, path)| path))
}

fn save_json(path: &Path, value: &impl Serialize) -> Result<(), StorageError> {
    atomic_write(path, &serde_json::to_vec_pretty(value)?).inspect_err(|e| {
        let (code, detail) = e.diagnostic();
        bs_platform::diagnostics::Trace::start().report(
            bs_platform::diagnostics::Stage::SettingsWrite,
            code,
            detail,
        );
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSource {
    Present,
    Missing,
    Recovered,
}

impl SettingsSource {
    fn restore(self, path: &Path, value: &impl Serialize) -> Result<(), StorageError> {
        // The settings lock is held from the first read through this write.
        // Only a damaged file or an interrupted recovery needs publishing.
        if self == Self::Recovered && !path.try_exists()? {
            save_json(path, value)?;
        }
        Ok(())
    }
}

fn load_settings<T: DeserializeOwned>(
    path: &Path,
    validate: impl FnOnce(T) -> Result<T, CoreError>,
    recover: impl FnOnce(Option<&[u8]>) -> T,
) -> Result<(T, SettingsSource), StorageError> {
    if let Some(bytes) = read_optional(path)? {
        if let Ok(settings) = serde_json::from_slice::<T>(&bytes)
            && let Ok(valid) = validate(settings)
        {
            return Ok((valid, SettingsSource::Present));
        }
        backup_corrupt_file(path)?;
        return Ok((recover(Some(&bytes)), SettingsSource::Recovered));
    }
    match newest_backup(path)? {
        Some(path) => Ok((recover(Some(&fs::read(path)?)), SettingsSource::Recovered)),
        None => Ok((recover(None), SettingsSource::Missing)),
    }
}

#[derive(Deserialize)]
struct PoolFile {
    assets: Vec<ModelAsset>,
    bindings: BTreeMap<ModuleId, StoredBinding>,
    #[serde(default)]
    independent_bindings: bool,
    #[serde(default, deserialize_with = "present_model_id")]
    default_translation_binding: Option<Option<String>>,
    #[serde(default, deserialize_with = "present_model_id")]
    default_ocr_binding: Option<Option<String>>,
    #[serde(default)]
    unconfirmed_translation_modules: BTreeSet<ModuleId>,
    #[serde(default)]
    unconfirmed_ocr_modules: BTreeSet<ModuleId>,
}

#[derive(Deserialize)]
struct StoredBinding {
    module_id: ModuleId,
    #[serde(default, deserialize_with = "present_model_id")]
    translation_model_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present_model_id")]
    ocr_model_id: Option<Option<String>>,
    #[serde(default)]
    capture_mode: Option<bs_core::CaptureTranslationMode>,
    #[serde(default)]
    vision_model_id: Option<String>,
    #[serde(default)]
    allow_native_fallback: bool,
    source_language: String,
    target_language: String,
}

fn present_model_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Serialize)]
struct PoolFileRef<'a> {
    independent_bindings: bool,
    assets: &'a [ModelAsset],
    bindings: &'a BTreeMap<ModuleId, ModuleBinding>,
    #[serde(flatten)]
    defaults: &'a ModelDefaults,
    unconfirmed_translation_modules: &'a BTreeSet<ModuleId>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    unconfirmed_ocr_modules: &'a BTreeSet<ModuleId>,
}

struct Settings {
    general: GeneralSettings,
    capture: CaptureSettings,
    selection: SelectionSettings,
    labs: LabsState,
    pool: ModelPoolState,
}

pub struct JsonSettingsStore {
    directory: PathBuf,
    state: Mutex<Settings>,
}

impl JsonSettingsStore {
    pub fn open(paths: &AppDataPaths) -> Result<Self, StorageError> {
        Self::open_with_labs(paths, |_| {})
    }

    /// Let application startup opt into diagnostics before recovering other files.
    /// The callback must not re-enter storage while the settings lock is held.
    pub fn open_with_labs(
        paths: &AppDataPaths,
        on_labs: impl FnOnce(&LabsState),
    ) -> Result<Self, StorageError> {
        let directory = paths.settings_dir.clone();
        fs::create_dir_all(&directory)?;
        // Another opener must not see the interval between moving a corrupt file and
        // publishing the recovery state.
        let _file_lock = lock_settings(&directory)?;

        let (labs, _) = load_settings(&directory.join(LABS), Ok, |_| LabsState::default())?;
        on_labs(&labs);
        let general_path = directory.join(GENERAL);
        let defaults =
            GeneralSettings::for_results_directory(paths.results_dir.clone()).validate()?;
        let (general_file, general_source) = load_versioned(
            &general_path,
            |value: GeneralSettings| value.validate(),
            |damaged| {
                let mut settings = defaults;
                if let Some(bytes) = damaged {
                    settings.history_retention = salvage_retention(bytes);
                }
                settings
            },
        )?;
        let mut general = general_file.settings;
        general_source.restore(&general_path, &general)?;

        let capture_path = directory.join(CAPTURE);
        let selection_path = directory.join(SELECTION);
        let (capture_file, capture_source) =
            load_versioned(&capture_path, CaptureSettings::validate, |_| {
                CaptureSettings::default()
            })?;
        let mut capture = capture_file.settings;
        let (selection, selection_source) =
            load_settings(&selection_path, SelectionSettings::validate, |damaged| {
                SelectionSettings {
                    is_paused: damaged.is_some(),
                    ..Default::default()
                }
            })?;
        // Legacy files tie at revision zero. A restored general file is
        // already present, while capture recovery publishes the chosen flag below.
        let flag = HideFlag::newest(
            (general_source != SettingsSource::Missing).then_some(HideFlag {
                hide_window_revision: general_file.hide_window_revision,
                hide_main_window_on_capture: general.hide_main_window_on_capture,
            }),
            (capture_source == SettingsSource::Present).then_some(HideFlag {
                hide_window_revision: capture_file.hide_window_revision,
                hide_main_window_on_capture: capture.hide_main_window_on_capture,
            }),
        )
        .hide_main_window_on_capture;
        general.hide_main_window_on_capture = flag;
        capture.hide_main_window_on_capture = flag;
        capture_source.restore(&capture_path, &capture)?;
        selection_source.restore(&selection_path, &selection)?;
        let pool_path = directory.join(MODEL_POOL);
        let pool = read_pool(&pool_path, general.silent_ocr_engine_id.as_deref())?;
        // Only a fresh profile has no pool after recovery. Discover a preinstalled
        // package before freezing the factory bindings to independent IDs.
        let pool = if cfg!(windows) && !pool_path.try_exists()? {
            initialize_ocr(pool, &pool_path, &paths.models_dir)?
        } else {
            pool.into_module_bindings()
        };
        Ok(Self {
            directory,
            state: Mutex::new(Settings {
                general,
                capture,
                selection,
                labs,
                pool,
            }),
        })
    }

    fn state(&self) -> Result<MutexGuard<'_, Settings>, StorageError> {
        self.state.lock().map_err(|_| StorageError::LockPoisoned)
    }

    pub fn general(&self) -> Result<GeneralSettings, StorageError> {
        Ok(self.state()?.general.clone())
    }

    pub fn save_general(&self, general: &GeneralSettings) -> Result<(), StorageError> {
        let mut general = general.validate()?;
        let mut state = self.state()?;
        let _file_lock = lock_settings(&self.directory)?;
        let flag = read_hide_flag(&self.directory)?.updated(
            state.general.hide_main_window_on_capture,
            general.hide_main_window_on_capture,
        )?;
        general.hide_main_window_on_capture = flag.hide_main_window_on_capture;
        save_json(
            &self.directory.join(GENERAL),
            &Versioned {
                hide_window_revision: flag.hide_window_revision,
                settings: &general,
            },
        )?;
        state.capture.hide_main_window_on_capture = flag.hide_main_window_on_capture;
        state.general = general;
        Ok(())
    }

    pub fn labs(&self) -> Result<LabsState, StorageError> {
        Ok(self.state()?.labs.clone())
    }

    pub fn capture(&self) -> Result<CaptureSettings, StorageError> {
        Ok(self.state()?.capture.clone())
    }
    pub fn save_capture(&self, capture: &CaptureSettings) -> Result<(), StorageError> {
        let mut capture = capture.clone().validate()?;
        let mut state = self.state()?;
        let _file_lock = lock_settings(&self.directory)?;
        let flag = read_hide_flag(&self.directory)?.updated(
            state.capture.hide_main_window_on_capture,
            capture.hide_main_window_on_capture,
        )?;
        capture.hide_main_window_on_capture = flag.hide_main_window_on_capture;
        save_json(
            &self.directory.join(CAPTURE),
            &Versioned {
                hide_window_revision: flag.hide_window_revision,
                settings: &capture,
            },
        )?;
        state.general.hide_main_window_on_capture = flag.hide_main_window_on_capture;
        state.capture = capture;
        Ok(())
    }
    pub fn selection(&self) -> Result<SelectionSettings, StorageError> {
        Ok(self.state()?.selection.clone())
    }
    pub fn save_selection(&self, selection: &SelectionSettings) -> Result<(), StorageError> {
        let selection = selection.clone().validate()?;
        let mut state = self.state()?;
        let _file_lock = lock_settings(&self.directory)?;
        save_json(&self.directory.join(SELECTION), &selection)?;
        state.selection = selection;
        Ok(())
    }

    pub fn save_labs(&self, labs: &LabsState) -> Result<(), StorageError> {
        let mut state = self.state()?;
        let _file_lock = lock_settings(&self.directory)?;
        save_json(&self.directory.join(LABS), labs)?;
        state.labs = labs.clone();
        Ok(())
    }

    pub fn pool(&self) -> Result<ModelPoolState, StorageError> {
        Ok(self.state()?.pool.clone())
    }

    pub fn unconfirmed_translation_modules(&self) -> Result<BTreeSet<ModuleId>, StorageError> {
        Ok(self.state()?.pool.unconfirmed_translation_modules().clone())
    }

    /// Text recovery and local image selection are independent. A missing
    /// visual binding fails at the visual router and never reaches text OCR.
    pub fn pool_for_image_translation(
        &self,
        module_id: ModuleId,
    ) -> Result<ModelPoolState, StorageError> {
        let pool = self.pool()?;
        if !ModuleBinding::MODULES.contains(&module_id) {
            return Err(CoreError::InvalidBinding.into());
        }
        if pool.unconfirmed_translation_modules().contains(&module_id)
            && pool.bindings()[&module_id].capture_mode != bs_core::CaptureTranslationMode::Vision
        {
            return Err(StorageError::TranslationModelUnconfirmed(module_id));
        }
        Ok(pool)
    }

    pub fn pool_for_translation(
        &self,
        module_id: ModuleId,
    ) -> Result<ModelPoolState, StorageError> {
        let state = self.state()?;
        if !ModuleBinding::MODULES.contains(&module_id) {
            return Err(CoreError::InvalidBinding.into());
        }
        if state
            .pool
            .unconfirmed_translation_modules()
            .contains(&module_id)
        {
            return Err(StorageError::TranslationModelUnconfirmed(module_id));
        }
        Ok(state.pool.clone())
    }

    /// For credential or endpoint changes, call this from the secret store's commit callback.
    pub fn update_pool(
        &self,
        update: impl FnOnce(&ModelPoolState) -> Result<ModelPoolState, CoreError>,
    ) -> Result<(), StorageError> {
        let mut state = self.state()?;
        let _file_lock = lock_settings(&self.directory)?;
        let path = self.directory.join(MODEL_POOL);
        state.pool = load_pool(&path, state.general.silent_ocr_engine_id.as_deref())?;
        let pool = update(&state.pool)?;
        let translation_guard =
            pool.unconfirmed_translation_modules() | state.pool.unconfirmed_translation_modules();
        let ocr_guard = pool.unconfirmed_ocr_modules() | state.pool.unconfirmed_ocr_modules();
        let pool = pool
            .with_unconfirmed(translation_guard)?
            .with_unconfirmed_ocr(ocr_guard)?
            .into_module_bindings();
        validate_pool_endpoints(&pool)?;
        save_pool(&path, &pool)?;
        state.pool = pool;
        Ok(())
    }

    pub fn bind_module(
        &self,
        binding: ModuleBinding,
        confirm_translation: bool,
    ) -> Result<(), StorageError> {
        self.bind_module_confirming(
            binding,
            confirm_translation.then_some(ModelKind::Translation),
        )
    }

    pub fn bind_module_confirming(
        &self,
        binding: ModuleBinding,
        confirm: Option<ModelKind>,
    ) -> Result<(), StorageError> {
        let mut state = self.state()?;
        let _file_lock = lock_settings(&self.directory)?;
        let path = self.directory.join(MODEL_POOL);
        let current = load_pool(&path, state.general.silent_ocr_engine_id.as_deref())?;
        let module = binding.module_id;
        let stale = state.pool.bindings().get(&module) != current.bindings().get(&module)
            || state
                .pool
                .unconfirmed_translation_modules()
                .contains(&module)
                != current.unconfirmed_translation_modules().contains(&module)
            || state.pool.unconfirmed_ocr_modules().contains(&module)
                != current.unconfirmed_ocr_modules().contains(&module)
            || [
                &binding.translation_model_id,
                &binding.ocr_model_id,
                &binding.vision_model_id,
            ]
            .into_iter()
            .flatten()
            .any(|id| current.asset(id).ok() != state.pool.asset(id).ok());
        state.pool = current;
        if stale || confirm.is_some_and(|kind| binding.model_id(kind).is_none()) {
            return Err(CoreError::InvalidBinding.into());
        }
        let previous = state
            .pool
            .bindings()
            .get(&module)
            .ok_or(CoreError::InvalidBinding)?;
        let mut binding = binding;
        if binding.translation_model_id.is_none() {
            binding
                .translation_model_id
                .clone_from(&previous.translation_model_id);
        }
        if binding.ocr_model_id.is_none() {
            binding.ocr_model_id.clone_from(&previous.ocr_model_id);
            binding.allow_native_fallback = previous.allow_native_fallback;
        }
        if confirm == Some(ModelKind::Ocr) {
            binding.allow_native_fallback = false;
        }
        let pool = state.pool.bind_module(binding)?;
        let pool = match confirm {
            Some(ModelKind::Translation) => {
                let mut guard = pool.unconfirmed_translation_modules().clone();
                guard.remove(&module);
                pool.with_unconfirmed(guard)?
            }
            Some(ModelKind::Ocr) => {
                let mut guard = pool.unconfirmed_ocr_modules().clone();
                guard.remove(&module);
                pool.with_unconfirmed_ocr(guard)?
            }
            None => pool,
        };
        save_pool(&path, &pool)?;
        state.pool = pool;
        Ok(())
    }
}

// Both public settings records expose the legacy window flag. Version only intentional
// changes to that flag, so either save needs exactly one atomic file replacement.
#[derive(Serialize, Deserialize)]
struct Versioned<T> {
    #[serde(default)]
    hide_window_revision: u64,
    #[serde(flatten)]
    settings: T,
}
fn load_versioned<T: DeserializeOwned>(
    path: &Path,
    validate: impl FnOnce(T) -> Result<T, CoreError>,
    recover: impl FnOnce(Option<&[u8]>) -> T,
) -> Result<(Versioned<T>, SettingsSource), StorageError> {
    load_settings(
        path,
        |record: Versioned<T>| {
            Ok(Versioned {
                settings: validate(record.settings)?,
                ..record
            })
        },
        |bytes| Versioned {
            settings: recover(bytes),
            hide_window_revision: 0,
        },
    )
}
#[derive(Deserialize)]
struct HideFlag {
    #[serde(default)]
    hide_window_revision: u64,
    #[serde(default = "default_hide")]
    hide_main_window_on_capture: bool,
}
fn default_hide() -> bool {
    CaptureSettings::default().hide_main_window_on_capture
}
impl HideFlag {
    fn newest(general: Option<Self>, capture: Option<Self>) -> Self {
        match (general, capture) {
            (Some(g), Some(c)) if c.hide_window_revision > g.hide_window_revision => c,
            (Some(g), _) => g,
            (None, Some(c)) => c,
            (None, None) => Self {
                hide_window_revision: 0,
                hide_main_window_on_capture: default_hide(),
            },
        }
    }

    fn updated(mut self, previous: bool, requested: bool) -> io::Result<Self> {
        if requested != previous && requested != self.hide_main_window_on_capture {
            self.hide_window_revision = self
                .hide_window_revision
                .checked_add(1)
                .ok_or_else(|| io::Error::other("window setting revision exhausted"))?;
            self.hide_main_window_on_capture = requested;
        }
        Ok(self)
    }
}
fn read_hide_flag(directory: &Path) -> Result<HideFlag, StorageError> {
    // Saving may race another instance. Re-read both revisions under the file lock.
    let read = |name: &str| -> Result<Option<HideFlag>, StorageError> {
        Ok(read_optional(&directory.join(name))?
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()?)
    };
    Ok(HideFlag::newest(read(GENERAL)?, read(CAPTURE)?))
}

fn lock_settings(directory: &Path) -> io::Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(".settings.lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn salvage_retention(bytes: &[u8]) -> HistoryRetention {
    #[derive(Deserialize)]
    struct Retention {
        #[serde(alias = "historyRetention")]
        history_retention: HistoryRetention,
    }
    serde_json::from_slice::<Retention>(bytes)
        .map_or(HistoryRetention::Off, |value| value.history_retention)
}

fn initialize_ocr(
    pool: ModelPoolState,
    path: &Path,
    models: &Path,
) -> Result<ModelPoolState, StorageError> {
    use bs_core::catalog::{RAPID_BASE_FILES, RAPID_DEFAULT, RAPID_DIRECTORY};

    let directory = models.join(RAPID_DIRECTORY);
    if !RAPID_BASE_FILES
        .iter()
        .all(|file| crate::rapid_file_present(&directory, file))
    {
        return Ok(pool.into_module_bindings());
    }
    let mut assets = pool.assets().to_vec();
    let rapid = assets
        .iter_mut()
        .find(|a| a.id == RAPID_DEFAULT)
        .ok_or(CoreError::UnknownModel)?;
    rapid.install_state = ModelInstallState::Ready;
    // Only factory choices may change. General settings may already contain
    // a silent OCR choice (or a damaged one awaiting confirmation).
    let mut bindings = pool.bindings().clone();
    for module in [ModuleId::Capture, ModuleId::SilentOcr] {
        if pool.defaults().default_ocr_binding.is_none()
            && pool
                .resolve_module_ocr(module)
                .is_some_and(|b| b.follows_default)
        {
            let binding = bindings.get_mut(&module).ok_or(CoreError::InvalidBinding)?;
            binding.ocr_model_id = Some(RAPID_DEFAULT.into());
            binding.allow_native_fallback = module == ModuleId::SilentOcr;
        }
    }
    let pool = ModelPoolState::from_settings(
        assets,
        bindings,
        pool.defaults().clone(),
        pool.unconfirmed_translation_modules().clone(),
    )?
    .with_unconfirmed_ocr(pool.unconfirmed_ocr_modules().clone())?
    .into_module_bindings();
    save_pool(path, &pool)?;
    Ok(pool)
}

#[cfg(all(test, windows))]
#[test]
fn legacy_null_ocr_bindings_ignore_stale_rapid_readiness() {
    use bs_core::catalog::{RAPID_DEFAULT, WINDOWS_NATIVE_OCR};

    let root = tempfile::tempdir().unwrap();
    let paths = AppDataPaths::resolve(&bs_core::StartupOptions {
        isolated: true,
        data_root: Some(root.path().join("data")),
    })
    .unwrap();
    let pool = ModelPoolState::default();
    let mut rapid = pool.asset(RAPID_DEFAULT).unwrap().clone();
    rapid.install_state = ModelInstallState::Ready;
    let saved = serde_json::json!({
        "assets": [rapid],
        "bindings": pool.bindings(),
        "default_translation_binding": null,
        "default_ocr_binding": null
    });
    fs::create_dir_all(&paths.settings_dir).unwrap();
    let path = paths.settings_dir.join(MODEL_POOL);
    let bytes = serde_json::to_vec(&saved).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(!paths.models_dir.exists());
    let store = JsonSettingsStore::open(&paths).unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let pool = store.pool().unwrap();
    assert_eq!(
        pool.asset(RAPID_DEFAULT).unwrap().install_state,
        ModelInstallState::Ready
    );
    for module in [
        ModuleId::Capture,
        ModuleId::SilentOcr,
        ModuleId::IoTranslate,
    ] {
        assert_eq!(
            pool.resolve_module_ocr(module).unwrap().asset.id,
            WINDOWS_NATIVE_OCR
        );
        assert_eq!(
            pool.bindings()[&module].ocr_model_id.as_deref(),
            Some(WINDOWS_NATIVE_OCR)
        );
    }
}

#[cfg(all(test, windows))]
#[test]
fn fresh_profile_detects_a_complete_pack_before_freezing_ocr_choices() {
    use bs_core::catalog::{RAPID_BASE_FILES, RAPID_DEFAULT, RAPID_DIRECTORY, WINDOWS_NATIVE_OCR};

    let root = tempfile::tempdir().unwrap();
    let paths = AppDataPaths::resolve(&bs_core::StartupOptions {
        isolated: true,
        data_root: Some(root.path().join("data")),
    })
    .unwrap();
    let directory = paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&directory).unwrap();
    for file in RAPID_BASE_FILES {
        let store = JsonSettingsStore::open(&paths).unwrap();
        assert_eq!(
            store
                .pool()
                .unwrap()
                .resolve_module_ocr(ModuleId::Capture)
                .unwrap()
                .asset
                .id,
            WINDOWS_NATIVE_OCR
        );
        fs::File::create(directory.join(file.file_name))
            .unwrap()
            .set_len(file.size)
            .unwrap();
    }
    let store = JsonSettingsStore::open(&paths).unwrap();
    let pool = store.pool().unwrap();
    for module in [ModuleId::Capture, ModuleId::SilentOcr] {
        assert_eq!(
            pool.bindings()[&module].ocr_model_id.as_deref(),
            Some(RAPID_DEFAULT)
        );
    }
    assert_eq!(
        pool.bindings()[&ModuleId::IoTranslate]
            .ocr_model_id
            .as_deref(),
        Some(WINDOWS_NATIVE_OCR)
    );
    assert!(pool.bindings()[&ModuleId::SilentOcr].allow_native_fallback);
    let mut capture = pool.bindings()[&ModuleId::Capture].clone();
    capture.ocr_model_id = Some(WINDOWS_NATIVE_OCR.into());
    store
        .bind_module_confirming(capture, Some(ModelKind::Ocr))
        .unwrap();
    let restored = JsonSettingsStore::open(&paths).unwrap().pool().unwrap();
    assert_eq!(
        restored.bindings()[&ModuleId::Capture]
            .ocr_model_id
            .as_deref(),
        Some(WINDOWS_NATIVE_OCR)
    );
    assert_eq!(
        restored.bindings()[&ModuleId::SilentOcr]
            .ocr_model_id
            .as_deref(),
        Some(RAPID_DEFAULT)
    );
}

fn load_pool(path: &Path, legacy_silent_ocr: Option<&str>) -> Result<ModelPoolState, StorageError> {
    Ok(read_pool(path, legacy_silent_ocr)?.into_module_bindings())
}

fn read_pool(path: &Path, legacy_silent_ocr: Option<&str>) -> Result<ModelPoolState, StorageError> {
    if let Some(bytes) = read_optional(path)? {
        mark_pool_present(path)?;
        if let Some((pool, repaired)) = decode_pool(&bytes, legacy_silent_ocr) {
            if repaired {
                backup_corrupt_file(path)?;
                save_pool(path, &pool)?;
            }
            return Ok(pool);
        }
        backup_corrupt_file(path)?;
    } else if let Some(backup) = newest_backup(path)? {
        // Resume a field repair if interrupted between archiving and saving the replacement.
        let pending = read_optional(&path.with_file_name(POOL_MARKER))?;
        if pending.as_deref().is_some_and(|id| {
            id != b"1" && id == backup.extension().unwrap_or_default().as_encoded_bytes()
        }) && let Some((pool, true)) = decode_pool(&fs::read(backup)?, legacy_silent_ocr)
        {
            save_pool(path, &pool)?;
            return Ok(pool);
        }
    } else if !path.with_file_name(POOL_MARKER).try_exists()? {
        return Ok(migrate_silent_ocr(
            ModelPoolState::default(),
            legacy_silent_ocr,
        )?);
    }
    // The backup also carries the guard across a crash before the replacement is written.
    // Recovery cannot revive an obsolete cloud OCR override from general.json.
    let pool = ModelPoolState::default()
        .with_unconfirmed(ModuleBinding::MODULES.into_iter().collect())?
        .into_module_bindings();
    save_pool(path, &pool)?;
    Ok(pool)
}

// The settings lock serializes the marker and the pool. Missing files after
// a successful import must not enable the initial online translation service.
fn mark_pool_present(path: &Path) -> Result<(), StorageError> {
    let marker = path.with_file_name(POOL_MARKER);
    if read_optional(&marker)?.as_deref() != Some(b"1") {
        atomic_write(&marker, b"1")?;
    }
    Ok(())
}

fn save_pool(path: &Path, pool: &ModelPoolState) -> Result<(), StorageError> {
    mark_pool_present(path)?;
    save_json(
        path,
        &PoolFileRef {
            independent_bindings: true,
            assets: pool.assets(),
            bindings: pool.bindings(),
            defaults: pool.defaults(),
            unconfirmed_translation_modules: pool.unconfirmed_translation_modules(),
            unconfirmed_ocr_modules: pool.unconfirmed_ocr_modules(),
        },
    )
}

fn decode_pool(bytes: &[u8], legacy_silent_ocr: Option<&str>) -> Option<(ModelPoolState, bool)> {
    let saved = serde_json::from_slice(bytes).ok()?;
    merge_pool(saved, legacy_silent_ocr).ok()
}

fn merge_pool(
    mut saved: PoolFile,
    legacy_silent_ocr: Option<&str>,
) -> Result<(ModelPoolState, bool), CoreError> {
    let mut previous = BTreeMap::new();
    let mut custom_order = Vec::new();
    for asset in saved.assets {
        let id = asset.id.clone();
        if !asset.is_built_in {
            custom_order.push(id.clone());
        }
        if id.trim().is_empty() || previous.insert(id, asset).is_some() {
            return Err(CoreError::InvalidModelId);
        }
    }
    let mut assets = ModelPoolCatalog::default_assets();
    for asset in &mut assets {
        if let Some(user) = previous.remove(&asset.id) {
            if bs_core::ProviderRegistry::find(&asset.provider_key)
                .is_some_and(|d| d.requires_endpoint)
            {
                asset.endpoint = user.endpoint.or(asset.endpoint.take());
            }
            asset.remote_model_name = user.remote_model_name;
            asset.local_file_path = user.local_file_path;
            if asset.has_rapid_package()
                || asset.install_state == ModelInstallState::NeedsConfiguration
                || asset.local_file_path.is_some()
                || (asset.download.is_some() && user.install_state == ModelInstallState::Error)
            {
                asset.install_state = user.install_state;
            }
        }
    }
    assets.extend(
        custom_order
            .into_iter()
            .filter_map(|id| previous.remove(&id)),
    );
    let migrate = !saved.bindings.contains_key(&ModuleId::SilentOcr);
    let mut repaired = false;
    // Only silent OCR was absent in supported legacy files. Missing records in a
    // persisted pool are not equivalent to a new installation.
    for module in ModuleBinding::MODULES
        .into_iter()
        .chain([ModuleId::SilentOcr])
    {
        if !saved.bindings.contains_key(&module)
            && (module != ModuleId::SilentOcr || saved.independent_bindings)
        {
            if ModuleBinding::supports(module, ModelKind::Translation) {
                saved.unconfirmed_translation_modules.insert(module);
            }
            if ModuleBinding::supports(module, ModelKind::Ocr) {
                saved.unconfirmed_ocr_modules.insert(module);
            }
            repaired = true;
        }
    }
    let known = |id: &str, kind| assets.iter().any(|a| a.id == id && a.kind == kind);
    // A removed legacy default compromises only routes which inherited it.
    // Independent choices and unrelated custom assets still belong to the user.
    // 0.1.0–0.1.2 had explicit module bindings and no global fields.
    // Later files distinguish an intentional null (factory default) from
    // a lost field. Never guess a destination for a broken inheritance link.
    let mut defaults = ModelDefaults::default();
    for (kind, stored, default, guard) in [
        (
            ModelKind::Translation,
            saved.default_translation_binding,
            &mut defaults.default_translation_binding,
            &mut saved.unconfirmed_translation_modules,
        ),
        (
            ModelKind::Ocr,
            saved.default_ocr_binding,
            &mut defaults.default_ocr_binding,
            &mut saved.unconfirmed_ocr_modules,
        ),
    ] {
        let missing = stored.is_none();
        *default = stored.flatten();
        let invalid = default.as_deref().is_some_and(|id| !known(id, kind));
        if invalid || missing {
            if invalid {
                *default = None;
                repaired = true;
            }
            for (&module, binding) in &saved.bindings {
                let id = match kind {
                    ModelKind::Translation => &binding.translation_model_id,
                    ModelKind::Ocr => &binding.ocr_model_id,
                };
                if ModuleBinding::supports(module, kind)
                    && id.as_ref().is_none_or(Option::is_none)
                    && guard.insert(module)
                {
                    repaired = true;
                }
            }
            if kind == ModelKind::Ocr && invalid && migrate && legacy_silent_ocr.is_none() {
                guard.insert(ModuleId::SilentOcr);
            }
        }
    }
    let bindings = saved
        .bindings
        .into_iter()
        .map(|(module, mut binding)| {
            for (kind, value, guard) in [
                (
                    ModelKind::Translation,
                    &mut binding.translation_model_id,
                    &mut saved.unconfirmed_translation_modules,
                ),
                (
                    ModelKind::Ocr,
                    &mut binding.ocr_model_id,
                    &mut saved.unconfirmed_ocr_modules,
                ),
            ] {
                if ModuleBinding::supports(module, kind)
                    && (value.is_none()
                        || value
                            .as_ref()
                            .and_then(Option::as_deref)
                            .is_some_and(|id| !known(id, kind))
                        || (saved.independent_bindings
                            && *value == Some(None)
                            && !guard.contains(&module)))
                {
                    guard.insert(module);
                    *value = Some(None);
                    repaired = true;
                }
            }
            if module == ModuleId::Capture
                && binding.capture_mode.is_none()
                && (saved.independent_bindings || binding.vision_model_id.is_some())
            {
                saved.unconfirmed_translation_modules.insert(module);
                binding.vision_model_id = None;
                repaired = true;
            }
            if binding
                .vision_model_id
                .as_deref()
                .is_some_and(|id| !known(id, ModelKind::Translation))
            {
                binding.vision_model_id = None;
                repaired = true;
            }
            (
                module,
                ModuleBinding {
                    module_id: binding.module_id,
                    translation_model_id: binding.translation_model_id.flatten(),
                    ocr_model_id: binding.ocr_model_id.flatten(),
                    capture_mode: binding.capture_mode.unwrap_or_default(),
                    vision_model_id: binding.vision_model_id,
                    allow_native_fallback: binding.allow_native_fallback
                        && module == ModuleId::SilentOcr,
                    source_language: binding.source_language,
                    target_language: binding.target_language,
                },
            )
        })
        .collect();
    let mut pool = ModelPoolState::from_settings(
        assets,
        bindings,
        defaults,
        saved.unconfirmed_translation_modules,
    )?
    .with_unconfirmed_ocr(saved.unconfirmed_ocr_modules)?;
    if migrate && !saved.independent_bindings {
        pool = migrate_silent_ocr(pool, legacy_silent_ocr)?;
    }
    validate_pool_endpoints(&pool)?;
    Ok((pool.into_module_bindings(), repaired))
}

fn migrate_silent_ocr(pool: ModelPoolState, id: Option<&str>) -> Result<ModelPoolState, CoreError> {
    let Some(id) = id else { return Ok(pool) };
    if !pool
        .asset(id)
        .is_ok_and(|asset| asset.kind == ModelKind::Ocr)
    {
        let mut guarded = pool.unconfirmed_ocr_modules().clone();
        guarded.insert(ModuleId::SilentOcr);
        return pool.with_unconfirmed_ocr(guarded);
    }
    let mut binding = ModuleBinding::default_for(ModuleId::SilentOcr)?;
    binding.ocr_model_id = Some(id.into());
    pool.bind_module(binding)
}

fn validate_pool_endpoints(pool: &ModelPoolState) -> Result<(), CoreError> {
    for asset in pool.assets() {
        if let Some(endpoint) = asset
            .endpoint
            .as_deref()
            .filter(|endpoint| !endpoint.is_empty())
        {
            validate_endpoint_url(endpoint, asset.source == ModelSource::LocalExternal)?;
        }
    }
    Ok(())
}
