use bs_core::catalog::{RAPID_DEFAULT, RAPID_DIRECTORY, RAPID_V6_MEDIUM_FILES, RapidOcrDownload};

use super::*;

impl ModelDownloadService {
    pub(super) fn rapid_directory(&self) -> PathBuf {
        self.directory.join(RAPID_DIRECTORY)
    }

    pub(super) async fn download_rapid_package(
        &self,
        model: &ModelAsset,
        extension: Option<(&ModelDownloadSource, &Path, bool)>,
        cancel: CancellationToken,
    ) -> (Result<PathBuf>, ModelDownloadProgress) {
        let directory = self.rapid_directory();
        // Keep both parts under the same package lock and cancellation token.
        let package = if extension.is_some() {
            RAPID_DEFAULT
        } else {
            &model.id
        };
        let files = package_files(package).expect("registered RapidOCR package");
        let total = files.iter().map(|file| file.size).sum::<u64>()
            + extension.map_or(0, |_| RAPID_V6_MEDIUM_FILES[2].size);
        let mut progress = ModelDownloadProgress {
            model_id: model.id.clone(),
            bytes_downloaded: 0,
            total_bytes: Some(total),
            percent: Some(0),
            state: ModelInstallState::Downloading,
            error_message: None,
        };
        let _ = self.progress.send(progress.clone());
        let mut completed = 0;
        let result = async {
            check_cancelled(&cancel)?;
            let client = download_client()?;
            let pool = package_pool(&self.settings)?;
            let model = pool.asset(&model.id)?;
            let mut report = |completed: u64, bytes: u64| {
                progress.bytes_downloaded = completed + bytes;
                progress.percent = Some((progress.bytes_downloaded * 100 / total).min(99) as u8);
                let _ = self.progress.send(progress.clone());
            };
            for entry in files {
                let destination = directory.join(entry.file_name);
                download_file(
                    &client,
                    &entry.source(),
                    entry.size,
                    &destination,
                    pool.assets(),
                    &cancel,
                    |bytes| report(completed, bytes),
                )
                .await?;
                report(completed, entry.size);
                completed += entry.size;
            }
            if cancel.is_cancelled() {
                return Err(ModelDownloadError::Cancelled);
            }
            set_download_state(
                &self.settings,
                pool.asset(package)?,
                ModelInstallState::Ready,
                None,
            )?;
            let Some((source, path, mirror)) = extension else {
                return Ok((directory, ModelInstallState::Ready));
            };
            if let Some(imported) = self.verify_imported(model, source, &cancel).await? {
                return Ok((imported, ModelInstallState::Imported));
            }
            let mut source = source.clone();
            if mirror && let Some(url) = &mut source.mirror_url {
                std::mem::swap(url, &mut source.primary_url);
            }
            download_file(
                &client,
                &source,
                RAPID_V6_MEDIUM_FILES[2].size,
                path,
                pool.assets(),
                &cancel,
                |bytes| report(completed, bytes),
            )
            .await?;
            check_cancelled(&cancel)?;
            set_download_state(
                &self.settings,
                model,
                ModelInstallState::Ready,
                Some(path.into()),
            )?;
            Ok((path.into(), ModelInstallState::Ready))
        }
        .await;
        match &result {
            Ok((_, state)) => {
                progress.percent = Some(100);
                progress.bytes_downloaded = total;
                progress.state = *state;
            }
            Err(ModelDownloadError::Cancelled) => progress.state = ModelInstallState::NotInstalled,
            Err(error) => {
                progress.state = ModelInstallState::Error;
                progress.error_message = Some(error.to_string());
            }
        }
        (result.map(|(path, _)| path), progress)
    }

