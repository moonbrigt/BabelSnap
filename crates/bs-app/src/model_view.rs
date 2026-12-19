use bs_core::{
    ModelAsset, ModelInstallState, ModelKind, ModelPoolCatalog, ModelSource, ProviderRegistry,
};
use slint::{ModelRc, SharedString};

use crate::{
    EditorMode, EditorState, PresetGroup, PresetItem, ProviderChoice,
    controller::AppSnapshot,
    labels,
    view_model::{list, tr},
};

struct Preset {
    zh: &'static str,
    en: &'static str,
    provider: &'static str,
    endpoint: &'static str,
    models: &'static [&'static str],
}

impl Preset {
    fn item(&self, english: bool) -> PresetItem {
        PresetItem {
            label: tr(english, self.zh, self.en).into(),
            provider: self.provider.into(),
            endpoint: self.endpoint.into(),
            remote: self.models.first().copied().unwrap_or_default().into(),
            recommendations: list(self.models.iter().copied().map(SharedString::from)),
            ..Default::default()
        }
    }
}

const OPENAI: &str = "https://api.openai.com/v1";
const QWEN: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const GLM: &str = "https://open.bigmodel.cn/api/paas/v4";
const SILICONFLOW: &str = "https://api.siliconflow.cn/v1";
const GEMINI: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub(crate) const OLLAMA: &str = "http://127.0.0.1:11434";
const LM_STUDIO: &str = "http://127.0.0.1:1234";

const fn compatible(
    zh: &'static str,
    en: &'static str,
    endpoint: &'static str,
    models: &'static [&'static str],
) -> Preset {
    Preset {
        zh,
        en,
        provider: "openai-compatible",
        endpoint,
        models,
    }
}

const fn vision(
    zh: &'static str,
    en: &'static str,
    endpoint: &'static str,
    models: &'static [&'static str],
) -> Preset {
    Preset {
        zh,
        en,
        provider: "cloud-vision-ocr",
        endpoint,
        models,
    }
}

const TRANSLATION: &[Preset] = &[
    compatible(
        "OpenAI",
        "OpenAI",
        OPENAI,
        &["gpt-4o-mini", "gpt-4.1-mini", "gpt-4.1", "gpt-4o"],
    ),
    compatible(
        "DeepSeek",
        "DeepSeek",
        "https://api.deepseek.com/v1",
        &["deepseek-flash", "deepseek-v4-pro"],
    ),
    compatible(
        "通义千问",
        "Qwen",
        QWEN,
        &["qwen-plus", "qwen-turbo", "qwen-max"],
    ),
    compatible("智谱 GLM", "Zhipu GLM", GLM, &["glm-4-flash", "glm-4-plus"]),
    compatible(
        "硅基流动",
        "SiliconFlow",
        SILICONFLOW,
        &[
            "Qwen/Qwen2.5-7B-Instruct",
            "deepseek-ai/DeepSeek-V3",
            "THUDM/glm-4-9b-chat",
        ],
    ),
    compatible(
        "OpenRouter",
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        &[
            "openai/gpt-4o-mini",
            "google/gemini-3.8-flash",
            "anthropic/claude-sonnet-5.5",
            "deepseek/deepseek-v4.1-flash",
        ],
    ),
    compatible(
        "Gemini",
        "Gemini",
        GEMINI,
        &["gemini-3.8-flash", "gemini-3.5-flash-lite"],
    ),
    compatible(
        "Kimi",
        "Kimi",
        "https://api.moonshot.cn/v1",
        &["moonshot-v1-8k", "kimi-k2-0711-preview"],
    ),
    Preset {
        zh: "Claude",
        en: "Claude",
        provider: "anthropic",
        endpoint: "https://api.anthropic.com/v1",
        models: &["claude-sonnet-5-5", "claude-haiku-5-5", "claude-opus-5-5"],
    },
    compatible("自定义", "Custom", "", &[]),
];

