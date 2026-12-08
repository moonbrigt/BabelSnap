use std::{sync::Arc, time::Duration};

use reqwest::{Method, RequestBuilder, Url, header};
use serde_json::json;

use super::{
    Context, Segment, TranslationAdapter, array, checked_json, code, known_failure, vendor_failure,
};
use crate::{LocalLlamaRuntime, ProviderError, http::join_url, signing::escape};

pub(super) struct DeepLx;

#[async_trait::async_trait]
impl TranslationAdapter for DeepLx {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let request = c.post(
            "translate",
            json!({"text": c.text, "source_lang": c.source(), "target_lang": c.target()}),
        )?;
        let value = c
            .http
            .send_json(bearer(request, c.optional_key("apiKey")))
            .await?;
        let status = code(&value["code"]);
        if status.as_deref() != Some("200") {
            return Err(status
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|s| (400..=599).contains(s))
                .map_or_else(|| vendor_failure("DeepLX", None), ProviderError::status));
        }
        Segment::read(&value, "data", value["source_lang"].as_str())
    }
}

pub(super) struct LibreTranslate;

#[async_trait::async_trait]
impl TranslationAdapter for LibreTranslate {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let mut data =
            json!({"q": c.text, "source": c.source(), "target": c.target(), "format": "text"});
        if let Some(key) = c.optional_key("apiKey") {
            data["api_key"] = json!(key);
        }
        let value = c.http.send_json(c.post("translate", data)?).await?;
        if !value["error"].is_null() {
            return Err(vendor_failure("LibreTranslate", None));
        }
        Segment::read(
            &value,
            "translatedText",
            value["detectedLanguage"]["language"].as_str(),
        )
    }
}

pub(super) struct MTranServer;

#[async_trait::async_trait]
impl TranslationAdapter for MTranServer {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let request = c.post(
            "translate",
            json!({"from": c.source(), "to": c.target(), "text": c.text}),
        )?;
        let value = c
            .http
            .send_json(bearer(request, c.optional_key("apiKey")))
            .await?;
        Segment::read(&value, "result", value["from"].as_str())
    }
}

pub(super) struct DeepL;

#[async_trait::async_trait]
impl TranslationAdapter for DeepL {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let mut data = json!({"text": [c.text], "target_lang": c.target()});
        match c.request.source_language.as_str() {
            "auto" => {}
            "zh-Hans" | "zh-Hant" => data["source_lang"] = json!("ZH"),
            _ => data["source_lang"] = json!(c.source()),
        }
        let request = c.post("v2/translate", data)?.header(
            header::AUTHORIZATION,
            format!("DeepL-Auth-Key {}", c.key("apiKey")?),
        );
        let value = c.http.send_json(request).await?;
        if value["message"].is_string() || value["error"].is_string() {
            return Err(vendor_failure("DeepL", None));
        }
        let row = &value["translations"][0];
        Segment::read(row, "text", row["detected_source_language"].as_str())
    }
}

pub(super) struct OpenAi;

#[async_trait::async_trait]
impl TranslationAdapter for OpenAi {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        openai_chat(
            c,
            c.url("chat/completions")?,
            c.model.remote_model_name.as_deref().unwrap_or_default(),
            c.optional_key("apiKey"),
            None,
        )
        .await
    }
}

pub(super) struct LocalLlama(pub Arc<LocalLlamaRuntime>);

#[async_trait::async_trait]
impl TranslationAdapter for LocalLlama {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let model = self.0.ensure_loaded(c.model).await?;
        let segment = openai_chat(
            c,
            join_url(model.endpoint(), "v1/chat/completions")?,
            &c.model.id,
            Some(model.api_key()),
            Some(Duration::from_secs(180)),
        )
        .await?;
        if segment.text.contains(model.api_key()) {
            return Err(ProviderError::invalid_output());
        }
        Ok(segment)
    }
}