    // A failed checksum invalidates the registration, not the user's file.
    // Keep its path protected and allow a corrected file to be verified in place.
    pub(super) async fn verify_imported(
        &self,
        model: &ModelAsset,
        source: &ModelDownloadSource,
        cancel: &CancellationToken,
    ) -> Result<Option<PathBuf>> {
        check_cancelled(cancel)?;
        let Some(path) = model.local_file_path.as_ref().filter(|_| {
            matches!(
                model.install_state,
                ModelInstallState::Imported | ModelInstallState::Error
            )
        }) else {
            return Ok(None);
        };
        let valid = match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(meta) if !regular_file(&meta) => Err(ModelDownloadError::Existing),
            Ok(_) => {
                let hash = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(ModelDownloadError::Cancelled),
                    hash = async {
                        let mut file = tokio::fs::File::open(path).await?;
                        digest(&mut file).await
                    } => hash?,
                };
                if matches_hash(hash, &source.sha256) {
                    Ok(())
                } else {
                    Err(ModelDownloadError::Checksum)
                }
            }
        };
        let state = if valid.is_ok() {
            ModelInstallState::Imported
        } else {
            ModelInstallState::Error
        };
        if state != model.install_state {
            if valid.is_ok() {
                check_cancelled(cancel)?;
            }
            set_download_state(&self.settings, model, state, Some(path.clone()))?;
        }
        valid?;
        check_cancelled(cancel)?;
        Ok(Some(path.clone()))
    }

    /// Compute remaining owners under the shared package lock before removing any files.
    pub(super) fn retained_rapid_files(
        &self,
        deleting: &str,
    ) -> Result<std::collections::BTreeSet<PathBuf>> {
        let directory = self.rapid_directory();
        let pool = self.settings.pool()?;
        let mut retained = std::collections::BTreeSet::new();
        for other in pool.assets().iter().filter(|asset| asset.id != deleting) {
            let Some(files) = bs_storage::RapidOcrFiles::for_asset(&directory, other) else {
                continue;
            };
            if let Some(manifest) = package_files(&other.id)
                && other.install_state != ModelInstallState::Ready
                && !manifest
                    .iter()
                    .all(|entry| bs_storage::rapid_file_present(&directory, entry))
            {
                continue;
            }
            retained.extend(files.paths().map(Path::to_owned));
        }
        Ok(retained
            .into_iter()
            .map(|path| fs::canonicalize(&path).unwrap_or(path))
            .collect())
    }

    pub(super) fn delete_rapid_package(&self, model: &ModelAsset) -> Result<()> {
        let directory = self.rapid_directory();
        let _lock = lock_file(&directory.join("package"))?;
        let retained = self.retained_rapid_files(&model.id)?;
        for entry in package_files(&model.id).ok_or(ModelDownloadError::Unavailable)? {
            let file = directory.join(entry.file_name);
            if !retained.contains(&fs::canonicalize(&file).unwrap_or_else(|_| file.clone())) {
                remove_if_present(&file)?;
                remove_if_present(&file.with_added_extension("part"))?;
            }
        }
        set_download_state(&self.settings, model, ModelInstallState::NotInstalled, None)
    }
}

fn check_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(ModelDownloadError::Cancelled)
    } else {
        Ok(())
    }
}

// Under the package lock, refresh registrations made by other settings
// instances. Only update_pool reloads the persisted pool under its file lock.
pub(super) fn package_pool(settings: &JsonSettingsStore) -> Result<bs_core::ModelPoolState> {
    settings.update_pool(|pool| Ok(pool.clone()))?;
    Ok(settings.pool()?)
}

// Imported registrations use canonical paths. Compare both spellings to
// cover older relative registrations and aliases of the managed directory.
pub(super) fn claimed_by_import(assets: &[ModelAsset], destination: &Path) -> bool {
    // A deleted import can be restored. A dangling link still owns its path.
    if destination
        .symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        return false;
    }
    let canonical = fs::canonicalize(destination).ok();
    assets
        .iter()
        .filter(|asset| {
            !asset.is_built_in
                || matches!(
                    asset.install_state,
                    ModelInstallState::Imported | ModelInstallState::Error
                )
        })
        .filter_map(|asset| asset.local_file_path.as_ref())
        .any(|path| {
            path == destination
                || canonical.as_ref().is_some_and(|target| {
                    target == path || fs::canonicalize(path).as_ref().is_ok_and(|p| p == target)
                })
        })
}

pub(super) async fn download_file(
    client: &Client,
    source: &ModelDownloadSource,
    expected_size: u64,
    destination: &Path,
    assets: &[ModelAsset],
    cancel: &CancellationToken,
    report: impl FnMut(u64),
) -> Result<()> {
    download_file_with_repair(
        client,
        (source, expected_size),
        destination,
        assets,
        cancel,
        || Ok(()),
        report,
    )
    .await
}