const VISION: &[Preset] = &[
    vision("通义千问 VL", "Qwen VL", QWEN, &["qwen-vl-plus"]),
    vision("智谱 GLM-4V", "Zhipu GLM-4V", GLM, &["glm-4v-flash"]),
    vision("GPT-4o Vision", "GPT-4o Vision", OPENAI, &["gpt-4o"]),
    vision(
        "GPT-4o-mini Vision",
        "GPT-4o-mini Vision",
        OPENAI,
        &["gpt-4o-mini"],
    ),
    vision(
        "Gemini Vision",
        "Gemini Vision",
        GEMINI,
        &["gemini-3.8-flash"],
    ),
    vision(
        "硅基流动视觉",
        "SiliconFlow Vision",
        SILICONFLOW,
        &["Qwen/Qwen2.5-VL-72B-Instruct"],
    ),
    vision("自定义视觉 OCR", "Custom vision OCR", "", &[]),
];

pub(crate) fn preview(
    editor: &EditorState,
    endpoint: &str,
    remote: &str,
    english: bool,
) -> PresetItem {
    let Some(descriptor) = ProviderRegistry::find(&editor.provider) else {
        return PresetItem::default();
    };
    if descriptor.chat_protocol.is_some() && endpoint.trim().is_empty() {
        return PresetItem::default();
    }
    let previous = (!editor.bound_endpoint.is_empty()).then_some(editor.bound_endpoint.as_str());
    let Ok(Some(saved)) =
        crate::models::normalize_endpoint(endpoint, descriptor, editor.local_only, previous)
    else {
        return PresetItem::default();
    };
    let mut item = TRANSLATION
        .iter()
        .chain(VISION)
        .find(|p| {
            p.provider == descriptor.key
                && p.endpoint == saved
                && (descriptor.kind != ModelKind::Ocr || p.models.contains(&remote))
        })
        .map(|p| p.item(english))
        .unwrap_or_default();
    if let Some(protocol) = descriptor.chat_protocol
        && let Ok(url) = bs_providers::http::chat_request_url(&saved, editor.local_only, protocol)
    {
        item.request_url = url.as_str().into();
    }
    item.retain_secret = editor.saved_secret
        && previous
            .and_then(|old| crate::models::endpoint_identity(old, editor.local_only).ok())
            .is_some_and(|old| old == saved);
    item.endpoint = saved.into();
    item
}

pub(crate) fn default_preset(editor: &EditorState, english: bool) -> Option<PresetItem> {
    TRANSLATION
        .iter()
        .chain(VISION)
        .find(|p| p.provider == editor.provider.as_str() && p.endpoint == editor.endpoint.as_str())
        .map(|preset| preset.item(english))
}

pub(crate) fn provider_choices(kind: ModelKind, english: bool) -> Vec<ProviderChoice> {
    let defaults = ModelPoolCatalog::default_assets();
    ProviderRegistry::all()
        .iter()
        .filter(|provider| ProviderRegistry::allows_custom_instance(kind, provider.key))
        .map(|provider| {
            let label = defaults
                .iter()
                .find(|asset| asset.provider_key == provider.key)
                .map_or(provider.key, |asset| labels::model_name(asset, english));
            ProviderChoice {
                key: provider.key.into(),
                label: label.into(),
            }
        })
        .collect()
}

pub(crate) fn presets(
    kind: ModelKind,
    mode: EditorMode,
    editor: &EditorState,
    local: bool,
    english: bool,
) -> ModelRc<PresetGroup> {
    let presets: Vec<_> = if mode == EditorMode::Discover || (local && editor.uses_remote) {
        [("Ollama", OLLAMA), ("LM Studio", LM_STUDIO)]
            .into_iter()
            .map(|(name, url)| PresetItem {
                label: name.into(),
                provider: editor.provider.clone(),
                endpoint: if mode == EditorMode::Discover {
                    url.into()
                } else {
                    format!("{url}/v1").into()
                },
                ..Default::default()
            })
            .collect()
    } else {
        let templates = if kind == ModelKind::Translation {
            TRANSLATION
        } else {
            VISION
        };
        templates
            .iter()
            .filter(|preset| {
                mode == EditorMode::Create
                    || (editor.uses_remote
                        && (kind == ModelKind::Ocr
                            || (editor.id == "openai-compatible" && !editor.saved_secret))
                        && preset.provider == editor.provider.as_str()
                        && !preset.endpoint.is_empty())
            })
            .map(|preset| preset.item(english))
            .collect()
    };
    let columns = if kind == ModelKind::Translation { 5 } else { 3 };
    list(presets.chunks(columns).map(|items| PresetGroup {
        items: list(items.to_vec()),
    }))
}