async fn openai_chat(
    c: &Context<'_>,
    url: Url,
    model: &str,
    key: Option<&str>,
    timeout: Option<Duration>,
) -> Result<Segment, ProviderError> {
    let request = c.http.request(Method::POST, url).json(&json!({
        "model": model, "stream": false, "messages": [
            {"role": "system", "content": prompt(c)},
            {"role": "user", "content": c.text}
        ]
    }));
    let mut request = bearer(request, key);
    if let Some(timeout) = timeout {
        request = request.timeout(timeout);
    }
    let value = c
        .http
        .send_json_with_failure_reader(request, |value| {
            let code = code(&value["error"]["code"]);
            match code.as_deref() {
                Some("insufficient_quota" | "rate_limit_exceeded" | "invalid_api_key") => {
                    known_failure("AI 翻译服务", code.as_deref())
                }
                _ => None,
            }
        })
        .await?;
    if !value.is_object() {
        return Err(ProviderError::malformed());
    }
    if !value["error"].is_null() {
        return Err(vendor_failure(
            "AI 翻译服务",
            code(&value["error"]["code"]).as_deref(),
        ));
    }
    let choice = array(&value["choices"])
        .ok()
        .and_then(|rows| rows.first())
        .ok_or_else(|| {
            ProviderError::Upstream(
                502,
                "AI 翻译服务未返回结果，请检查模型名称或稍后重试".into(),
            )
        })?;
    if !choice.is_object()
        || !(choice["finish_reason"].is_null() || choice["finish_reason"].is_string())
    {
        return Err(ProviderError::malformed());
    }
    match choice["finish_reason"].as_str() {
        None | Some("stop") => Segment::read(&choice["message"], "content", None),
        Some("content_filter") => Err(ProviderError::Validation(
            "翻译内容被服务过滤，请调整输入后重试".into(),
        )),
        Some("length") => Err(ProviderError::PayloadTooLarge(
            "翻译结果达到模型输出上限，请拆分文本后重试".into(),
        )),
        _ => Err(ProviderError::Upstream(
            502,
            "AI 翻译服务未完整生成结果，请稍后重试".into(),
        )),
    }
}

pub(super) struct Anthropic;

#[async_trait::async_trait]
impl TranslationAdapter for Anthropic {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let request = c.post(
            "messages",
            json!({
                "model": c.model.remote_model_name, "max_tokens": 4096,
                "system": prompt(c), "messages": [{"role": "user", "content": c.text}]
            }),
        )?;
        let value = checked_json(
            c,
            anthropic_headers(request, c.optional_key("apiKey")),
            |value| {
                let error = value.get("error")?;
                let kind = error["type"].as_str();
                Some(match kind {
                    Some("authentication_error") => {
                        ProviderError::Unauthorized("Claude 认证失败，请检查 API Key".into())
                    }
                    Some("permission_error") => ProviderError::Unauthorized(
                        "Claude 权限不足，请检查 API Key 和模型权限".into(),
                    ),
                    Some("rate_limit_error") => ProviderError::status(429),
                    Some("overloaded_error") => {
                        ProviderError::Upstream(529, "Claude 服务繁忙，请稍后重试".into())
                    }
                    Some("invalid_request_error") => ProviderError::Validation(
                        "Claude 拒绝了请求，请检查模型名称和输入内容".into(),
                    ),
                    other => vendor_failure("Claude", other),
                })
            },
        )
        .await?;
        match value["stop_reason"].as_str() {
            None | Some("end_turn" | "stop_sequence") => {}
            Some("max_tokens") => {
                return Err(ProviderError::PayloadTooLarge(
                    "Claude 翻译结果达到模型输出上限，请拆分文本后重试".into(),
                ));
            }
            Some("refusal") => {
                return Err(ProviderError::Validation(
                    "Claude 无法处理该内容，请调整输入后重试".into(),
                ));
            }
            _ => {
                return Err(ProviderError::Upstream(
                    502,
                    "Claude 未完整生成翻译，请稍后重试".into(),
                ));
            }
        }
        let text = array(&value["content"])?
            .iter()
            .filter(|part| matches!(part["type"].as_str(), None | Some("text")))
            .filter_map(|part| part["text"].as_str())
            .collect::<String>();
        Ok(Segment::new(text, None))
    }
}

