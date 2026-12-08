use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::Instant,
};

use bs_core::{
    CoreError, ModelAsset, ModelKind, ModelSource, ModuleId, ProviderDescriptor, ProviderRegistry,
    contains_secret, split_for_translation, validate_endpoint_url,
};
use bs_storage::{JsonSettingsStore, SecretStore};

use crate::{
    LocalLlamaRuntime, ProviderError, TranslationHttpClient,
    adapters::{self, Context, TranslationAdapter},
};

use bs_platform::diagnostics::{ErrorCode, Operation, OperationKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationRequest {
    pub text: String,
    pub source_language: String,
    pub target_language: String,
    pub model_id: Option<String>,
    pub module_id: Option<ModuleId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationResult {
    pub translated_text: String,
    pub detected_source_language: String,
    pub target_language: String,
    pub model_id: String,
    pub model_name: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub sample_output: Option<String>,
    pub error_message: Option<String>,
}

pub struct TranslationRouter {
    store: Arc<JsonSettingsStore>,
    secrets: Arc<SecretStore>,
    http: Arc<TranslationHttpClient>,
    runtime: Arc<LocalLlamaRuntime>,
    adapters: HashMap<&'static str, Arc<dyn TranslationAdapter>>,
}

impl TranslationRouter {
    pub fn new(
        store: Arc<JsonSettingsStore>,
        secrets: Arc<SecretStore>,
        http: Arc<TranslationHttpClient>,
        runtime: Arc<LocalLlamaRuntime>,
    ) -> Self {
        let adapters = adapters::register(runtime.clone());
        Self {
            store,
            secrets,
            http,
            runtime,
            adapters,
        }
    }

    pub fn registered_providers(&self) -> BTreeSet<&'static str> {
        self.adapters.keys().copied().collect()
    }

    pub fn local_runtime(&self) -> &LocalLlamaRuntime {
        &self.runtime
    }

    pub async fn translate(
        &self,
        request: &TranslationRequest,
    ) -> Result<TranslationResult, ProviderError> {
        self.translate_inner(request, false).await
    }

    pub async fn test_connection(&self, model_id: &str) -> ModelTestResult {
        let started = Instant::now();
        let request = TranslationRequest {
            text: "Hello".into(),
            source_language: "auto".into(),
            target_language: "zh-Hans".into(),
            model_id: Some(model_id.into()),
            module_id: None,
        };
        let result = self.translate_inner(&request, true).await;
        let (sample_output, error_message) = match result {
            Ok(result) => (Some(result.translated_text), None),
            Err(error) => (None, Some(error.to_string())),
        };
        ModelTestResult {
            ok: error_message.is_none(),
            latency_ms: elapsed_ms(started),
            sample_output,
            error_message,
        }
    }

    async fn translate_inner(
        &self,
        request: &TranslationRequest,
        probe: bool,
    ) -> Result<TranslationResult, ProviderError> {
        let started = Instant::now();
        let mut diagnostics = Operation::start(
            OperationKind::Translate,
            request
                .module_id
                .or((!probe).then_some(ModuleId::IoTranslate)),
            started,
        );
        let result = self
            .translate_request(request, probe, started, &mut diagnostics)
            .await;
        if let Some(diagnostics) = diagnostics {
            diagnostics.finish(
                result
                    .as_ref()
                    .err()
                    .map_or(ErrorCode::Ok, ProviderError::diagnostic_code),
            );
        }
        result
    }

    async fn translate_request(
        &self,
        request: &TranslationRequest,
        probe: bool,
        started: Instant,
        diagnostics: &mut Option<Operation>,
    ) -> Result<TranslationResult, ProviderError> {
        if request.text.trim().is_empty() {
            return Err(ProviderError::Validation("请输入要翻译的内容".into()));
        }
        let module = request.module_id.unwrap_or(ModuleId::IoTranslate);
        let store = self.store.clone();
        let secrets = self.secrets.clone();
        let model_id = request.model_id.clone();
        let (model, secrets) = tokio::task::spawn_blocking(move || {
            secrets.resolve_with(|| {
                let pool = if probe {
                    store.pool()?
                } else {
                    store.pool_for_translation(module)?
                };
                let id = match &model_id {
                    Some(id) => id,
                    None => {
                        &pool
                            .bindings()
                            .get(&module)
                            .ok_or(CoreError::InvalidBinding)?
                            .translation_model_id
                    }
                };
                Ok(pool.asset(id)?.clone())
            })
        })
        .await
        .map_err(|_| ProviderError::Upstream(502, "无法读取服务配置，请稍后重试".into()))??;
        if let Some(diagnostics) = diagnostics {
            diagnostics.model(&model);
        }
        let descriptor = ProviderRegistry::get(&model.provider_key)?;
        let adapter = self
            .adapters
            .get(descriptor.key)
            .ok_or(CoreError::UnknownProvider)?;
        validate_model(&model, descriptor, &secrets)?;
        let chunks = split_for_translation(
            &request.text,
            descriptor.chunk_limit,
            descriptor.chunk_budget,
        )?;
        if let Some(diagnostics) = diagnostics {
            diagnostics.count(chunks.len());
        }
        let chunked = chunks.len() > 1;
        let mut output = String::new();
        let mut source = None;
        let mut add_sentence_space = false;
        let mut previous_forced = false;
        let mut previous_translated = false;
        let target_prefix = request
            .target_language
            .split('-')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let space_delimited = !matches!(
            target_prefix.as_str(),
            "zh" | "ja" | "th" | "lo" | "km" | "my"
        );
        for chunk in chunks {
            let trimmed = chunk.text.trim();
            if trimmed.is_empty() {
                output.push_str(&chunk.text);
                add_sentence_space = false;
                previous_forced = false;
                previous_translated = false;
                continue;
            }
            let text = if chunked {
                trimmed
            } else {
                chunk.text.as_str()
            };
            let context = Context {
                http: &self.http,
                model: &model,
                descriptor,
                secrets: &secrets,
                request,
                text,
            };
            let segment = adapter.translate(&context).await?;
            let translated = if chunked {
                segment.text.trim()
            } else {
                &segment.text
            };
            if translated.trim().is_empty()
                || contains_secret(&secrets, &segment.text, segment.source.as_deref())
            {
                return Err(ProviderError::invalid_output());
            }
            if chunked {
                // Keep forced splits in an echoed token contiguous.
                let add_forced_space =
                    previous_forced && (previous_translated || translated != text);
                if space_delimited
                    && (add_sentence_space || add_forced_space)
                    && !chunk.text.starts_with(char::is_whitespace)
                    && !output.ends_with(char::is_whitespace)
                {
                    output.push(' ');
                }
                let leading = chunk.text.len() - chunk.text.trim_start().len();
                output.push_str(&chunk.text[..leading]);
            }
            output.push_str(translated);
            if chunked {
                output.push_str(&chunk.text[chunk.text.trim_end().len()..]);
            }
            add_sentence_space = chunked && chunk.text.ends_with(['。', '！', '？', '；']);
            previous_forced = chunk.forced;
            previous_translated = translated != text;
            source = source.or(segment.source);
        }
        if contains_secret(&secrets, &output, source.as_deref()) {
            return Err(ProviderError::invalid_output());
        }
        Ok(TranslationResult {
            translated_text: output,
            detected_source_language: source.unwrap_or_else(|| request.source_language.clone()),
            target_language: request.target_language.clone(),
            model_id: model.id,
            model_name: model.name,
            latency_ms: elapsed_ms(started),
        })
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

fn validate_model(
    model: &ModelAsset,
    descriptor: &ProviderDescriptor,
    secrets: &std::collections::BTreeMap<String, String>,
) -> Result<(), ProviderError> {
    if model.kind != ModelKind::Translation || descriptor.kind != ModelKind::Translation {
        return Err(CoreError::UnknownProvider.into());
    }
    if descriptor.requires_endpoint {
        validate_endpoint_url(
            model.endpoint.as_deref().unwrap_or_default(),
            model.source == ModelSource::LocalExternal,
        )?;
    }
    if descriptor.uses_remote_model_name
        && model
            .remote_model_name
            .as_deref()
            .is_none_or(|name| name.trim().is_empty())
    {
        return Err(ProviderError::Validation("请填写模型名称".into()));
    }
    if descriptor.supports_region
        && model
            .remote_model_name
            .as_deref()
            .is_some_and(|region| region.chars().any(char::is_control))
    {
        return Err(ProviderError::Validation("服务区域无效".into()));
    }
    if ProviderRegistry::required_keys(model).iter().any(|key| {
        secrets
            .get(*key)
            .is_none_or(|value| value.trim().is_empty())
    }) {
        return Err(ProviderError::Validation("请填写完整的服务凭据".into()));
    }
    Ok(())
}