pub(crate) fn editor(
    provider: &str,
    asset: Option<&ModelAsset>,
    has_secret: bool,
    english: bool,
) -> EditorState {
    let Some(descriptor) = ProviderRegistry::find(provider) else {
        return EditorState::default();
    };
    let label = |index: usize| {
        descriptor
            .credential_fields
            .get(index)
            .map_or("", |field| tr(english, field.label_zh, field.label_en))
    };
    let installed = asset.is_some_and(|asset| {
        matches!(
            asset.install_state,
            ModelInstallState::Ready | ModelInstallState::Imported
        )
    });
    let provider_label = ModelPoolCatalog::default_assets()
        .into_iter()
        .find(|a| a.provider_key == provider)
        .map(|a| SharedString::from(labels::model_name(&a, english)))
        .unwrap_or_else(|| provider.into());
    let bound = asset
        .and_then(|a| a.endpoint.as_deref())
        .unwrap_or_default();
    let endpoint = asset
        .and_then(|a| a.endpoint.as_deref())
        .or(descriptor.default_endpoint)
        .unwrap_or_default();
    EditorState {
        local_only: asset.is_some_and(|a| a.source == ModelSource::LocalExternal),
        provider_label,
        offer_image: descriptor.kind == ModelKind::Translation
            && descriptor.uses_remote_model_name
            && asset.is_none_or(|a| !a.is_built_in),
        image_known: asset.is_none_or(|a| a.image_input.is_some()),
        image_input: asset.is_some_and(|a| a.image_input == Some(true)),
        id: asset.map_or("", |asset| &asset.id).into(),
        provider: provider.into(),
        name: asset
            .map_or("", |asset| labels::model_name(asset, english))
            .into(),
        bound_endpoint: bound.into(),
        endpoint: match descriptor.chat_protocol {
            Some(protocol) => bs_providers::http::chat_editor_url(endpoint, protocol).into(),
            None => endpoint.into(),
        },
        default_endpoint: descriptor.default_endpoint.unwrap_or_default().into(),
        remote: asset
            .and_then(|asset| asset.remote_model_name.as_deref())
            .unwrap_or_default()
            .into(),
        field1_label: label(0).into(),
        field2_label: label(1).into(),
        region_placeholder: tr(
            english,
            descriptor.region_placeholder_zh.unwrap_or_default(),
            descriptor.region_placeholder_en.unwrap_or_default(),
        )
        .into(),
        saved_secret: has_secret,
        show_endpoint: descriptor.requires_endpoint,
        chat: descriptor.chat_protocol.is_some(),
        uses_remote: descriptor.uses_remote_model_name,
        can_fetch: descriptor.supports_remote_model_fetch,
        supports_region: descriptor.supports_region,
        can_test: asset.is_some(),
        editable_name: asset.is_none_or(|asset| !asset.is_built_in),
        installing: asset.is_some_and(|asset| asset.source == ModelSource::LocalManaged),
        installed,
        local_file: asset
            .and_then(|asset| asset.local_file_path.as_ref())
            .map_or_else(SharedString::default, |path| {
                path.to_string_lossy().as_ref().into()
            }),
        mirror: asset
            .and_then(|asset| asset.download.as_ref())
            .is_some_and(|source| source.mirror_url.is_some()),
        ..EditorState::default()
    }
}

