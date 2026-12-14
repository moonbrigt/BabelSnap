mod cloud;
mod free;
mod standard;

pub(crate) use standard::{anthropic_headers, bearer, image_chat};

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use bs_core::{ModelAsset, ModelSource, ProviderDescriptor};
use reqwest::{Method, RequestBuilder, Url};
use serde_json::Value;

use crate::{
    LocalLlamaRuntime, ProviderError, TranslationHttpClient, TranslationRequest,
    discovery::remote_base,
    http::{base_url, join_url},
};

pub(crate) struct Segment {
    pub text: String,
    pub source: Option<String>,
}

impl Segment {
    fn new(text: impl Into<String>, source: Option<&str>) -> Self {
        Self {
            text: text.into(),
            source: source.map(str::to_owned),
        }
    }

    fn read(row: &Value, field: &str, source: Option<&str>) -> Result<Self, ProviderError> {
        Ok(Self::new(required_text(&row[field])?, source))
    }
}

pub(crate) struct Context<'a> {
    pub http: &'a TranslationHttpClient,
    pub model: &'a ModelAsset,
    pub descriptor: &'static ProviderDescriptor,
    pub secrets: &'a BTreeMap<String, String>,
    pub request: &'a TranslationRequest,
    pub text: &'a str,
    pub image_label: bool,
}

impl Context<'_> {
    fn key(&self, name: &str) -> Result<&str, ProviderError> {
        self.optional_key(name)
            .ok_or_else(|| ProviderError::Validation("请填写完整的服务凭据".into()))
    }

    fn optional_key(&self, name: &str) -> Option<&str> {
        self.secrets
            .get(name)
            .map(String::as_str)
            .filter(|key| !key.trim().is_empty())
    }

    fn url(&self, path: &str) -> Result<Url, ProviderError> {
        let endpoint = self.model.endpoint.as_deref().unwrap_or_default();
        let local = self.model.source == ModelSource::LocalExternal;
        let root = if self.descriptor.uses_remote_model_name {
            remote_base(endpoint, local)?
        } else {
            base_url(endpoint, local)?
        };
        join_url(&root, path)
    }

    fn post(&self, path: &str, data: Value) -> Result<RequestBuilder, ProviderError> {
        Ok(self.http.request(Method::POST, self.url(path)?).json(&data))
    }

    fn form(&self, path: &str, data: &[(&str, &str)]) -> Result<RequestBuilder, ProviderError> {
        Ok(self.http.request(Method::POST, self.url(path)?).form(data))
    }

    fn source(&self) -> String {
        self.descriptor.wire_language(&self.request.source_language)
    }

    fn target(&self) -> String {
        self.descriptor.wire_language(&self.request.target_language)
    }
}

#[async_trait::async_trait]
pub(crate) trait TranslationAdapter: Send + Sync {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError>;
}

pub(crate) fn register(
    runtime: Arc<LocalLlamaRuntime>,
) -> HashMap<&'static str, Arc<dyn TranslationAdapter>> {
    use cloud::*;
    use free::*;
    use standard::*;

    HashMap::from([
        (
            "volcengine-free",
            Arc::new(VolcengineFree) as Arc<dyn TranslationAdapter>,
        ),
        ("youdao-free", Arc::new(YoudaoFree) as _),
        ("mymemory-free", Arc::new(MyMemoryFree) as _),
        ("bing-free", Arc::new(BingFree::default()) as _),
        ("yandex-free", Arc::new(YandexFree) as _),
        ("google-free", Arc::new(GoogleFree) as _),
        ("deeplx", Arc::new(DeepLx) as _),
        ("libretranslate", Arc::new(LibreTranslate) as _),
        ("mtranserver", Arc::new(MTranServer) as _),
        ("openai-compatible", Arc::new(OpenAi) as _),
        ("anthropic", Arc::new(Anthropic) as _),
        ("deepl", Arc::new(DeepL) as _),
        ("aliyun", Arc::new(Aliyun) as _),
        ("baidu", Arc::new(Baidu) as _),
        ("volcengine", Arc::new(Volcengine) as _),
        ("youdao", Arc::new(Youdao) as _),
        ("tencent-tmt", Arc::new(Tencent) as _),
        ("niutrans", Arc::new(NiuTrans) as _),
        ("azure-translator", Arc::new(Azure) as _),
        ("local-gguf", Arc::new(LocalLlama(runtime)) as _),
    ])
}

fn required_text(value: &Value) -> Result<&str, ProviderError> {
    value.as_str().ok_or_else(ProviderError::malformed)
}

fn array(value: &Value) -> Result<&[Value], ProviderError> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(ProviderError::malformed)
}

fn code(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

fn known_failure(provider: &str, code: Option<&str>) -> Option<ProviderError> {
    Some(match code? {
        "Unauthorized"
        | "InvalidAccessKeyId"
        | "SignatureDoesNotMatch"
        | "InvalidSignature"
        | "AccessDenied"
        | "Forbidden"
        | "invalid_api_key" => {
            ProviderError::Unauthorized(format!("{provider} 认证失败，请检查凭据和服务权限"))
        }
        "Throttling" | "TooManyRequests" | "rate_limit_exceeded" => {
            ProviderError::RateLimited(format!("{provider} 请求过于频繁，请稍后重试"))
        }
        "insufficient_quota" => {
            ProviderError::RateLimited(format!("{provider} 额度不足，请检查账户余额或用量限制"))
        }
        _ => return None,
    })
}

fn vendor_failure(provider: &str, code: Option<&str>) -> ProviderError {
    known_failure(provider, code).unwrap_or_else(|| {
        ProviderError::Upstream(
            502,
            format!("{provider} 无法完成翻译，请检查服务配置或稍后重试"),
        )
    })
}

async fn checked_json(
    c: &Context<'_>,
    request: RequestBuilder,
    failure: fn(&Value) -> Option<ProviderError>,
) -> Result<Value, ProviderError> {
    let response = c
        .http
        .send_json_with_failure_reader(request, failure)
        .await?;
    match failure(&response) {
        Some(error) => Err(error),
        None => Ok(response),
    }
}
