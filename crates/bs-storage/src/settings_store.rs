use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use bs_core::{
    CaptureSettings, CoreError, GeneralSettings, HistoryRetention, LabsState, ModelAsset,
    ModelInstallState, ModelPoolCatalog, ModelPoolState, ModelSource, ModuleBinding, ModuleId,
    SelectionSettings, validate_endpoint_url,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

use crate::{AppDataPaths, StorageError};

const GENERAL: &str = "general.json";
const CAPTURE: &str = "capture.json";
const SELECTION: &str = "selection.json";
const LABS: &str = "labs.json";
const MODEL_POOL: &str = "model-pool.json";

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
        return match fs::rename(path, &backup) {
            Ok(()) => Ok(Some(backup)),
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
    atomic_write(path, &serde_json::to_vec_pretty(value)?)
}

fn restore_after_corruption(path: &Path, value: &impl Serialize) -> Result<(), StorageError> {
    if !path.try_exists()? && newest_backup(path)?.is_some() {
        save_json(path, value)?
    }
    Ok(())
}

fn load_settings<T: DeserializeOwned>(
    path: &Path,
    validate: impl FnOnce(T) -> Result<T, CoreError>,
    recover: impl FnOnce(Option<&[u8]>) -> T,
) -> Result<T, StorageError> {
    if let Some(bytes) = read_optional(path)? {
        if let Ok(settings) = serde_json::from_slice::<T>(&bytes)
            && let Ok(valid) = validate(settings)
        {
            return Ok(valid);
        }
        backup_corrupt_file(path)?;
        return Ok(recover(Some(&bytes)));
    }
    let backup = newest_backup(path)?.map(fs::read).transpose()?;
    Ok(recover(backup.as_deref()))
}

#[derive(Deserialize)]
struct PoolFile {
    assets: Vec<ModelAsset>,
    bindings: BTreeMap<ModuleId, ModuleBinding>,
    #[serde(default)]
    unconfirmed_translation_modules: BTreeSet<ModuleId>,
}

#[derive(Serialize)]
struct PoolFileRef<'a> {
    assets: &'a [ModelAsset],
    bindings: &'a BTreeMap<ModuleId, ModuleBinding>,
    unconfirmed_translation_modules: &'a BTreeSet<ModuleId>,
}

struct Settings {
    general: GeneralSettings,
    capture: CaptureSettings,
    selection: SelectionSettings,
    labs: LabsState,
    pool: ModelPoolState,
    unconfirmed: BTreeSet<ModuleId>,
}

pub struct JsonSettingsStore {
    directory: PathBuf,
    state: Mutex<Settings>,
}

