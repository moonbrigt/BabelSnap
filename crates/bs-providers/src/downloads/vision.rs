use super::*;
use bs_core::catalog::VisionPackage;
use rapid_package::{claimed_by_import, download_file_with_repair, package_pool};

/// Only inspect metadata here. Hashing both weights belongs to installation, never startup.
pub fn vision_files_present(asset: &ModelAsset) -> bool {
    let (Some(package), Some(main)) = (asset.vision_package(), &asset.local_file_path) else {
        return false;
    };
    asset.install_state == ModelInstallState::Ready
        && main
            .file_name()
            .is_some_and(|name| name == package.model.name)
        && [package.model, package.projector].into_iter().all(|file| {
            main.with_file_name(file.name)
                .symlink_metadata()
                .is_ok_and(|m| regular_file(&m) && m.len() == file.size)
        })
}

impl ModelDownloadService {
    // Serialize path claims and deletion with imports, including from another instance.
    pub(super) fn vision_lock(&self) -> Result<File> {
        lock_file(&self.directory.join("vision-package"))
    }

    pub(super) async fn download_vision(
        &self,
        model: &ModelAsset,
        files: [(ModelDownloadSource, u64); 2],
        cancel: CancellationToken,
    ) -> (Result<PathBuf>, ModelDownloadProgress) {
        let total = files.iter().map(|(_, size)| size).sum();
        let mut progress = ModelDownloadProgress {
            model_id: model.id.clone(),
            bytes_downloaded: 0,
            total_bytes: Some(total),
            percent: Some(0),
            state: ModelInstallState::Downloading,
            error_message: None,
        };
        let _ = self.progress.send(progress.clone());
        let directory = self.directory.join(&model.id);
        let mut pending = model.clone();
        let result = async {
            let client = download_client()?;
            let pool = package_pool(&self.settings)?;
            let current = pool.asset(&model.id)?;
            if current != model {
                return Err(ModelDownloadError::Busy);
            }
            let mut invalidate = || -> Result<()> {
                if pending.install_state == ModelInstallState::Ready {
                    set_download_state(
                        &self.settings,
                        current,
                        ModelInstallState::NotInstalled,
                        None,
                    )?;
                    pending.install_state = ModelInstallState::NotInstalled;
                    pending.local_file_path = None;
                }
                Ok(())
            };
            let main = directory.join(&files[0].0.file_name);
            let mut completed = 0;
            for (source, size) in &files {
                let path = directory.join(&source.file_name);
                let transfer = download_file_with_repair(
                    &client,
                    (source, *size),
                    &path,
                    pool.assets(),
                    &cancel,
                    || {
                        invalidate()?;
                        fs::create_dir_all(&directory)?;
                        Ok(())
                    },
                    |bytes| {
                        progress.bytes_downloaded = completed + bytes;
                        progress.percent =
                            Some((progress.bytes_downloaded * 100 / total).min(99) as u8);
                        let _ = self.progress.send(progress.clone());
                    },
                )
                .await;
                if let Err(error) = transfer {
                    // Opening or hashing a file can fail before the repair callback.
                    if !matches!(error, ModelDownloadError::Cancelled) {
                        invalidate()?;
                    }
                    return Err(error);
                }
                completed += size;
            }
            if cancel.is_cancelled() {
                return Err(ModelDownloadError::Cancelled);
            }
            if !files.iter().all(|(source, size)| {
                directory
                    .join(&source.file_name)
                    .symlink_metadata()
                    .is_ok_and(|m| regular_file(&m) && m.len() == *size)
            }) {
                invalidate()?;
                return Err(ModelDownloadError::File);
            }
            set_download_state(
                &self.settings,
                &pending,
                ModelInstallState::Ready,
                Some(main.clone()),
            )?;
            Ok(main)
        }
        .await;
        match &result {
            Ok(_) => {
                progress.percent = Some(100);
                progress.bytes_downloaded = total;
                progress.state = ModelInstallState::Ready;
            }
            Err(ModelDownloadError::Cancelled) => progress.state = pending.install_state,
            Err(error) => {
                progress.state = ModelInstallState::Error;
                progress.error_message = Some(error.to_string());
            }
        }
        (result, progress)
    }

    pub(super) fn delete_vision(&self, model: &ModelAsset, package: &VisionPackage) -> Result<()> {
        let _lock = self.vision_lock()?;
        let pool = package_pool(&self.settings)?;
        let current = pool.asset(&model.id)?;
        let directory = self.directory.join(&model.id);
        set_download_state(
            &self.settings,
            current,
            ModelInstallState::NotInstalled,
            None,
        )?;
        for file in [package.model, package.projector] {
            let path = directory.join(file.name);
            if !claimed_by_import(pool.assets(), &path) {
                remove_if_present(&path)?;
            }
            remove_if_present(&path.with_added_extension("part"))?;
        }
        Ok(())
    }
}