pub(super) async fn download_file_with_repair(
    client: &Client,
    (source, expected_size): (&ModelDownloadSource, u64),
    destination: &Path,
    assets: &[ModelAsset],
    cancel: &CancellationToken,
    before_repair: impl FnOnce() -> Result<()>,
    mut report: impl FnMut(u64),
) -> Result<()> {
    let partial = destination.with_added_extension("part");
    // Never open a staged symlink for writing.
    if partial
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_symlink())
    {
        remove_if_present(&partial)?;
    }
    let transfer = async {
        if destination
            .symlink_metadata()
            .is_ok_and(|meta| regular_file(&meta) && meta.len() == expected_size)
        {
            let mut file = tokio::fs::File::open(destination).await?;
            if matches_hash(digest(&mut file).await?, &source.sha256) {
                remove_if_present(&partial)?;
                return Ok(false);
            }
        }
        // Invalidate a broken package before the next cancellable operation or write.
        before_repair()?;
        if claimed_by_import(assets, destination) {
            return Err(ModelDownloadError::Existing);
        }
        for path in assets
            .iter()
            .filter(|asset| {
                source.file_name == RAPID_V6_MEDIUM_FILES[2].file_name
                    && asset.provider_key == RAPID_MULTILANG
            })
            .filter_map(|asset| asset.local_file_path.as_deref())
        {
            if path == destination
                || !path
                    .symlink_metadata()
                    .is_ok_and(|m| regular_file(&m) && m.len() == expected_size)
            {
                continue;
            }
            // A registered custom recognizer may have a different name. Only copy verified bytes.
            let path = path.to_path_buf();
            let candidate = tokio::task::spawn_blocking(move || -> io::Result<Vec<u8>> {
                let mut bytes = Vec::with_capacity(expected_size as usize);
                File::open(path)?
                    .take(expected_size + 1)
                    .read_to_end(&mut bytes)?;
                Ok(bytes)
            })
            .await
            .map_err(|_| ModelDownloadError::File)?;
            if let Ok(bytes) = candidate
                && bytes.len() as u64 == expected_size
                && format!("{:x}", Sha256::digest(&bytes)) == source.sha256
            {
                check_cancelled(cancel)?;
                if claimed_by_import(assets, destination) {
                    return Err(ModelDownloadError::Existing);
                }
                bs_storage::atomic_write(destination, &bytes)
                    .map_err(|_| ModelDownloadError::File)?;
                remove_if_present(&partial)?;
                return Ok(false);
            }
        }
        let size = fetch(client, source, &partial, false, |bytes, _| {
            report(bytes.min(expected_size));
        })
        .await?;
        if size != expected_size {
            return Err(ModelDownloadError::Checksum);
        }
        Ok(true)
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ModelDownloadError::Cancelled),
        result = transfer => result,
    };
    match result {
        Ok(true) if cancel.is_cancelled() => Err(ModelDownloadError::Cancelled),
        Ok(true) if claimed_by_import(assets, destination) => {
            remove_if_present(&partial)?;
            Err(ModelDownloadError::Existing)
        }
        Ok(true) => fs::rename(&partial, destination).map_err(Into::into),
        Ok(false) => check_cancelled(cancel),
        Err(ModelDownloadError::Checksum) => {
            remove_if_present(&partial)?;
            Err(ModelDownloadError::Checksum)
        }
        // A retry can resume the current file and reuse completed files.
        Err(error) => Err(error),
    }
}

pub(super) fn import(
    directory: &Path,
    path: &Path,
    manifest: &[RapidOcrDownload; 4],
    assets: &[ModelAsset],
) -> Result<bool> {
    let is_folder = path.is_dir();
    let mut files = BTreeMap::new();
    for entry in manifest {
        let input = if is_folder {
            path.join(entry.file_name)
        } else if path.file_name().is_some_and(|name| name == entry.file_name) {
            path.into()
        } else {
            continue;
        };
        let metadata = match input.metadata() {
            Ok(metadata) => metadata,
            Err(error) if is_folder && error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() || metadata.len() != entry.size {
            return Err(ModelDownloadError::RapidImportChecksum(entry.file_name));
        }
        let mut bytes = Vec::with_capacity(entry.size as usize);
        File::open(&input)?
            .take(entry.size + 1)
            .read_to_end(&mut bytes)?;
        if format!("{:x}", Sha256::digest(&bytes)) != entry.source().sha256 {
            return Err(ModelDownloadError::RapidImportChecksum(entry.file_name));
        }
        let destination = directory.join(entry.file_name);
        if claimed_by_import(assets, &destination) {
            let mut hash = Sha256::new();
            if !destination
                .symlink_metadata()
                .is_ok_and(|meta| regular_file(&meta) && meta.len() == entry.size)
            {
                return Err(ModelDownloadError::Existing);
            }
            io::copy(&mut File::open(destination)?, &mut hash)?;
            if !matches_hash(hash, &entry.source().sha256) {
                return Err(ModelDownloadError::Existing);
            }
        }
        files.insert(entry.file_name, bytes);
    }
    if files.is_empty() {
        return Err(ModelDownloadError::InvalidRapidImport);
    }
    let complete = manifest.iter().all(|entry| {
        files.contains_key(entry.file_name) || bs_storage::rapid_file_present(directory, entry)
    });
    if complete {
        for entry in manifest
            .iter()
            .filter(|entry| !files.contains_key(entry.file_name))
        {
            let mut existing = File::open(directory.join(entry.file_name))?;
            let mut hash = Sha256::new();
            io::copy(&mut existing, &mut hash)?;
            if !matches_hash(hash, &entry.source().sha256) {
                return Err(ModelDownloadError::RapidImportChecksum(entry.file_name));
            }
        }
    }
    // Check every selected and retained file before replacing any installed file.
    for (name, bytes) in files {
        let destination = directory.join(name);
        if claimed_by_import(assets, &destination) {
            continue;
        }
        bs_storage::atomic_write(&destination, &bytes).map_err(|_| ModelDownloadError::File)?;
        remove_if_present(&destination.with_added_extension("part"))?;
    }
    Ok(complete)
}