impl JsonSettingsStore {
    pub fn open(paths: &AppDataPaths) -> Result<Self, StorageError> {
        let directory = paths.settings_dir.clone();
        fs::create_dir_all(&directory)?;
        // Another opener must not see the interval between moving a corrupt file and
        // publishing the recovery state.
        let _file_lock = lock_settings(&directory)?;

        let general_path = directory.join(GENERAL);
        let defaults =
            GeneralSettings::for_results_directory(paths.results_dir.clone()).validate()?;
        let mut general = load_versioned(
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
        restore_after_corruption(&general_path, &general)?;

        let labs = load_settings(&directory.join(LABS), Ok, |_| LabsState::default())?;
        let capture_path = directory.join(CAPTURE);
        let selection_path = directory.join(SELECTION);
        let mut capture = load_versioned(&capture_path, CaptureSettings::validate, |_| {
            CaptureSettings::default()
        })?;
        let selection = load_settings(&selection_path, SelectionSettings::validate, |damaged| {
            SelectionSettings {
                is_paused: damaged.is_some(),
                ..Default::default()
            }
        })?;
        let flag = read_hide_flag(&directory)?.hide_main_window_on_capture;
        general.hide_main_window_on_capture = flag;
        capture.hide_main_window_on_capture = flag;
        restore_after_corruption(&capture_path, &capture)?;
        restore_after_corruption(&selection_path, &selection)?;
        let (pool, unconfirmed) = load_pool(&directory.join(MODEL_POOL))?;
        Ok(Self {
            directory,
            state: Mutex::new(Settings {
                general,
                capture,
                selection,
                labs,
                pool,
                unconfirmed,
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
        Ok(self.state()?.unconfirmed.clone())
    }

    pub fn pool_for_translation(
        &self,
        module_id: ModuleId,
    ) -> Result<ModelPoolState, StorageError> {
        let state = self.state()?;
        if !ModuleBinding::MODULES.contains(&module_id) {
            return Err(CoreError::InvalidBinding.into());
        }
        if state.unconfirmed.contains(&module_id) {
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
        (state.pool, state.unconfirmed) = load_pool(&path)?;
        let pool = update(&state.pool)?;
        validate_pool_endpoints(&pool)?;
        save_pool(&path, &pool, &state.unconfirmed)?;
        state.pool = pool;
        Ok(())
    }

    pub fn bind_module(
        &self,
        binding: ModuleBinding,
        confirm_translation: bool,
    ) -> Result<(), StorageError> {
        let mut state = self.state()?;
        let _file_lock = lock_settings(&self.directory)?;
        let path = self.directory.join(MODEL_POOL);
        (state.pool, state.unconfirmed) = load_pool(&path)?;
        let module = binding.module_id;
        let pool = state.pool.bind_module(binding)?;
        let mut unconfirmed = state.unconfirmed.clone();
        if confirm_translation {
            unconfirmed.remove(&module);
        }
        save_pool(&path, &pool, &unconfirmed)?;
        state.pool = pool;
        state.unconfirmed = unconfirmed;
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
) -> Result<T, StorageError> {
    let record = load_settings(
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
    )?;
    Ok(record.settings)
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
    let mut newest = None::<HideFlag>;
    for name in [GENERAL, CAPTURE] {
        if let Some(bytes) = read_optional(&directory.join(name))? {
            let flag: HideFlag = serde_json::from_slice(&bytes)?;
            if newest
                .as_ref()
                .is_none_or(|old| flag.hide_window_revision > old.hide_window_revision)
            {
                newest = Some(flag);
            }
        }
    }
    Ok(newest.unwrap_or(HideFlag {
        hide_window_revision: 0,
        hide_main_window_on_capture: default_hide(),
    }))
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

fn load_pool(path: &Path) -> Result<(ModelPoolState, BTreeSet<ModuleId>), StorageError> {
    if let Some(bytes) = read_optional(path)? {
        if let Ok(saved) = serde_json::from_slice::<PoolFile>(&bytes)
            && saved
                .unconfirmed_translation_modules
                .iter()
                .all(|module| ModuleBinding::MODULES.contains(module))
            && let Ok(pool) = merge_pool(saved.assets, saved.bindings)
        {
            return Ok((pool, saved.unconfirmed_translation_modules));
        }
        backup_corrupt_file(path)?;
    } else if newest_backup(path)?.is_none() {
        return Ok((ModelPoolState::default(), BTreeSet::new()));
    }
    // The backup also carries the guard across a crash before the replacement is written.
    let pool = ModelPoolState::default();
    let unconfirmed = ModuleBinding::MODULES.into_iter().collect();
    save_pool(path, &pool, &unconfirmed)?;
    Ok((pool, unconfirmed))
}

fn save_pool(
    path: &Path,
    pool: &ModelPoolState,
    unconfirmed: &BTreeSet<ModuleId>,
) -> Result<(), StorageError> {
    save_json(
        path,
        &PoolFileRef {
            assets: pool.assets(),
            bindings: pool.bindings(),
            unconfirmed_translation_modules: unconfirmed,
        },
    )
}

fn merge_pool(
    saved_assets: Vec<ModelAsset>,
    bindings: BTreeMap<ModuleId, ModuleBinding>,
) -> Result<ModelPoolState, CoreError> {
    let mut previous = BTreeMap::new();
    let mut custom_order = Vec::new();
    for asset in saved_assets {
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
            asset.endpoint = user.endpoint.or(asset.endpoint.take());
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
    let pool = ModelPoolState::new(assets, bindings)?;
    validate_pool_endpoints(&pool)?;
    Ok(pool)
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
