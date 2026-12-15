use std::collections::BTreeMap;

use bs_core::{
    CoreError, ModelAsset, ModelInstallState, ModelKind, ModelSource, ProviderDescriptor,
    ProviderRegistry, validate_endpoint_url,
};
use bs_providers::{ModelTestResult, RemoteModelsResult};
use zeroize::{Zeroize, Zeroizing};

use crate::controller::{AppError, AppResult, AppService};

pub struct ModelDraft {
    pub id: String,
    pub provider: String,
    pub kind: ModelKind,
    pub name: String,
    pub endpoint: String,
    pub model_or_region: String,
    pub image_input: Option<bool>,
    pub first: Zeroizing<String>,
    pub second: Zeroizing<String>,
}

impl ModelDraft {
    fn secrets(&self, descriptor: &ProviderDescriptor) -> Credentials {
        Credentials(
            descriptor
                .credential_fields
                .iter()
                .zip([&self.first, &self.second])
                .filter(|(_, value)| !value.trim().is_empty())
                .map(|(field, value)| (field.key.into(), value.to_string()))
                .collect(),
        )
    }
}

#[derive(Default)]
struct Credentials(BTreeMap<String, String>);

impl Drop for Credentials {
    fn drop(&mut self) {
        for value in self.0.values_mut() {
            value.zeroize();
        }
    }
}

impl AppService {
    pub async fn test_connection(&self, id: &str) -> AppResult<ModelTestResult> {
        let pool = self.settings.pool()?;
        let asset = pool.asset(id)?;
        let network = self.network()?;
        Ok(match asset.kind {
            ModelKind::Translation => network.router.test_connection(id).await,
            ModelKind::Ocr => network.ocr.probe(id).await,
        })
    }

    pub async fn test_image_input(&self, id: &str) -> AppResult<ModelTestResult> {
        let pool = self.settings.pool()?;
        let asset = pool.asset(id)?;
        if ProviderRegistry::vision_support(asset).is_err() {
            return Err(AppError::Message("vision-unavailable"));
        }
        let checks = || {
            self.image_checks
                .lock()
                .map_err(|_| bs_storage::StorageError::LockPoisoned)
        };
        checks()?.remove(id);
        let result = self
            .network()?
            .router
            .check_image_input(asset, bs_ocr::probe_png())
            .await?;
        if !result.translated_text.trim().eq_ignore_ascii_case("hello") {
            return Err(AppError::Message("vision-sample"));
        }
        checks()?.insert(id.to_owned(), asset.clone());
        Ok(ModelTestResult {
            ok: true,
            latency_ms: result.latency_ms,
            sample_output: None,
            error_message: None,
        })
    }

    pub fn save_model(&self, draft: ModelDraft) -> AppResult<()> {
        let descriptor = ProviderRegistry::get(&draft.provider)?;
        let credentials = draft.secrets(descriptor);
        if draft.id.is_empty() {
            self.create_custom_model(draft, &credentials, false)
        } else {
            self.configure_model(draft, &credentials)
        }
    }

    fn configure_model(&self, draft: ModelDraft, credentials: &Credentials) -> AppResult<()> {
        let previous = self.settings.pool()?.asset(&draft.id)?.clone();
        if previous.provider_key != draft.provider || !ProviderRegistry::is_configurable(&previous)
        {
            return Err(AppError::Message("not-configurable"));
        }
        let mut next = prepare(previous.clone(), &draft)?;
        if !next.is_built_in
            && next.source == ModelSource::LocalExternal
            && !credentials.0.is_empty()
        {
            next.requires_api_key = true;
        }
        self.persist_model(Some(&previous), next, credentials)
    }

    fn create_custom_model(
        &self,
        draft: ModelDraft,
        credentials: &Credentials,
        local: bool,
    ) -> AppResult<()> {
        if !ProviderRegistry::allows_custom_instance(draft.kind, &draft.provider) {
            return Err(CoreError::UnknownProvider.into());
        }
        let mut asset = ModelAsset {
            id: uuid::Uuid::new_v4().to_string(),
            provider_key: draft.provider.clone(),
            kind: draft.kind,
            source: if local {
                ModelSource::LocalExternal
            } else {
                ModelSource::Cloud
            },
            name: String::new(),
            description: String::new(),
            badge: Some(if local { "本机" } else { "云端" }.into()),
            estimated_latency_label: if local {
                "取决于设备"
            } else {
                "取决于网络"
            }
            .into(),
            quality_summary: String::new(),
            language_count: None,
            size_bytes: None,
            install_state: ModelInstallState::NeedsConfiguration,
            local_file_path: None,
            endpoint: None,
            remote_model_name: None,
            image_input: None,
            requires_api_key: !local,
            has_configured_secret: false,
            is_built_in: false,
            is_mandatory: false,
            is_recommended: false,
            download: None,
        };
        if local {
            asset.requires_api_key = !credentials.0.is_empty();
        }
        let next = prepare(asset, &draft)?;
        self.persist_model(None, next, credentials)
    }

