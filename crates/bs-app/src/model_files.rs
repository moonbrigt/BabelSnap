use std::path::Path;

use bs_core::{
    CoreError, ModelInstallState, ModelKind, ModelSource,
    catalog::{RAPID_DEFAULT, rapid_package},
};

use crate::controller::{AppError, AppResult, AppService};

impl AppService {
    pub async fn set_model_file(&self, id: &str, path: &Path) -> AppResult<bool> {
        let asset = self.settings.pool()?.asset(id)?.clone();
        self.check_file_changes_allowed(id)?;
        if asset.has_rapid_package() {
            self.rapid_ocr
                .update_base_files(self.downloads.attach_local_file(id, path))
                .await?;
            return Ok(self.rapid_package_ready(id));
        }
        if asset.kind == ModelKind::Ocr {
            self.rapid_ocr.invalidate_extension().await;
        }
        self.downloads.attach_local_file(id, path).await?;
        Ok(false)
    }

    // Import/download has already verified the files and persisted Ready.
    // A success notice describes the package, never a change of module binding.
    pub(super) fn rapid_package_ready(&self, id: &str) -> bool {
        cfg!(windows)
            && rapid_package(id)
                .is_some_and(|manifest| self.rapid_ocr.missing_files(manifest).next().is_none())
    }

    pub(super) fn restore_installed_rapid(&self) -> AppResult<bool> {
        if !self.rapid_package_ready(RAPID_DEFAULT)
            || self.settings.pool()?.asset(RAPID_DEFAULT)?.install_state == ModelInstallState::Ready
        {
            return Ok(false);
        }
        let mut restored = false;
        self.settings.update_pool(|pool| {
            let mut asset = pool.asset(RAPID_DEFAULT)?.clone();
            if asset.install_state == ModelInstallState::Ready {
                return Ok(pool.clone());
            }
            restored = true;
            asset.install_state = ModelInstallState::Ready;
            pool.upsert_asset(asset)
        })?;
        Ok(restored)
    }

    pub async fn import_model_file(&self, kind: ModelKind, path: &Path) -> AppResult<bool> {
        if kind == ModelKind::Ocr {
            // Preserve single-file imports of the legacy multilingual recognizer.
            if path.is_file()
                && path.file_name().is_some_and(|name| {
                    name == bs_core::catalog::RAPID_V6_MEDIUM_FILES[2].file_name
                })
            {
                self.downloads.import_local_ocr(path)?;
                return Ok(false);
            }
            // Prefer the package with the most matching files. Shared-only ties use small.
            let mut best = None;
            let mut best_count = 0;
            for id in bs_core::ProviderRegistry::all().iter().map(|p| p.key) {
                let Some(manifest) = rapid_package(id) else {
                    continue;
                };
                let count = manifest
                    .iter()
                    .filter(|file| {
                        path.file_name().is_some_and(|name| name == file.file_name)
                            || path.is_dir() && path.join(file.file_name).is_file()
                    })
                    .count();
                if count > best_count {
                    best = Some(id);
                    best_count = count;
                }
            }
            if let Some(id) = best {
                return self.set_model_file(id, path).await;
            }
        }
        match kind {
            ModelKind::Translation => self.downloads.import_local_gguf(path, "")?,
            ModelKind::Ocr => self.downloads.import_local_ocr(path)?,
        };
        Ok(false)
    }

    pub async fn delete_model(&self, id: &str) -> AppResult<()> {
        let pool = self.settings.pool()?;
        match pool.asset(id) {
            Ok(asset) if asset.source == ModelSource::LocalManaged => {
                self.check_file_changes_allowed(id)?;
                if asset.has_rapid_package() {
                    self.rapid_ocr
                        .update_base_files(self.downloads.delete_model(id))
                        .await?;
                    return Ok(());
                }
                if asset.kind == ModelKind::Ocr {
                    self.rapid_ocr.invalidate_extension().await;
                }
                self.downloads.delete_model(id).await?;
            }
            Ok(_) => self.remove_custom_model(id)?,
            Err(CoreError::UnknownModel) => (),
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn check_file_changes_allowed(&self, id: &str) -> AppResult<()> {
        if self.current_network().is_some_and(|network| {
            network.runtime.subscribe().borrow().model_id.as_deref() == Some(id)
        }) {
            return Err(AppError::Message("model-file-in-use"));
        }
        Ok(())
    }
}
