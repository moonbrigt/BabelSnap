use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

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
    /// A model owner's declaration, independent of the transport and probe result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_input: Option<bool>,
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

    pub fn vision_package(&self) -> Option<&'static crate::catalog::VisionPackage> {
        if self.is_built_in
            && self.provider_key == "local-gguf"
            && self.source == ModelSource::LocalManaged
            && self.kind == ModelKind::Translation
        {
            crate::catalog::vision_package(&self.id)
        } else {
            None
        }
    }

    pub fn is_downloadable(&self) -> bool {
        self.is_built_in
            && (self.download.is_some()
                || self.has_rapid_package()
                || self.vision_package().is_some())
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureTranslationMode {
    #[default]
    Ocr,
    Vision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleBinding {
    pub module_id: ModuleId,
    #[serde(default)]
    pub translation_model_id: Option<String>,
    #[serde(default)]
    pub ocr_model_id: Option<String>,
    #[serde(default)]
    pub capture_mode: CaptureTranslationMode,
    #[serde(default)]
    pub vision_model_id: Option<String>,
    /// Legacy silent OCR only allowed native fallback on an inherited route.
    #[serde(default)]
    pub allow_native_fallback: bool,
    pub source_language: String,
    pub target_language: String,
}

impl ModuleBinding {
    pub const MODULES: [ModuleId; 3] = [
        ModuleId::Capture,
        ModuleId::IoTranslate,
        ModuleId::SelectionTranslate,
    ];

    pub fn supports(module: ModuleId, kind: ModelKind) -> bool {
        match kind {
            ModelKind::Translation => Self::MODULES.contains(&module),
            ModelKind::Ocr => matches!(
                module,
                ModuleId::Capture | ModuleId::IoTranslate | ModuleId::SilentOcr
            ),
        }
    }

    pub fn model_id(&self, kind: ModelKind) -> Option<&str> {
        match kind {
            ModelKind::Translation => self.translation_model_id.as_deref(),
            ModelKind::Ocr => self.ocr_model_id.as_deref(),
        }
    }

    pub fn default_for(module_id: ModuleId) -> Result<Self, CoreError> {
        if !Self::MODULES.contains(&module_id) && module_id != ModuleId::SilentOcr {
            return Err(CoreError::InvalidBinding);
        }
        Ok(Self {
            module_id,
            translation_model_id: None,
            ocr_model_id: None,
            capture_mode: CaptureTranslationMode::Ocr,
            vision_model_id: None,
            allow_native_fallback: false,
            source_language: "auto".into(),
            target_language: "zh-Hans".into(),
        })
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelDefaults {
    pub default_translation_binding: Option<String>,
    pub default_ocr_binding: Option<String>,
}

impl ModelDefaults {
    pub fn binding(&self, kind: ModelKind) -> &str {
        match kind {
            // Prefer a mainland-direct engine with no key or resident model.
            ModelKind::Translation => self
                .default_translation_binding
                .as_deref()
                .unwrap_or("volcengine-free"),
            ModelKind::Ocr => self
                .default_ocr_binding
                .as_deref()
                .unwrap_or(if cfg!(windows) {
                    WINDOWS_NATIVE_OCR
                } else {
                    RAPID_DEFAULT
                }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedBinding<'a> {
    pub asset: &'a ModelAsset,
    pub follows_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPoolState {
    // Readers own a stable snapshot while settings or download state can change.
    // A binding edit never has to copy the catalog, or vice versa.
    assets: Arc<Vec<ModelAsset>>,
    bindings: Arc<BTreeMap<ModuleId, ModuleBinding>>,
    defaults: ModelDefaults,
    unconfirmed: BTreeSet<ModuleId>,
    unconfirmed_ocr: BTreeSet<ModuleId>,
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
        bindings: BTreeMap<ModuleId, ModuleBinding>,
    ) -> Result<Self, CoreError> {
        Self::from_settings(assets, bindings, ModelDefaults::default(), BTreeSet::new())
    }

    pub fn from_settings(
        assets: Vec<ModelAsset>,
        mut bindings: BTreeMap<ModuleId, ModuleBinding>,
        defaults: ModelDefaults,
        unconfirmed: BTreeSet<ModuleId>,
    ) -> Result<Self, CoreError> {
        for module in ModuleBinding::MODULES
            .into_iter()
            .chain([ModuleId::SilentOcr])
        {
            if let std::collections::btree_map::Entry::Vacant(entry) = bindings.entry(module) {
                entry.insert(ModuleBinding::default_for(module)?);
            }
        }
        let pool = Self {
            assets: Arc::new(assets),
            bindings: Arc::new(bindings),
            defaults,
            unconfirmed: BTreeSet::new(),
            unconfirmed_ocr: BTreeSet::new(),
        }
        .with_unconfirmed(unconfirmed)?;
        pool.validate()?;
        Ok(pool)
    }

    fn validate(&self) -> Result<(), CoreError> {
        let mut ids = BTreeSet::new();
        if self
            .assets
            .iter()
            .any(|asset| asset.id.trim().is_empty() || !ids.insert(&asset.id))
        {
            return Err(CoreError::InvalidModelId);
        }
        for kind in [ModelKind::Translation, ModelKind::Ocr] {
            if !self.matches_kind(self.defaults.binding(kind), kind) {
                return Err(CoreError::InvalidBinding);
            }
        }
        for (&module, binding) in self.bindings.iter() {
            if module != binding.module_id {
                return Err(CoreError::InvalidBinding);
            }
            self.validate_binding(binding)?;
        }
        Ok(())
    }

    pub fn assets(&self) -> &[ModelAsset] {
        &self.assets
    }

    pub fn bindings(&self) -> &BTreeMap<ModuleId, ModuleBinding> {
        &self.bindings
    }

    pub fn defaults(&self) -> &ModelDefaults {
        &self.defaults
    }

    pub fn unconfirmed_translation_modules(&self) -> &BTreeSet<ModuleId> {
        &self.unconfirmed
    }

    pub fn with_unconfirmed(mut self, modules: BTreeSet<ModuleId>) -> Result<Self, CoreError> {
        if !modules.iter().all(|id| ModuleBinding::MODULES.contains(id)) {
            return Err(CoreError::InvalidBinding);
        }
        self.unconfirmed = modules;
        Ok(self)
    }

    pub fn unconfirmed_ocr_modules(&self) -> &BTreeSet<ModuleId> {
        &self.unconfirmed_ocr
    }

    pub fn with_unconfirmed_ocr(mut self, modules: BTreeSet<ModuleId>) -> Result<Self, CoreError> {
        if !modules
            .iter()
            .all(|&module| ModuleBinding::supports(module, ModelKind::Ocr))
        {
            return Err(CoreError::InvalidBinding);
        }
        self.unconfirmed_ocr = modules;
        Ok(self)
    }

    /// Resolve legacy nulls once, without confirming a damaged route. The
    /// original file is left intact until the next ordinary settings write.
    pub fn into_module_bindings(mut self) -> Self {
        for module in ModuleBinding::MODULES
            .into_iter()
            .chain([ModuleId::SilentOcr])
        {
            let text = self
                .resolve_module_translation(module)
                .map(|b| b.asset.id.clone());
            let ocr = self.resolve_module_ocr(module).map(|b| b.asset.id.clone());
            let binding = Arc::make_mut(&mut self.bindings)
                .get_mut(&module)
                .expect("validated module");
            if binding.translation_model_id.is_none() {
                binding.translation_model_id = text;
            }
            if binding.ocr_model_id.is_none() {
                binding.allow_native_fallback = module == ModuleId::SilentOcr && ocr.is_some();
                if ocr.is_none() && ModuleBinding::supports(module, ModelKind::Ocr) {
                    self.unconfirmed_ocr.insert(module);
                }
                binding.ocr_model_id = ocr;
            }
        }
        self
    }

    pub fn capture_vision_model(&self) -> Option<&ModelAsset> {
        let binding = self.bindings.get(&ModuleId::Capture)?;
        // The text model guard must never be cleared by a visual choice and
        // never invalidate a separately selected local visual service.
        if binding.capture_mode != CaptureTranslationMode::Vision {
            return None;
        }
        let model = self.asset(binding.vision_model_id.as_deref()?).ok()?;
        crate::ProviderRegistry::vision_support(model)
            .is_ok()
            .then_some(model)
    }

    /// For decoding and testing legacy profiles. No product action sets a default.
    pub fn with_default(&self, kind: ModelKind, id: &str) -> Result<Self, CoreError> {
        if !self.matches_kind(id, kind) {
            return Err(CoreError::InvalidBinding);
        }
        let mut pool = self.clone();
        match kind {
            ModelKind::Translation => pool.defaults.default_translation_binding = Some(id.into()),
            ModelKind::Ocr => pool.defaults.default_ocr_binding = Some(id.into()),
        }
        Ok(pool)
    }

    pub fn with_assets(&self, assets: Vec<ModelAsset>) -> Result<Self, CoreError> {
        let pool = Self {
            assets: Arc::new(assets),
            ..self.clone()
        };
        pool.validate()?;
        Ok(pool)
    }

    /// Project transient download/file status without changing persisted bindings
    /// or copying any catalog data when the status is already up to date.
    pub fn with_install_states(
        mut self,
        mut state: impl FnMut(&ModelAsset) -> ModelInstallState,
    ) -> Self {
        for i in 0..self.assets.len() {
            let next = state(&self.assets[i]);
            if self.assets[i].install_state != next {
                Arc::make_mut(&mut self.assets)[i].install_state = next;
            }
        }
        self
    }

    pub fn resolve_module_translation(&self, module: ModuleId) -> Option<ResolvedBinding<'_>> {
        if !ModuleBinding::MODULES.contains(&module) || self.unconfirmed.contains(&module) {
            return None;
        }
        let id = self.bindings.get(&module)?.translation_model_id.as_deref();
        self.resolve(ModelKind::Translation, id)
    }

    pub fn resolve_module_ocr(&self, module: ModuleId) -> Option<ResolvedBinding<'_>> {
        if !ModuleBinding::supports(module, ModelKind::Ocr)
            || self.unconfirmed_ocr.contains(&module)
        {
            return None;
        }
        let id = self.bindings.get(&module)?.ocr_model_id.as_deref();
        let resolved = self.resolve(ModelKind::Ocr, id)?;
        // Recovered translation modules may still use offline OCR while awaiting confirmation.
        if resolved.follows_default
            && self.unconfirmed.contains(&module)
            && (matches!(
                resolved.asset.source,
                ModelSource::Cloud | ModelSource::Free
            ) || resolved.asset.endpoint.is_some())
        {
            return None;
        }
        Some(resolved)
    }

    fn resolve(&self, kind: ModelKind, id: Option<&str>) -> Option<ResolvedBinding<'_>> {
        Some(ResolvedBinding {
            asset: self
                .asset(id.unwrap_or_else(|| self.defaults.binding(kind)))
                .ok()?,
            follows_default: id.is_none(),
        })
    }

    pub fn asset(&self, id: &str) -> Result<&ModelAsset, CoreError> {
        self.assets
            .iter()
            .find(|asset| asset.id == id)
            .ok_or(CoreError::UnknownModel)
    }

    fn matches_kind(&self, id: &str, kind: ModelKind) -> bool {
        self.asset(id).is_ok_and(|asset| asset.kind == kind)
    }

    fn validate_binding(&self, binding: &ModuleBinding) -> Result<(), CoreError> {
        let module = binding.module_id;
        if (!ModuleBinding::MODULES.contains(&module) && module != ModuleId::SilentOcr)
            || binding.ocr_model_id.as_deref().is_some_and(|id| {
                module == ModuleId::SelectionTranslate || !self.matches_kind(id, ModelKind::Ocr)
            })
            || binding.translation_model_id.as_deref().is_some_and(|id| {
                module == ModuleId::SilentOcr || !self.matches_kind(id, ModelKind::Translation)
            })
            || (module != ModuleId::Capture
                && (binding.capture_mode != CaptureTranslationMode::Ocr
                    || binding.vision_model_id.is_some()))
            || binding
                .vision_model_id
                .as_deref()
                .is_some_and(|id| !self.matches_kind(id, ModelKind::Translation))
            || binding.source_language.trim().is_empty()
            || !crate::TRANSLATION_LANGUAGES[1..].contains(&binding.target_language.as_str())
        {
            return Err(CoreError::InvalidBinding);
        }
        Ok(())
    }

    pub fn bind_module(&self, mut binding: ModuleBinding) -> Result<Self, CoreError> {
        self.validate_binding(&binding)?;
        if binding.module_id != ModuleId::SilentOcr
            || self.bindings[&binding.module_id].ocr_model_id != binding.ocr_model_id
        {
            binding.allow_native_fallback = false;
        }
        let mut pool = self.clone();
        Arc::make_mut(&mut pool.bindings).insert(binding.module_id, binding);
        Ok(pool)
    }

    pub fn upsert_asset(&self, asset: ModelAsset) -> Result<Self, CoreError> {
        let mut assets = self.assets.to_vec();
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
        let mut pool = self.with_assets(assets)?;
        if let Some(binding) = pool.bindings.get(&ModuleId::Capture)
            && let Some(id) = binding.vision_model_id.as_deref()
            && let (Ok(old), Some(new)) = (self.asset(id), pool.assets.iter().find(|a| a.id == id))
            && (old.endpoint != new.endpoint
                || old.provider_key != new.provider_key
                || old.source != new.source
                || old.remote_model_name != new.remote_model_name
                || old.image_input != new.image_input)
        {
            Arc::make_mut(&mut pool.bindings)
                .get_mut(&ModuleId::Capture)
                .expect("validated module")
                .vision_model_id = None;
        }
        Ok(pool)
    }

    pub fn remove_custom_asset(&self, id: &str) -> Result<Self, CoreError> {
        let asset = self.asset(id)?;
        if asset.is_built_in || asset.is_mandatory {
            return Err(CoreError::BuiltInModel);
        }
        let kind = asset.kind;
        let mut pool = self.clone();
        Arc::make_mut(&mut pool.assets).retain(|asset| asset.id != id);
        let default = match kind {
            ModelKind::Translation => &mut pool.defaults.default_translation_binding,
            ModelKind::Ocr => &mut pool.defaults.default_ocr_binding,
        };
        if default.as_deref() == Some(id) {
            *default = None;
        }
        // Removing a service is never consent to send content to another one.
        // A removed visual choice must not disturb the independent OCR path.
        let guard = match kind {
            ModelKind::Translation => &mut pool.unconfirmed,
            ModelKind::Ocr => &mut pool.unconfirmed_ocr,
        };
        guard.extend(self.bindings.values().filter_map(|binding| {
            (ModuleBinding::supports(binding.module_id, kind)
                && binding
                    .model_id(kind)
                    .unwrap_or_else(|| self.defaults.binding(kind))
                    == id)
                .then_some(binding.module_id)
        }));
        for binding in Arc::make_mut(&mut pool.bindings).values_mut() {
            if binding.vision_model_id.as_deref() == Some(id) {
                binding.vision_model_id = None;
            }
            let model_id = match kind {
                ModelKind::Translation => &mut binding.translation_model_id,
                ModelKind::Ocr => &mut binding.ocr_model_id,
            };
            if model_id.as_deref() == Some(id) {
                *model_id = None;
            }
        }
        pool.validate()?;
        Ok(pool)
    }

    pub fn modules_using_asset<'a>(
        &'a self,
        asset: &'a ModelAsset,
    ) -> impl Iterator<Item = ModuleId> + 'a {
        self.bindings.values().filter_map(move |binding| {
            let id = binding
                .model_id(asset.kind)
                .unwrap_or_else(|| self.defaults.binding(asset.kind));
            ((ModuleBinding::supports(binding.module_id, asset.kind) && id == asset.id)
                || binding.vision_model_id.as_deref() == Some(asset.id.as_str()))
            .then_some(binding.module_id)
        })
    }
}