    fn persist_model(
        &self,
        previous: Option<&ModelAsset>,
        mut next: ModelAsset,
        credentials: &Credentials,
    ) -> AppResult<()> {
        let retained = previous
            .filter(|old| canonical_endpoint(old) == canonical_endpoint(&next))
            .map(|old| self.secrets.resolve_for(old))
            .transpose()?;
        let complete = ProviderRegistry::required_keys(&next).iter().all(|key| {
            credentials.0.contains_key(*key)
                || retained
                    .as_ref()
                    .is_some_and(|saved| saved.contains_key(*key))
        });
        if !complete
            && (!credentials.0.is_empty()
                || previous.is_none()
                || previous.is_some_and(|old| canonical_endpoint(old) != canonical_endpoint(&next)))
        {
            return Err(AppError::Message("credentials-required"));
        }
        next.install_state = if complete {
            ModelInstallState::Ready
        } else {
            ModelInstallState::NeedsConfiguration
        };
        self.secrets.commit_configuration(
            &next.id,
            previous,
            Some(&next),
            &credentials.0,
            || {
                self.settings.update_pool(|pool| {
                    if pool.asset(&next.id).ok() != previous {
                        return Err(CoreError::InvalidModelId);
                    }
                    pool.upsert_asset(next.clone())
                })
            },
        )?;
        Ok(())
    }

    pub fn remove_custom_model(&self, id: &str) -> AppResult<()> {
        let previous = self.settings.pool()?.asset(id)?.clone();
        if previous.is_built_in || previous.is_mandatory {
            return Err(CoreError::BuiltInModel.into());
        }
        self.secrets
            .commit_configuration(id, Some(&previous), None, &BTreeMap::new(), || {
                self.settings.update_pool(|pool| {
                    if pool.asset(id)? != &previous {
                        return Err(CoreError::InvalidModelId);
                    }
                    pool.remove_custom_asset(id)
                })
            })?;
        Ok(())
    }

    pub fn register_local_model(
        &self,
        base: &str,
        name: &str,
        key: Zeroizing<String>,
        kind: ModelKind,
        image_input: bool,
    ) -> AppResult<()> {
        let base = validate_endpoint_url(base.trim(), true)?;
        let base = base.trim_end_matches('/');
        let endpoint = if base.to_ascii_lowercase().ends_with("/v1") {
            base.into()
        } else {
            format!("{base}/v1")
        };
        let provider = local_provider(kind);
        let draft = ModelDraft {
            id: String::new(),
            provider: provider.into(),
            kind,
            name: name.into(),
            model_or_region: name.into(),
            image_input: (kind == ModelKind::Translation).then_some(image_input),
            endpoint,
            first: key,
            second: Zeroizing::default(),
        };
        let credentials = draft.secrets(ProviderRegistry::get(provider)?);
        self.create_custom_model(draft, &credentials, true)
    }

    pub async fn discover_local_models(
        &self,
        base: &str,
        key: &str,
    ) -> AppResult<RemoteModelsResult> {
        let network = self.network()?;
        Ok(network
            .discovery
            .discover_local(base.trim(), Some(key.trim()))
            .await)
    }