pub(crate) fn asset_editor(
    snapshot: &AppSnapshot,
    asset: &ModelAsset,
    english: bool,
) -> EditorState {
    let mut state = editor(
        &asset.provider_key,
        Some(asset),
        snapshot.configured.contains(&asset.id),
        english,
    );
    if let Some(pair) = asset.vision_package() {
        state.vision_files =
            list([pair.model, pair.projector].map(|file| SharedString::from(file.name)));
        state.has_download = snapshot.model_files.vision_downloads.contains(&asset.id);
        state.installed = snapshot.model_ready(asset);
        state.package = true;
    }
    if asset.has_rapid_package() {
        state.package = true;
        state.missing_files = list(
            snapshot.model_files.rapid_missing[&asset.id]
                .iter()
                .map(|name| SharedString::from(*name)),
        );
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn translation_presets_resolve_to_their_default_and_recommended_models() {
        assert_eq!(TRANSLATION.len(), 10);
        for english in [false, true] {
            for preset in TRANSLATION {
                let item = preset.item(english);
                assert!(ProviderRegistry::allows_custom_instance(
                    ModelKind::Translation,
                    preset.provider
                ));
                assert!(!item.label.is_empty());
                if preset.endpoint.is_empty() {
                    assert_eq!(preset.provider, "openai-compatible");
                    assert!(item.remote.is_empty() && preset.models.is_empty());
                    continue;
                }
                assert!(preset.endpoint.starts_with("https://"));
                assert!((2..=4).contains(&preset.models.len()));
                assert!(preset.models.iter().all(|model| !model.trim().is_empty()));
                let state = editor(preset.provider, None, false, english);
                let matched = preview(&state, preset.endpoint, &item.remote, english);
                assert_eq!(matched.label, item.label);
                assert_eq!(matched.remote, preset.models[0]);
                assert!(
                    matched
                        .recommendations
                        .iter()
                        .map(|s| s.to_string())
                        .eq(preset.models.iter().copied())
                );
                assert_eq!(
                    preview(&state, &matched.request_url, &item.remote, english).request_url,
                    matched.request_url
                );
            }
        }
        let mut state = editor("openai-compatible", None, false, false);
        let deepseek = preview(&state, "https://api.deepseek.com/", "", false);
        assert_eq!(deepseek.remote, "deepseek-flash");
        assert_eq!(
            deepseek.request_url,
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert!(
            preview(&state, "https://api.deepseek.com/v1?key=x", "", false)
                .request_url
                .is_empty()
        );
        state.local_only = true;
        assert!(
            preview(&state, "https://api.deepseek.com", "", false)
                .request_url
                .is_empty()
        );
        for (vendor, ids) in [
            ("DeepSeek", &["deepseek-flash", "deepseek-v4-pro"][..]),
            (
                "Claude",
                &["claude-sonnet-5-5", "claude-haiku-5-5", "claude-opus-5-5"],
            ),
            ("Gemini", &["gemini-3.8-flash", "gemini-3.5-flash-lite"]),
            (
                "OpenRouter",
                &[
                    "openai/gpt-4o-mini",
                    "google/gemini-3.8-flash",
                    "anthropic/claude-sonnet-5.5",
                    "deepseek/deepseek-v4.1-flash",
                ],
            ),
        ] {
            assert_eq!(
                TRANSLATION.iter().find(|p| p.en == vendor).unwrap().models,
                ids
            );
        }
    }

    #[test]
    fn vision_presets_match_the_remote_model_as_well_as_the_endpoint() {
        let state = editor("cloud-vision-ocr", None, false, true);
        for (base, model, label) in [
            (QWEN, "qwen-vl-plus", "Qwen VL"),
            (OPENAI, "gpt-4o", "GPT-4o Vision"),
            (OPENAI, "gpt-4o-mini", "GPT-4o-mini Vision"),
            (GEMINI, "gemini-3.8-flash", "Gemini Vision"),
        ] {
            let matched = preview(&state, &format!("{base}/chat/completions"), model, true);
            assert_eq!(matched.label, label);
            assert_eq!(matched.remote, model);
        }
        assert!(
            preview(&state, OPENAI, "private-model", true)
                .label
                .is_empty()
        );
    }

    #[test]
    fn preview_uses_bound_paths_and_non_chat_defaults_without_inventing_requests() {
        let pool = bs_core::ModelPoolState::default();
        let deepl = editor("deepl", Some(pool.asset("deepl").unwrap()), true, false);
        for raw in ["", "https://api-free.deepl.com/"] {
            let item = preview(&deepl, raw, "", false);
            assert!(item.request_url.is_empty() && item.retain_secret);
        }
        assert!(!preview(&deepl, "https://api.deepl.com", "", false).retain_secret);
        assert!(
            preview(&EditorState::default(), OPENAI, "", false)
                .request_url
                .is_empty()
        );
        let mut legacy = editor(
            "anthropic",
            Some(pool.asset("anthropic").unwrap()),
            true,
            false,
        );
        legacy.endpoint = "https://relay.example/tenant/messages".into();
        legacy.bound_endpoint = legacy.endpoint.clone();
        let item = preview(&legacy, &legacy.endpoint, "model", false);
        assert_eq!(
            item.request_url,
            "https://relay.example/tenant/messages/messages"
        );
        assert!(item.retain_secret);
        assert!(!preview(&legacy, "https://relay.example/tenant", "model", false).retain_secret);
    }
}
