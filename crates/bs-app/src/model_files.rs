use std::path::Path;

use bs_core::{
    CoreError, ModelInstallState, ModelKind, ModelSource, ModuleId,
    catalog::{RAPID_DEFAULT, RAPID_V5_SERVER, RAPID_V6_MEDIUM, WINDOWS_NATIVE_OCR, rapid_package},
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
            return self.activate_installed_rapid(id);
        }
        if asset.kind == ModelKind::Ocr {
            self.rapid_ocr.invalidate_extension().await;
        }
        self.downloads.attach_local_file(id, path).await?;
        Ok(false)
    }

    pub(crate) fn activate_installed_rapid(&self, id: &str) -> AppResult<bool> {
        self.activate_rapid(id, false)
    }

    pub(super) fn restore_installed_rapid(&self) -> AppResult<()> {
        if cfg!(windows)
            && self.rapid_ocr.base_files_present()
            && self.settings.pool()?.asset(RAPID_DEFAULT)?.install_state != ModelInstallState::Ready
        {
            self.activate_rapid(RAPID_DEFAULT, true)?;
        }
        Ok(())
    }

    fn activate_rapid(&self, id: &str, legacy_only: bool) -> AppResult<bool> {
        if !cfg!(windows) || id != RAPID_DEFAULT || !self.rapid_ocr.base_files_present() {
            return Ok(false);
        }
        let mut switched = false;
        self.settings.update_pool(|pool| {
            let mut asset = pool.asset(RAPID_DEFAULT)?.clone();
            if legacy_only && asset.install_state == ModelInstallState::Ready {
                return Ok(pool.clone());
            }
            asset.install_state = ModelInstallState::Ready;
            let mut next = pool.upsert_asset(asset)?;
            for module in [ModuleId::Capture, ModuleId::IoTranslate] {
                let binding = &pool.bindings()[&module];
                if binding.ocr_model_id.as_deref() == Some(WINDOWS_NATIVE_OCR) {
                    let mut binding = binding.clone();
                    binding.ocr_model_id = Some(RAPID_DEFAULT.into());
                    next = next.bind_module(binding)?;
                    switched = true;
                }
            }
            Ok(next)
        })?;
        Ok(switched)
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
            for id in [RAPID_DEFAULT, RAPID_V6_MEDIUM, RAPID_V5_SERVER] {
                let manifest = rapid_package(id).expect("built-in package");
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
