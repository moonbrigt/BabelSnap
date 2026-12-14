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
    model: &'static str,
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
    model: &'static str,
) -> Preset {
    Preset {
        zh,
        en,
        provider: "openai-compatible",
        endpoint,
        model,
    }
}

const fn vision(
    zh: &'static str,
    en: &'static str,
    endpoint: &'static str,
    model: &'static str,
) -> Preset {
    Preset {
        zh,
        en,
        provider: "cloud-vision-ocr",
        endpoint,
        model,
    }
}

const TRANSLATION: &[Preset] = &[
    compatible("OpenAI", "OpenAI", OPENAI, "gpt-4o-mini"),
    compatible(
        "DeepSeek",
        "DeepSeek",
        "https://api.deepseek.com/v1",
        "deepseek-v4-flash",
    ),
    compatible("通义千问", "Qwen", QWEN, "qwen-plus"),
    compatible("智谱 GLM", "Zhipu GLM", GLM, "glm-4-flash"),
    compatible("硅基流动", "SiliconFlow", SILICONFLOW, ""),
    compatible(
        "OpenRouter",
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        "",
    ),
    compatible("Google Gemini", "Google Gemini", GEMINI, "gemini-2.5-flash"),
    compatible(
        "Kimi (Moonshot)",
        "Kimi (Moonshot)",
        "https://api.moonshot.cn/v1",
        "kimi-k2.5",
    ),
    Preset {
        zh: "Anthropic Claude",
        en: "Anthropic Claude",
        provider: "anthropic",
        endpoint: "https://api.anthropic.com/v1",
        model: "claude-sonnet-4-5",
    },
    compatible("自定义 OpenAI 兼容", "Custom OpenAI-compatible", "", ""),
];

const VISION: &[Preset] = &[
    vision("通义千问 VL", "Qwen VL", QWEN, "qwen-vl-plus"),
    vision("智谱 GLM-4V", "Zhipu GLM-4V", GLM, "glm-4v-flash"),
    vision("GPT-4o Vision", "GPT-4o Vision", OPENAI, "gpt-4o"),
    vision(
        "GPT-4o-mini Vision",
        "GPT-4o-mini Vision",
        OPENAI,
        "gpt-4o-mini",
    ),
    vision("Gemini Vision", "Gemini Vision", GEMINI, "gemini-2.5-flash"),
    vision(
        "硅基流动视觉",
        "SiliconFlow Vision",
        SILICONFLOW,
        "Qwen/Qwen2.5-VL-72B-Instruct",
    ),
    vision("自定义视觉 OCR", "Custom vision OCR", "", ""),
];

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
                remote: SharedString::default(),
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
                        && preset.provider == editor.provider.as_str()
                        && !preset.endpoint.is_empty())
            })
            .map(|preset| PresetItem {
                label: tr(english, preset.zh, preset.en).into(),
                provider: preset.provider.into(),
                endpoint: preset.endpoint.into(),
                remote: preset.model.into(),
            })
            .collect()
    };
    list(presets.chunks(3).map(|items| PresetGroup {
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
    EditorState {
        offer_image: descriptor.kind == ModelKind::Translation
            && descriptor.supports_custom_instance
            && asset.is_none_or(|a| !a.is_built_in),
        image_known: asset.is_none_or(|a| a.image_input.is_some()),
        image_input: asset.is_some_and(|a| a.image_input == Some(true)),
        id: asset.map_or("", |asset| &asset.id).into(),
        provider: provider.into(),
        name: asset
            .map_or("", |asset| labels::model_name(asset, english))
            .into(),
        endpoint: asset
            .and_then(|asset| asset.endpoint.as_deref())
            .or(descriptor.default_endpoint)
            .unwrap_or_default()
            .into(),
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
