use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    CoreError, ModelKind, ModelPoolCatalog, ModelSource, ModuleId,
    catalog::{RAPID_DEFAULT, WINDOWS_NATIVE_OCR},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelInstallState {
    Ready,
    NotInstalled,
    Downloading,
    Imported,
    NeedsConfiguration,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDownloadSource {
    pub file_name: String,
    pub primary_url: String,
    pub sha256: String,
    pub mirror_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelAsset {
    pub id: String,
    pub kind: ModelKind,
    pub source: ModelSource,
    pub name: String,
    pub provider_key: String,
    pub description: String,
    pub badge: Option<String>,
    pub estimated_latency_label: String,
    pub quality_summary: String,
    pub language_count: Option<u32>,
    pub size_bytes: Option<u64>,
    pub install_state: ModelInstallState,
    pub local_file_path: Option<PathBuf>,
    pub endpoint: Option<String>,
    pub remote_model_name: Option<String>,
    #[serde(default)]
    pub requires_api_key: bool,
    #[serde(skip)]
    pub has_configured_secret: bool,
    #[serde(default)]
    pub is_built_in: bool,
    #[serde(default)]
    pub is_mandatory: bool,
    #[serde(default)]
    pub is_recommended: bool,
    pub download: Option<ModelDownloadSource>,
}

impl ModelAsset {
    pub fn has_rapid_package(&self) -> bool {
        self.is_built_in && crate::catalog::rapid_package(&self.id).is_some()
    }

    pub fn is_downloadable(&self) -> bool {
        self.is_built_in && (self.download.is_some() || self.has_rapid_package())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleBinding {
    pub module_id: ModuleId,
    pub translation_model_id: String,
    pub ocr_model_id: Option<String>,
    pub source_language: String,
    pub target_language: String,
}

impl ModuleBinding {
    pub const MODULES: [ModuleId; 3] = [
        ModuleId::Capture,
        ModuleId::IoTranslate,
        ModuleId::SelectionTranslate,
    ];

    pub fn default_for(module_id: ModuleId) -> Result<Self, CoreError> {
        if !Self::MODULES.contains(&module_id) {
            return Err(CoreError::InvalidBinding);
        }
        Ok(Self {
            module_id,
            // Prefer a mainland-direct engine with no key or resident model.
            translation_model_id: "volcengine-free".into(),
            ocr_model_id: (module_id != ModuleId::SelectionTranslate).then(|| {
                if cfg!(windows) {
                    WINDOWS_NATIVE_OCR
                } else {
                    RAPID_DEFAULT
                }
                .into()
            }),
            source_language: "auto".into(),
            target_language: "zh-Hans".into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPoolState {
    assets: Vec<ModelAsset>,
    bindings: BTreeMap<ModuleId, ModuleBinding>,
}

impl Default for ModelPoolState {
    fn default() -> Self {
        Self::new(ModelPoolCatalog::default_assets(), BTreeMap::new())
            .expect("the built-in catalog must support the default module bindings")
    }
}

impl ModelPoolState {
    pub fn new(
        assets: Vec<ModelAsset>,
        mut bindings: BTreeMap<ModuleId, ModuleBinding>,
    ) -> Result<Self, CoreError> {
        let mut ids = BTreeSet::new();
        if assets
            .iter()
            .any(|asset| asset.id.trim().is_empty() || !ids.insert(&asset.id))
        {
            return Err(CoreError::InvalidModelId);
        }
        for module in ModuleBinding::MODULES {
            if let std::collections::btree_map::Entry::Vacant(entry) = bindings.entry(module) {
                entry.insert(ModuleBinding::default_for(module)?);
            }
        }
        let pool = Self { assets, bindings };
        for (&module, binding) in &pool.bindings {
            if module != binding.module_id {
                return Err(CoreError::InvalidBinding);
            }
            pool.validate_binding(binding)?;
        }
        Ok(pool)
    }

    pub fn assets(&self) -> &[ModelAsset] {
        &self.assets
    }

    pub fn bindings(&self) -> &BTreeMap<ModuleId, ModuleBinding> {
        &self.bindings
    }

    pub fn asset(&self, id: &str) -> Result<&ModelAsset, CoreError> {
        self.assets
            .iter()
            .find(|asset| asset.id == id)
            .ok_or(CoreError::UnknownModel)
    }

    fn validate_binding(&self, binding: &ModuleBinding) -> Result<(), CoreError> {
        let valid_ocr = match (binding.module_id, binding.ocr_model_id.as_deref()) {
            (ModuleId::SelectionTranslate, None) => true,
            (ModuleId::Capture | ModuleId::IoTranslate, Some(id)) => self
                .asset(id)
                .is_ok_and(|asset| asset.kind == ModelKind::Ocr),
            _ => false,
        };
        if !valid_ocr
            || !self
                .asset(&binding.translation_model_id)
                .is_ok_and(|asset| asset.kind == ModelKind::Translation)
            || binding.source_language.trim().is_empty()
            || !matches!(
                binding.target_language.as_str(),
                "zh-Hans" | "zh-Hant" | "en" | "ja" | "ko" | "fr" | "de" | "es" | "ru"
            )
        {
            return Err(CoreError::InvalidBinding);
        }
        Ok(())
    }

    pub fn bind_module(&self, binding: ModuleBinding) -> Result<Self, CoreError> {
        self.validate_binding(&binding)?;
        let mut pool = self.clone();
        pool.bindings.insert(binding.module_id, binding);
        Ok(pool)
    }

    pub fn upsert_asset(&self, asset: ModelAsset) -> Result<Self, CoreError> {
        let mut assets = self.assets.clone();
        if let Some(existing) = assets.iter_mut().find(|existing| existing.id == asset.id) {
            if existing.is_built_in != asset.is_built_in
                || (existing.is_built_in
                    && (existing.kind != asset.kind
                        || existing.source != asset.source
                        || existing.provider_key != asset.provider_key
                        || existing.is_mandatory != asset.is_mandatory))
            {
                return Err(CoreError::BuiltInModel);
            }
            *existing = asset;
        } else {
            if asset.is_built_in || asset.is_mandatory {
                return Err(CoreError::BuiltInModel);
            }
            assets.push(asset);
        }
        Self::new(assets, self.bindings.clone())
    }

    pub fn remove_custom_asset(&self, id: &str) -> Result<Self, CoreError> {
        let asset = self.asset(id)?;
        if asset.is_built_in || asset.is_mandatory {
            return Err(CoreError::BuiltInModel);
        }
        let mut pool = self.clone();
        pool.assets.retain(|asset| asset.id != id);
        for binding in pool.bindings.values_mut() {
            let default = ModuleBinding::default_for(binding.module_id)?;
            if binding.translation_model_id == id {
                binding.translation_model_id = default.translation_model_id;
            }
            if binding.ocr_model_id.as_deref() == Some(id) {
                binding.ocr_model_id = default.ocr_model_id;
            }
        }
        Self::new(pool.assets, pool.bindings)
    }
}