    pub async fn fetch_remote_models(&self, draft: ModelDraft) -> AppResult<RemoteModelsResult> {
        let descriptor = ProviderRegistry::get(&draft.provider)?;
        if descriptor.kind != draft.kind || !descriptor.supports_remote_model_fetch {
            return Err(AppError::Message("fetch-unavailable"));
        }
        let pool = self.settings.pool()?;
        let saved = if draft.id.is_empty() {
            None
        } else {
            Some(pool.asset(&draft.id)?)
        };
        if saved.is_some_and(|asset| asset.provider_key != descriptor.key) {
            return Err(CoreError::UnknownProvider.into());
        }
        let local = saved.is_some_and(|asset| asset.source == ModelSource::LocalExternal);
        let endpoint = normalize_endpoint(
            &draft.endpoint,
            descriptor,
            local,
            saved.and_then(|a| a.endpoint.as_deref()),
        )?
        .ok_or(CoreError::InvalidEndpoint)?;
        let bound = saved
            .filter(|asset| canonical_endpoint(asset).as_deref() == Some(&endpoint))
            .map(|asset| self.secrets.resolve_for(asset))
            .transpose()?;
        let key = if draft.first.trim().is_empty() {
            bound
                .as_ref()
                .and_then(|secrets| secrets.get("apiKey"))
                .map(String::as_str)
        } else {
            Some(draft.first.trim())
        };
        let network = self.network()?;
        Ok(network
            .discovery
            .fetch_remote_models(
                &endpoint,
                key,
                draft.kind == ModelKind::Ocr,
                descriptor.chat_protocol == Some(bs_core::ChatProtocol::AnthropicMessages),
            )
            .await)
    }
}

pub(crate) fn local_provider(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::Translation => "openai-compatible",
        ModelKind::Ocr => "cloud-vision-ocr",
    }
}

fn prepare(mut asset: ModelAsset, draft: &ModelDraft) -> AppResult<ModelAsset> {
    let descriptor = ProviderRegistry::get(&asset.provider_key)?;
    let local = asset.source == ModelSource::LocalExternal;
    asset.endpoint = normalize_endpoint(
        &draft.endpoint,
        descriptor,
        local,
        asset.endpoint.as_deref(),
    )?;
    let value = draft.model_or_region.trim();
    if descriptor.uses_remote_model_name && value.is_empty() {
        return Err(AppError::Message("model-name-required"));
    }
    if value.chars().any(char::is_control)
        || (descriptor.supports_region
            && !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)))
    {
        return Err(AppError::Message("invalid-model-value"));
    }
    asset.remote_model_name = ((descriptor.uses_remote_model_name || descriptor.supports_region)
        && !value.is_empty())
    .then(|| value.into());
    if !asset.is_built_in {
        if asset.kind == ModelKind::Translation {
            asset.image_input = draft.image_input;
        }
        let name = draft.name.trim();
        if name.chars().any(char::is_control) {
            return Err(AppError::Message("invalid-model-value"));
        }
        asset.name = if !name.is_empty() {
            name.into()
        } else if descriptor.uses_remote_model_name {
            value.into()
        } else {
            bs_core::ModelPoolCatalog::default_assets()
                .into_iter()
                .find(|a| a.provider_key == descriptor.key)
                .ok_or(CoreError::UnknownProvider)?
                .name
        };
    }
    Ok(asset)
}

pub(crate) fn normalize_endpoint(
    raw: &str,
    descriptor: &ProviderDescriptor,
    local: bool,
    previous: Option<&str>,
) -> AppResult<Option<String>> {
    let value = match raw.trim() {
        "" => descriptor.default_endpoint,
        value => Some(value),
    };
    let Some(value) = value else {
        return if descriptor.requires_endpoint {
            Err(CoreError::InvalidEndpoint.into())
        } else {
            Ok(None)
        };
    };
    let canonical = endpoint_identity(value, local)?;
    // Existing endpoints are bases, even when a tenant path resembles an operation.
    // Re-saving an unchanged address must preserve both the path and its binding.
    if let Some(protocol) = descriptor.chat_protocol
        && previous
            .and_then(|old| endpoint_identity(old, local).ok())
            .as_ref()
            != Some(&canonical)
    {
        return Ok(Some(bs_providers::http::chat_endpoint(
            value, local, protocol,
        )?));
    }
    Ok(Some(canonical))
}

pub(crate) fn endpoint_identity(raw: &str, local: bool) -> Result<String, CoreError> {
    let mut validated = validate_endpoint_url(raw, local)?;
    // Keep empty trailing path segments distinct in the credential binding.
    if !validated.ends_with("//") {
        validated.pop();
    }
    Ok(validated)
}

fn canonical_endpoint(asset: &ModelAsset) -> Option<String> {
    endpoint_identity(
        asset.endpoint.as_deref()?,
        asset.source == ModelSource::LocalExternal,
    )
    .ok()
}
