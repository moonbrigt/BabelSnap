use crate::{CoreError, ModelAsset, ModelKind, ModelSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkBudgetKind {
    Characters,
    Utf8Bytes,
    GoogleEncodedQuery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCredentialField {
    pub key: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub optional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub key: &'static str,
    pub kind: ModelKind,
    pub configurable: bool,
    pub requires_endpoint: bool,
    pub uses_remote_model_name: bool,
    pub supports_remote_model_fetch: bool,
    pub supports_region: bool,
    pub region_placeholder_zh: Option<&'static str>,
    pub region_placeholder_en: Option<&'static str>,
    pub supports_custom_instance: bool,
    pub credential_fields: &'static [ProviderCredentialField],
    pub chunk_limit: usize,
    pub chunk_budget: ChunkBudgetKind,
    pub default_endpoint: Option<&'static str>,
}

const fn field(
    key: &'static str,
    label_zh: &'static str,
    label_en: &'static str,
) -> ProviderCredentialField {
    ProviderCredentialField {
        key,
        label_zh,
        label_en,
        optional: false,
    }
}

const API_KEY: ProviderCredentialField = field("apiKey", "API Key", "API Key");
const OPTIONAL_KEY: ProviderCredentialField = ProviderCredentialField {
    optional: true,
    ..API_KEY
};
const ACCESS_PAIR: &[ProviderCredentialField] = &[
    field("appId", "Access Key ID", "Access Key ID"),
    field("apiSecret", "Secret Access Key", "Secret Access Key"),
];
const TENCENT_PAIR: &[ProviderCredentialField] = &[
    field("appId", "SecretId", "SecretId"),
    field("apiSecret", "SecretKey", "SecretKey"),
];
const YOUDAO_PAIR: &[ProviderCredentialField] = &[
    field("appId", "应用 ID", "App ID"),
    field("apiSecret", "应用密钥", "App Secret"),
];

const fn fixed(key: &'static str, kind: ModelKind, chunk_limit: usize) -> ProviderDescriptor {
    ProviderDescriptor {
        key,
        kind,
        chunk_limit,
        configurable: false,
        requires_endpoint: false,
        uses_remote_model_name: false,
        supports_remote_model_fetch: false,
        supports_region: false,
        region_placeholder_zh: None,
        region_placeholder_en: None,
        supports_custom_instance: false,
        credential_fields: &[],
        chunk_budget: ChunkBudgetKind::Characters,
        default_endpoint: None,
    }
}

const fn configurable(
    key: &'static str,
    kind: ModelKind,
    credential_fields: &'static [ProviderCredentialField],
) -> ProviderDescriptor {
    ProviderDescriptor {
        configurable: true,
        requires_endpoint: true,
        credential_fields,
        ..fixed(key, kind, 4500)
    }
}

impl ProviderDescriptor {
    /// Map a language code to the provider protocol.
    pub fn wire_language(&self, language: &str) -> String {
        let key = self.key;
        let lowered =
            matches!(key, "google-free" | "bing-free").then(|| language.to_ascii_lowercase());
        let language = lowered.as_deref().unwrap_or(language);
        match (key, language) {
            ("baidu", "ja") => "jp",
            ("baidu", "ko") => "kor",
            ("baidu", "fr") => "fra",
            ("baidu", "es") => "spa",
            ("aliyun" | "baidu" | "libretranslate" | "volcengine", "zh-Hans") => "zh",
            ("baidu", "zh-Hant") => "cht",
            ("youdao", "zh-Hant") => "zh-CHT",
            ("youdao", "zh-Hans") => "zh-CHS",
            ("aliyun", "zh-Hant") => "zh-tw",
            ("deeplx", "zh-Hans" | "zh-Hant") => "ZH",
            ("google-free", "zh-hans") => "zh-CN",
            ("google-free", "zh-hant") => "zh-TW",
            ("bing-free", "" | "auto") => "auto-detect",
            ("bing-free", "zh-cn") => "zh-Hans",
            ("bing-free", "zh-tw") => "zh-Hant",
            ("volcengine-free", "" | "auto") => "detect",
            ("volcengine-free", "zh-Hans" | "zh-CN") => "zh",
            ("volcengine-free", "zh-Hant" | "zh-TW") => "zh-Hant",
            ("mymemory-free", "" | "auto") => "autodetect",
            ("mymemory-free", "zh-Hans" | "zh" | "zh-CN") => "zh-CN",
            ("mymemory-free", "zh-Hant" | "zh-TW") => "zh-TW",
            ("yandex-free" | "tencent-tmt" | "niutrans", "zh-Hans" | "zh-CN") => "zh",
            ("yandex-free", "zh-Hant" | "zh-TW" | "yue") => "zh",
            ("tencent-tmt", "zh-Hant") => "zh-TW",
            ("niutrans", "zh-Hant" | "zh-TW") => "cht",
            ("azure-translator" | "mtranserver", "zh" | "zh-CN") => "zh-Hans",
            ("azure-translator" | "mtranserver", "zh-TW") => "zh-Hant",
            ("deeplx" | "deepl", _) => return language.to_uppercase(),
            _ => language,
        }
        .into()
    }

    const fn with_region(self, zh: &'static str, en: &'static str) -> Self {
        Self {
            supports_region: true,
            region_placeholder_zh: Some(zh),
            region_placeholder_en: Some(en),
            ..self
        }
    }
}

const fn remote_model(
    key: &'static str,
    kind: ModelKind,
    endpoint: &'static str,
) -> ProviderDescriptor {
    ProviderDescriptor {
        uses_remote_model_name: true,
        supports_remote_model_fetch: true,
        supports_custom_instance: true,
        default_endpoint: Some(endpoint),
        ..configurable(key, kind, &[API_KEY])
    }
}

use ModelKind::{Ocr, Translation};
const OPENAI_ENDPOINT: &str = "https://api.openai.com/v1";

const PROVIDERS: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        chunk_budget: ChunkBudgetKind::GoogleEncodedQuery,
        ..fixed("google-free", Translation, 1500)
    },
    fixed("bing-free", Translation, 900),
    fixed("volcengine-free", Translation, 1500),
    fixed("youdao-free", Translation, 1000),
    fixed("yandex-free", Translation, 1800),
    ProviderDescriptor {
        chunk_budget: ChunkBudgetKind::Utf8Bytes,
        ..fixed("mymemory-free", Translation, 450)
    },
    configurable("deeplx", Translation, &[OPTIONAL_KEY]),
    configurable("libretranslate", Translation, &[OPTIONAL_KEY]),
    ProviderDescriptor {
        chunk_limit: 4000,
        default_endpoint: Some("http://127.0.0.1:8989"),
        ..configurable("mtranserver", Translation, &[OPTIONAL_KEY])
    },
    fixed("local-gguf", Translation, 1800),
    remote_model("openai-compatible", Translation, OPENAI_ENDPOINT),
    remote_model("anthropic", Translation, "https://api.anthropic.com/v1"),
    configurable("deepl", Translation, &[API_KEY]),
    configurable("aliyun", Translation, ACCESS_PAIR),
    ProviderDescriptor {
        chunk_limit: 6000,
        chunk_budget: ChunkBudgetKind::Utf8Bytes,
        ..configurable(
            "baidu",
            Translation,
            &[
                field("appId", "App ID", "App ID"),
                field("apiSecret", "密钥", "Secret"),
            ],
        )
    },
    configurable("volcengine", Translation, ACCESS_PAIR),
    configurable("youdao", Translation, YOUDAO_PAIR),
    ProviderDescriptor {
        chunk_limit: 2000,
        chunk_budget: ChunkBudgetKind::Utf8Bytes,
        ..configurable("tencent-tmt", Translation, TENCENT_PAIR)
            .with_region("ap-beijing", "ap-beijing")
    },
    ProviderDescriptor {
        chunk_limit: 4000,
        ..configurable("niutrans", Translation, &[API_KEY])
    },
    configurable("azure-translator", Translation, &[API_KEY]).with_region(
        "如 eastasia，全局资源可留空",
        "e.g. eastasia, blank for global resources",
    ),
    fixed(crate::catalog::RAPID_DEFAULT, Ocr, 4500),
    fixed(crate::catalog::RAPID_V6_MEDIUM, Ocr, 4500),
    fixed(crate::catalog::RAPID_V5_SERVER, Ocr, 4500),
    fixed("rapidocr-multilang", Ocr, 4500),
    fixed("windows-native-ocr", Ocr, 4500),
    remote_model("cloud-vision-ocr", Ocr, OPENAI_ENDPOINT),
    configurable(
        "baidu-ocr",
        Ocr,
        &[
            field("appId", "API Key", "API Key"),
            field("apiSecret", "Secret Key", "Secret Key"),
        ],
    ),
    configurable("tencent-ocr", Ocr, TENCENT_PAIR).with_region("ap-beijing", "ap-beijing"),
    configurable("aliyun-ocr", Ocr, ACCESS_PAIR),
    configurable("youdao-ocr", Ocr, YOUDAO_PAIR),
    configurable("google-vision-ocr", Ocr, &[API_KEY]),
    configurable("ocr-space", Ocr, &[API_KEY]),
];

