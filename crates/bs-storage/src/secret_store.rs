use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bs_core::{ModelAsset, ModelSource, validate_endpoint_url};
use bs_platform::{BlobProtector, PlatformBlobProtector};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::{AppDataPaths, StorageError, atomic_write};

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResolvedSecrets(BTreeMap<String, String>);

impl Deref for ResolvedSecrets {
    type Target = BTreeMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for ResolvedSecrets {
    fn drop(&mut self) {
        for value in self.0.values_mut() {
            value.zeroize();
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CredentialEntry {
    bound_endpoint: Option<String>,
    secrets: ResolvedSecrets,
}

type CredentialEntries = BTreeMap<String, CredentialEntry>;

pub struct SecretStore {
    path: PathBuf,
    protector: Arc<dyn BlobProtector>,
    gate: Mutex<()>,
}

impl SecretStore {
    pub fn new(paths: &AppDataPaths, protector: Arc<dyn BlobProtector>) -> Self {
        Self {
            path: paths.data_root.join("secrets.bin"),
            protector,
            gate: Mutex::new(()),
        }
    }

    pub fn using_platform(paths: &AppDataPaths) -> Self {
        Self::new(
            paths,
            Arc::from(PlatformBlobProtector::for_data_root(&paths.data_root)),
        )
    }

    fn lock_writers(&self) -> io::Result<File> {
        let root = self.path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(root)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(".secrets.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn read_blob(&self) -> Result<Option<Vec<u8>>, StorageError> {
        match fs::read(&self.path) {
            Ok(blob) => Ok(Some(blob)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn decode(&self, blob: Option<&[u8]>) -> Result<CredentialEntries, StorageError> {
        let Some(blob) = blob else {
            return Ok(BTreeMap::new());
        };
        let plaintext = Zeroizing::new(
            self.protector
                .unprotect(blob)
                .map_err(|_| StorageError::SecretsDecryptFailed)?,
        );
        serde_json::from_slice(&plaintext).map_err(|_| StorageError::SecretsDecryptFailed)
    }

    fn encode(&self, entries: &CredentialEntries) -> Result<Vec<u8>, StorageError> {
        let mut plaintext = Zeroizing::new(Vec::new());
        serde_json::to_writer(&mut *plaintext, entries)
            .map_err(|_| StorageError::InvalidCredential)?;
        Ok(self.protector.protect(&plaintext)?)
    }

    pub fn resolve_for(&self, asset: &ModelAsset) -> Result<ResolvedSecrets, StorageError> {
        self.resolve_with(|| Ok(asset)).map(|(_, secrets)| secrets)
    }

    /// Load the current asset under the same in-process lock used to save configurations.
    pub fn resolve_with<T: std::borrow::Borrow<ModelAsset>>(
        &self,
        load_asset: impl FnOnce() -> Result<T, StorageError>,
    ) -> Result<(T, ResolvedSecrets), StorageError> {
        let _gate = self.gate.lock().map_err(|_| StorageError::LockPoisoned)?;
        let asset = load_asset()?;
        let mut entries = self.decode(self.read_blob()?.as_deref())?;
        let secrets = entries
            .remove(&asset.borrow().id)
            .filter(|entry| matches_endpoint(asset.borrow(), entry))
            .map(|entry| entry.secrets)
            .unwrap_or_default();
        Ok((asset, secrets))
    }

    pub fn configured_models(
        &self,
        assets: Option<&[ModelAsset]>,
    ) -> Result<BTreeSet<String>, StorageError> {
        let _gate = self.gate.lock().map_err(|_| StorageError::LockPoisoned)?;
        let entries = match self.decode(self.read_blob()?.as_deref()) {
            Ok(entries) => entries,
            Err(StorageError::SecretsDecryptFailed) => return Ok(BTreeSet::new()),
            Err(error) => return Err(error),
        };
        Ok(entries
            .into_iter()
            .filter(|(id, entry)| {
                !entry.secrets.is_empty()
                    && assets.is_none_or(|assets| {
                        assets
                            .iter()
                            .any(|asset| asset.id == *id && matches_endpoint(asset, entry))
                    })
            })
            .map(|(id, _)| id)
            .collect())
    }

    /// Persist the pool using an atomic write. The callback must return an error only
    /// when the old pool is still active and must not call this store recursively.
    pub fn commit_configuration(
        &self,
        id: &str,
        previous: Option<&ModelAsset>,
        next: Option<&ModelAsset>,
        supplied_secrets: &BTreeMap<String, String>,
        persist_pool_fn: impl FnOnce() -> Result<(), StorageError>,
    ) -> Result<(), StorageError> {
        let _gate = self.gate.lock().map_err(|_| StorageError::LockPoisoned)?;
        let _writers = self.lock_writers()?;
        let original = self.read_blob()?;
        let mut entries = self.decode(original.as_deref())?;
        if id.trim().is_empty() || previous.into_iter().chain(next).any(|asset| asset.id != id) {
            return Err(bs_core::CoreError::InvalidModelId.into());
        }
        let previous_endpoint = previous.and_then(|asset| endpoint_for(asset).ok().flatten());
        let previous_entry = entries.remove(id);
        let next_entry = next
            .map(|asset| {
                update_entry(
                    asset,
                    previous_endpoint.as_deref(),
                    previous_entry.as_ref(),
                    supplied_secrets,
                )
            })
            .transpose()?
            .flatten();

        if previous_entry.is_none() && next_entry.is_none() {
            return persist_pool_fn();
        }

        // Pin an unbound legacy entry before it can be restored after a failed pool write.
        let rollback = if let Some(mut legacy) =
            previous_entry.filter(|entry| entry.bound_endpoint.is_none())
        {
            legacy.bound_endpoint = previous_endpoint;
            if legacy.bound_endpoint.is_some() {
                entries.insert(id.to_owned(), legacy);
            }
            let rollback = self.encode(&entries)?;
            entries.remove(id);
            Some(rollback)
        } else {
            original
        };
        if let Some(entry) = next_entry {
            entries.insert(id.to_owned(), entry);
        }
        atomic_write(&self.path, &self.encode(&entries)?)?;
        if let Err(error) = persist_pool_fn() {
            if let Some(blob) = rollback {
                atomic_write(&self.path, &blob).map_err(|rollback| match rollback {
                    StorageError::Io(cause) => StorageError::SecretsRollbackFailed(cause),
                    other => other,
                })?;
            } else {
                fs::remove_file(&self.path).map_err(StorageError::SecretsRollbackFailed)?;
            }
            return Err(error);
        }
        Ok(())
    }
}

fn endpoint_for(asset: &ModelAsset) -> Result<Option<String>, bs_core::CoreError> {
    asset
        .endpoint
        .as_deref()
        .filter(|endpoint| !endpoint.is_empty())
        .map(|endpoint| validate_endpoint_url(endpoint, asset.source == ModelSource::LocalExternal))
        .transpose()
}

fn matches_endpoint(asset: &ModelAsset, entry: &CredentialEntry) -> bool {
    endpoint_for(asset).ok().flatten().is_some_and(|endpoint| {
        entry
            .bound_endpoint
            .as_ref()
            .is_none_or(|bound| *bound == endpoint)
    })
}

fn update_entry(
    asset: &ModelAsset,
    previous_endpoint: Option<&str>,
    previous_entry: Option<&CredentialEntry>,
    supplied: &BTreeMap<String, String>,
) -> Result<Option<CredentialEntry>, StorageError> {
    let endpoint = endpoint_for(asset)?;
    let mut secrets = ResolvedSecrets::default();
    if let Some(entry) = previous_entry
        && previous_endpoint.is_some()
        && previous_endpoint == endpoint.as_deref()
        && entry
            .bound_endpoint
            .as_ref()
            .is_none_or(|bound| Some(bound) == endpoint.as_ref())
    {
        secrets.0 = entry.secrets.0.clone();
    }
    for (key, value) in supplied {
        let trimmed = value.trim();
        if !matches!(key.as_str(), "apiKey" | "apiSecret" | "appId")
            || value.chars().any(char::is_control)
            || !trimmed.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(StorageError::InvalidCredential);
        }
        if !trimmed.is_empty()
            && let Some(mut replaced) = secrets.0.insert(key.clone(), trimmed.into())
        {
            replaced.zeroize();
        }
    }
    let decoded = endpoint
        .as_deref()
        .map(|url| percent_decode_str(url).decode_utf8_lossy());
    let old_values = previous_entry
        .into_iter()
        .flat_map(|entry| entry.secrets.values());
    if secrets
        .values()
        .chain(old_values)
        .filter(|value| !value.is_empty())
        .any(|value| {
            decoded.as_ref().is_some_and(|url| url.contains(value))
                || asset
                    .endpoint
                    .as_ref()
                    .is_some_and(|raw| raw.contains(value))
                || asset
                    .remote_model_name
                    .as_ref()
                    .is_some_and(|name| name.contains(value))
                || (!asset.is_built_in && asset.name.contains(value))
        })
    {
        return Err(StorageError::InvalidCredential);
    }
    if secrets.is_empty() {
        return Ok(None);
    }
    let endpoint = endpoint.ok_or(StorageError::InvalidCredential)?;
    Ok(Some(CredentialEntry {
        bound_endpoint: Some(endpoint),
        secrets,
    }))
}