fn prompt(c: &Context<'_>) -> String {
    let source = match c.request.source_language.as_str() {
        "auto" => "the detected language",
        language => language,
    };
    format!(
        "Translate the user's text from {source} to {}. Return only the translation and preserve formatting.",
        c.request.target_language
    )
}

pub(crate) fn bearer(request: RequestBuilder, key: Option<&str>) -> RequestBuilder {
    match key.filter(|key| !key.trim().is_empty()) {
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

pub(crate) fn anthropic_headers(request: RequestBuilder, key: Option<&str>) -> RequestBuilder {
    let request = request.header("anthropic-version", "2023-06-01");
    match key.filter(|key| !key.trim().is_empty()) {
        Some(key) => request.header("x-api-key", key),
        None => request,
    }
}

pub(super) struct NiuTrans;

#[async_trait::async_trait]
impl TranslationAdapter for NiuTrans {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let request = c.post("NiuTransServer/translation", json!({
            "from": c.source(), "to": c.target(), "apikey": c.key("apiKey")?, "src_text": c.text,
        }))?;
        let value = checked_json(c, request, |value| {
            Some(match code(&value["error_code"]).as_deref() {
                None | Some("0") => return None,
                Some("13001") => ProviderError::Unauthorized(
                    "小牛翻译额度不足或无访问权限，请检查账户和服务权限".into(),
                ),
                Some("13002") => ProviderError::status(401),
                Some("13003") => ProviderError::status(422),
                Some("13005") => ProviderError::Validation("小牛翻译要求原文和译文语言不同".into()),
                Some("13007") => {
                    ProviderError::Validation("小牛翻译不支持所选语言，请更换语言后重试".into())
                }
                Some("13008") => ProviderError::status(504),
                Some("10001") => ProviderError::status(429),
                Some("10003") => ProviderError::status(413),
                Some("14001" | "14002" | "14003" | "14004") => ProviderError::Upstream(
                    502,
                    "小牛翻译处理文本失败，请调整输入或稍后重试".into(),
                ),
                other => vendor_failure("小牛翻译", other),
            })
        })
        .await?;
        Segment::read(&value, "tgt_text", value["from"].as_str())
    }
}

pub(super) struct Azure;

#[async_trait::async_trait]
impl TranslationAdapter for Azure {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let mut path = format!("translate?api-version=3.0&to={}", escape(&c.target()));
        let source = c.source();
        if source != "auto" {
            path.push_str(&format!("&from={}", escape(&source)));
        }
        let mut request = c
            .post(&path, json!([{"Text": c.text}]))?
            .header("ocp-apim-subscription-key", c.key("apiKey")?);
        if let Some(region) = c
            .model
            .remote_model_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            request = request.header("ocp-apim-subscription-region", region);
        }
        let value = checked_json(c, request, |value| {
            let error = value.get("error")?;
            Some(match code(&error["code"]).as_deref() {
                Some("401000" | "401015") => ProviderError::Unauthorized(
                    "Azure 翻译认证失败，请检查 API Key 和服务区域".into(),
                ),
                Some("403000") => {
                    ProviderError::Unauthorized("Azure 翻译权限不足，请检查资源配置".into())
                }
                Some("403001") => {
                    ProviderError::Unauthorized("Azure 翻译免费额度已用完，请检查订阅".into())
                }
                Some("429000" | "429001" | "429002") => ProviderError::status(429),
                Some("400050" | "400077") => ProviderError::status(413),
                Some("400019" | "400035" | "400036" | "400075") => {
                    ProviderError::Validation("Azure 翻译不支持所选语言，请更换语言后重试".into())
                }
                other => vendor_failure("Azure 翻译", other),
            })
        })
        .await?;
        let row = &value[0];
        Segment::read(
            &row["translations"][0],
            "text",
            row["detectedLanguage"]["language"].as_str(),
        )
    }
}