pub struct ProviderRegistry;

impl ProviderRegistry {
    pub fn all() -> &'static [ProviderDescriptor] {
        PROVIDERS
    }

    pub fn find(key: &str) -> Option<&'static ProviderDescriptor> {
        Self::all().iter().find(|descriptor| descriptor.key == key)
    }

    pub fn get(key: &str) -> Result<&'static ProviderDescriptor, CoreError> {
        Self::find(key).ok_or(CoreError::UnknownProvider)
    }

    pub fn is_configurable(asset: &ModelAsset) -> bool {
        asset.source != ModelSource::LocalManaged
            && Self::find(&asset.provider_key).is_none_or(|descriptor| descriptor.configurable)
    }

    pub fn required_keys(asset: &ModelAsset) -> Vec<&'static str> {
        let Some(descriptor) = Self::find(&asset.provider_key) else {
            return if asset.requires_api_key {
                vec![API_KEY.key]
            } else {
                Vec::new()
            };
        };
        if asset.source == ModelSource::LocalExternal && !asset.requires_api_key {
            return Vec::new();
        }
        descriptor
            .credential_fields
            .iter()
            .filter(|field| !field.optional)
            .map(|field| field.key)
            .collect()
    }

    pub fn allows_custom_instance(kind: ModelKind, key: &str) -> bool {
        Self::find(key).is_some_and(|descriptor| {
            descriptor.kind == kind && descriptor.supports_custom_instance
        })
    }
}
