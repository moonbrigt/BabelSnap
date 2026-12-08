use bs_core::catalog::{RAPID_DIRECTORY, RAPID_V6_MEDIUM_FILES, RapidOcrDownload};

use super::*;

impl ModelDownloadService {
    pub(super) fn rapid_directory(&self) -> PathBuf {
        self.directory.join(RAPID_DIRECTORY)
    }

    pub(super) async fn download_rapid_package(
        &self,
        model: &ModelAsset,
        cancel: CancellationToken,
    ) -> (Result<PathBuf>, ModelDownloadProgress) {
        let directory = self.rapid_directory();
        let files = package_files(&model.id).expect("registered RapidOCR package");
        let total: u64 = files.iter().map(|file| file.size).sum();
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
            let client = download_client()?;
            let pool = self.settings.pool()?;
            let recognizers: Vec<_> = pool
                .assets()
                .iter()
                .filter(|asset| asset.provider_key == RAPID_MULTILANG)
                .filter_map(|asset| asset.local_file_path.as_deref())
                .collect();
            for entry in files {
                let destination = directory.join(entry.file_name);
                let mut report = |bytes| {
                    progress.bytes_downloaded = completed + bytes;
                    progress.percent =
                        Some((progress.bytes_downloaded * 100 / total).min(99) as u8);
                    let _ = self.progress.send(progress.clone());
                };
                let reusable = if entry.file_name == RAPID_V6_MEDIUM_FILES[2].file_name {
                    recognizers.as_slice()
                } else {
                    &[]
                };
                download_file(&client, entry, &destination, reusable, &cancel, &mut report).await?;
                report(entry.size);
                completed += entry.size;
            }
            set_download_state(&self.settings, model, ModelInstallState::Ready, None)?;
            Ok(directory)
        }
        .await;
        match &result {
            Ok(_) => {
                progress.percent = Some(100);
                progress.state = ModelInstallState::Ready;
            }
            Err(ModelDownloadError::Cancelled) => progress.state = ModelInstallState::NotInstalled,
            Err(error) => {
                progress.state = ModelInstallState::Error;
                progress.error_message = Some(error.to_string());
            }
        }
        (result, progress)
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

async fn download_file(
    client: &Client,
    entry: &RapidOcrDownload,
    destination: &Path,
    reusable: &[&Path],
    cancel: &CancellationToken,
    mut report: impl FnMut(u64),
) -> Result<()> {
    let source = entry.source();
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
            .is_ok_and(|meta| meta.is_file() && meta.len() == entry.size)
        {
            let mut file = tokio::fs::File::open(destination).await?;
            if matches_hash(digest(&mut file).await?, &source.sha256) {
                remove_if_present(&partial)?;
                return Ok(false);
            }
        }
        for &path in reusable {
            if path == destination
                || !path
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == entry.size)
            {
                continue;
            }
            // A registered custom recognizer may have a different name. Only copy verified bytes.
            let path = path.to_path_buf();
            let expected_size = entry.size;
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
                bs_storage::atomic_write(destination, &bytes)
                    .map_err(|_| ModelDownloadError::File)?;
                remove_if_present(&partial)?;
                return Ok(false);
            }
        }
        let size = fetch(client, &source, &partial, false, |bytes, _| {
            report(bytes.min(entry.size));
        })
        .await?;
        if size != entry.size {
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
        Ok(true) if !cancel.is_cancelled() => fs::rename(&partial, destination).map_err(Into::into),
        Ok(false) => Ok(()),
        Ok(true) => Err(ModelDownloadError::Cancelled),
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
        bs_storage::atomic_write(&destination, &bytes).map_err(|_| ModelDownloadError::File)?;
        remove_if_present(&destination.with_added_extension("part"))?;
    }
    Ok(complete)
}
