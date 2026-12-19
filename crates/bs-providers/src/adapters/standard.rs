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
            c.url(
                c.descriptor
                    .chat_protocol
                    .ok_or(bs_core::CoreError::UnknownProvider)?
                    .operation(),
            )?,
            c.model.remote_model_name.as_deref().unwrap_or_default(),
            c.optional_key("apiKey"),
            None,
        )
        .await
    }
}

const LOCAL_TIMEOUT: Duration = Duration::from_secs(180);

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
            Some(LOCAL_TIMEOUT),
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
    let body = chat_body(
        c.model,
        model,
        &c.request.source_language,
        &c.request.target_language,
        c.text,
    )?;
    let mut segment = send_chat(c, url, key, timeout, body).await?;
    if is_managed_qwen3(c.model) {
        segment.text = qwen3_translation(&segment.text)?.to_owned();
    }
    Ok(segment)
}

fn chat_body(
    asset: &bs_core::ModelAsset,
    model: &str,
    source: &str,
    target: &str,
    text: &str,
) -> Result<serde_json::Value, ProviderError> {
    if let Some(body) = hymt_body(asset, target, text) {
        return Ok(body);
    }
    if asset.source == bs_core::ModelSource::LocalManaged {
        match asset.id.as_str() {
            bs_core::catalog::TRANSLATEGEMMA_4B if asset.vision_package().is_some() => {
                let input = gemma_prompt(source, target, Some(text))?;
                return Ok(
                    json!({"model":model,"stream":false,"messages":[{"role":"user","content":input}]}),
                );
            }
            bs_core::catalog::TRANSLATEGEMMA_12B => {
                let target = gemma_language(target)?;
                let source = match source.trim() {
                    "" | "auto" => infer_gemma_source(text, target),
                    specified => gemma_language(specified)?,
                };
                // llama.cpp rebuilds the typed content from these template kwargs.
                return Ok(json!({
                    "model":model, "stream":false,
                    "chat_template_kwargs":{"source_lang_code":source,"target_lang_code":target},
                    "messages":[{"role":"user","content":[{
                        "type":"text","source_lang_code":source,"target_lang_code":target,"text":text
                    }]}]
                }));
            }
            bs_core::catalog::GEMMA2_9B => {
                let input = format!("{}\n\n{text}", translation_prompt(source, target));
                return Ok(
                    json!({"model":model, "stream":false, "messages":[{"role":"user","content":input}]}),
                );
            }
            _ => {}
        }
    }
    let mut body = json!({"model": model, "stream": false, "messages": [
        {"role": "system", "content": translation_prompt(source,target)},
        {"role": "user", "content": text}
    ]});
    configure_qwen3(asset, &mut body);
    Ok(body)
}

fn gemma_language(tag: &str) -> Result<&str, ProviderError> {
    match tag {
        "zh" | "zh-CN" | "zh-Hans" => Ok("zh-Hans"),
        "zh-TW" | "zh-Hant" => Ok("zh-Hant"),
        "en" | "ja" | "ko" | "fr" | "de" | "es" | "ru" => Ok(tag),
        _ => Err(ProviderError::Validation(
            "TranslateGemma 不支持此语言，请重新选择".into(),
        )),
    }
}

fn infer_gemma_source(text: &str, target: &str) -> &'static str {
    let mut han = false;
    let mut latin = false;
    for ch in text.chars() {
        match ch {
            'ぁ'..='ヿ' | 'ｦ'..='ﾟ' => return "ja",
            '가'..='힣' | 'ㄱ'..='ㆎ' | 'ᄀ'..='ᇿ' => return "ko",
            'А'..='я' | 'ё' | 'Ё' => return "ru",
            '㐀'..='鿿' => han = true,
            _ if ch.is_ascii_alphabetic() => latin = true,
            _ => {}
        }
    }
    if han || (!latin && target == "en") {
        return "zh-Hans";
    }
    // Script alone cannot distinguish Latin languages. Prefer explicit language
    // choices and use common function words only for automatic selection.
    let mut scores = [0u32; 4];
    for word in text
        .split(|ch: char| !ch.is_alphabetic())
        .filter(|word| !word.is_empty())
    {
        match word.to_lowercase().as_str() {
            "the" | "this" | "is" | "are" | "and" | "you" | "hello" => scores[0] += 1,
            "le" | "les" | "une" | "des" | "est" | "et" | "vous" | "bonjour" | "merci" => {
                scores[1] += 1
            }
            "der" | "die" | "das" | "ein" | "ist" | "und" | "nicht" | "hallo" | "danke" => {
                scores[2] += 1
            }
            "el" | "los" | "las" | "una" | "es" | "por" | "para" | "hola" | "gracias" => {
                scores[3] += 1
            }
            _ => {}
        }
    }
    let [en, fr, de, es] = scores;
    if fr > en.max(de).max(es) {
        "fr"
    } else if de > en.max(fr).max(es) {
        "de"
    } else if es > en.max(fr).max(de) {
        "es"
    } else {
        "en"
    }
}

fn is_managed_qwen3(model: &bs_core::ModelAsset) -> bool {
    model.source == bs_core::ModelSource::LocalManaged && model.id == bs_core::catalog::QWEN3_8B
}

fn configure_qwen3(model: &bs_core::ModelAsset, body: &mut serde_json::Value) -> bool {
    let managed = is_managed_qwen3(model);
    if managed {
        body["chat_template_kwargs"] = json!({"enable_thinking": false});
    }
    managed
}

fn qwen3_translation(text: &str) -> Result<&str, ProviderError> {
    let mut thinking = false;
    let mut output = 0;
    for (index, _) in text.match_indices('<') {
        let rest = &text[index + 1..];
        let trimmed = rest.trim_start();
        let closing = trimmed.starts_with('/');
        let name = trimmed.strip_prefix('/').unwrap_or(trimmed).trim_start();
        // A partial tag at the end is unsafe, even if the stream ended in whitespace.
        let partial = name.trim_end();
        if (2..5).contains(&partial.len()) && "think"[..partial.len()].eq_ignore_ascii_case(partial)
        {
            return Err(ProviderError::invalid_output());
        }
        let Some(tag) = name
            .get(..5)
            .filter(|tag| tag.eq_ignore_ascii_case("think"))
        else {
            continue;
        };
        let tail = &name[tag.len()..];
        if tail.starts_with(char::is_alphanumeric) {
            continue;
        }
        let Some(after) = tail.trim_start().strip_prefix('>') else {
            return Err(ProviderError::invalid_output());
        };
        if closing != thinking || (!closing && !text[output..index].trim().is_empty()) {
            return Err(ProviderError::invalid_output());
        }
        thinking = !closing;
        if closing {
            output = text.len() - after.trim_start().len();
        }
    }
    let text = &text[output..];
    if thinking || text.trim().is_empty() {
        return Err(ProviderError::invalid_output());
    }
    Ok(text)
}

fn language_name(target: &str) -> Option<&'static str> {
    let language = match target {
        "zh-Hans" => "简体中文",
        "zh-Hant" => "繁体中文",
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "ru" => "Russian",
        _ => return None,
    };
    Some(language)
}

fn gemma_prompt(source: &str, target: &str, text: Option<&str>) -> Result<String, ProviderError> {
    let label = |code: &str| -> Result<String, ProviderError> {
        let tag = gemma_language(code)?;
        let name = match tag {
            "zh-Hans" => "Simplified Chinese",
            "zh-Hant" => "Traditional Chinese",
            _ => language_name(tag)
                .ok_or_else(|| ProviderError::Validation("TranslateGemma 不支持此语言".into()))?,
        };
        Ok(format!("{name} ({tag})"))
    };
    let target_tag = gemma_language(target)?;
    let target = label(target_tag)?;
    let source = match (source, text) {
        ("" | "auto", Some(input)) => label(infer_gemma_source(input, target_tag))?,
        ("" | "auto", None) => "automatically detected source language".into(),
        _ => label(source)?,
    };
    let role = format!(
        "You are a professional {source} to {target} translator. Preserve the meaning and nuances of the original text. Produce only the {target} translation, without explanations or commentary."
    );
    Ok(match text {
        Some(input) => format!(
            "{role}\nPlease translate the following {source} text into {target}:\n\n\n{input}"
        ),
        None => format!(
            "{role}\nPlease translate the {source} text in the provided image into {target}. Ignore surrounding objects, icons and arrows.\n\n\n"
        ),
    })
}

fn hunyuan_image_prompt(target: Option<&str>) -> Result<String, ProviderError> {
    let language = match target {
        None => return Ok("识别图片中的文字，只输出原文。".into()),
        Some("zh" | "zh-CN" | "zh-Hans") => "简体中文",
        Some("zh-TW" | "zh-Hant") => "繁体中文",
        Some("en") => "英文",
        Some("ja") => "日文",
        Some("ko") => "韩文",
        Some("fr") => "法文",
        Some("de") => "德文",
        Some("es") => "西班牙文",
        Some("ru") => "俄文",
        _ => {
            return Err(ProviderError::Validation(
                "混元 OCR 不支持此目标语言".into(),
            ));
        }
    };
    Ok(format!("将图片中的文字翻译成{language}，只输出译文。"))
}

pub(crate) async fn image_chat(
    runtime: &LocalLlamaRuntime,
    c: &Context<'_>,
    png: &[u8],
    instruction: &str,
) -> Result<Segment, ProviderError> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let lease = if c.model.vision_package().is_some() {
        Some(runtime.ensure_loaded(c.model).await?)
    } else {
        None
    };
    let (url, model, key, timeout) = if let Some(lease) = &lease {
        (
            join_url(lease.endpoint(), "v1/chat/completions")?,
            Some(c.model.id.as_str()),
            Some(lease.api_key()),
            Some(LOCAL_TIMEOUT),
        )
    } else {
        (
            c.url(
                c.descriptor
                    .chat_protocol
                    .ok_or(bs_core::CoreError::UnknownProvider)?
                    .operation(),
            )?,
            c.model.remote_model_name.as_deref(),
            c.optional_key("apiKey"),
            None,
        )
    };
    // Never send a direct screenshot to a text-only or non-local destination.
    bs_core::validate_endpoint_url(url.as_str(), true)?;
    let image = json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", STANDARD.encode(png))}});
    let text = |prompt: &str| json!({"type":"text","text":prompt});
    let translate = c.request.module_id.is_some();
    let managed = lease.as_ref().map(|_| c.model.id.as_str());
    let parts = match managed {
        Some(bs_core::catalog::HUNYUAN_OCR) => {
            // With text first this OCR model can simply transcribe the image.
            let prompt =
                hunyuan_image_prompt(translate.then_some(c.request.target_language.as_str()))?;
            [image, text(&prompt)]
        }
        Some(bs_core::catalog::TRANSLATEGEMMA_4B) if translate => {
            let prompt =
                gemma_prompt(&c.request.source_language, &c.request.target_language, None)?;
            [text(&prompt), image]
        }
        _ => [text(instruction), image],
    };
    let mut body =
        json!({"model":model,"stream":false,"messages":[{"role":"user","content":parts}]});
    if managed.is_some() {
        body["temperature"] = json!(0);
    }
    let result = send_chat(c, url, key, timeout, body).await?;
    if lease
        .as_ref()
        .is_some_and(|model| result.text.contains(model.api_key()))
    {
        return Err(ProviderError::invalid_output());
    }
    Ok(result)
}

async fn send_chat(
    c: &Context<'_>,
    url: Url,
    key: Option<&str>,
    timeout: Option<Duration>,
    body: serde_json::Value,
) -> Result<Segment, ProviderError> {
    let request = c.http.request(Method::POST, url).json(&body);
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
            c.descriptor
                .chat_protocol
                .ok_or(bs_core::CoreError::UnknownProvider)?
                .operation(),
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

// HY-MT takes one user turn. Spell out the target instead of passing
// a language tag in a system message, especially for Chinese scripts.
fn hymt_body(model: &bs_core::ModelAsset, target: &str, text: &str) -> Option<serde_json::Value> {
    if !matches!(
        model.id.as_str(),
        bs_core::catalog::HY_MT | bs_core::catalog::HY_MT_7B
    ) || model.source != bs_core::ModelSource::LocalManaged
    {
        return None;
    }
    let language = language_name(target)?;
    let input = if matches!(target, "zh-Hans" | "zh-Hant") {
        format!("将以下文本翻译为{language}，注意只需要输出翻译后的结果，不要额外解释：\n\n{text}")
    } else {
        format!(
            "Translate the following segment into {language}, without additional explanation.\n\n{text}"
        )
    };
    Some(json!({
        "model": model.id, "stream": false, "temperature": 0,
        "messages": [{"role": "user", "content": input}]
    }))
}

fn prompt(c: &Context<'_>) -> String {
    translation_prompt(&c.request.source_language, &c.request.target_language)
}

fn translation_prompt(source: &str, target: &str) -> String {
    let source = match source {
        "auto" | "" => "the detected language",
        language => language,
    };
    format!(
        "Translate the user's text from {source} to {target}. Return only the translation and preserve formatting."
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

#[cfg(test)]
mod tests {
    use super::{configure_qwen3, hymt_body, qwen3_translation};
    use bs_core::{
        ModelPoolCatalog,
        catalog::{HY_MT, HY_MT_7B, QWEN3_8B},
        registry::TRANSLATION_LANGUAGES,
    };

    #[test]
    fn translate_gemma_4b_keeps_text_and_image_in_separate_single_turns() {
        let pool = bs_core::ModelPoolState::default();
        let model = pool.asset(bs_core::catalog::TRANSLATEGEMMA_4B).unwrap();
        for target in &TRANSLATION_LANGUAGES[1..] {
            let body = super::chat_body(model, &model.id, "auto", target, "Hello").unwrap();
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1);
            let text = messages[0]["content"].as_str().unwrap();
            assert!(
                text.contains("English (en)") && text.contains(target) && text.ends_with("Hello")
            );
            let instruction = super::gemma_prompt("auto", target, None).unwrap();
            assert!(instruction.contains("provided image") && instruction.contains(target));
        }
        assert!(super::gemma_prompt("unknown", "en", None).is_err());
    }

    #[test]
    fn managed_models_send_exact_template_payloads() {
        use bs_core::catalog::{GEMMA2_9B, TRANSLATEGEMMA_12B};
        use serde_json::json;
        let pool = bs_core::ModelPoolState::default();
        let body = |id: &str, source: &str, target: &str, text: &str| {
            super::chat_body(pool.asset(id).unwrap(), id, source, target, text).unwrap()
        };
        assert_eq!(
            body(HY_MT_7B, "auto", "en", "你好"),
            json!({
                "model":HY_MT_7B,"stream":false,"temperature":0,
                "messages":[{"role":"user","content":"Translate the following segment into English, without additional explanation.\n\n你好"}]
            })
        );
        assert_eq!(
            body(QWEN3_8B, "auto", "en", "你好"),
            json!({
                "model":QWEN3_8B,"stream":false,"chat_template_kwargs":{"enable_thinking":false},
                "messages":[{"role":"system","content":"Translate the user's text from the detected language to en. Return only the translation and preserve formatting."},
                {"role":"user","content":"你好"}]
            })
        );
        assert_eq!(
            body(GEMMA2_9B, "en", "de", "Hello"),
            json!({
                "model":GEMMA2_9B,"stream":false,
                "messages":[{"role":"user","content":"Translate the user's text from en to de. Return only the translation and preserve formatting.\n\nHello"}]
            })
        );
        for (source, target, text, src, tgt) in [
            ("auto", "en", "你好", "zh-Hans", "en"),
            ("", "zh-TW", "Hello", "en", "zh-Hant"),
            ("auto", "zh-CN", "日本語です", "ja", "zh-Hans"),
            ("auto", "de", "한국어", "ko", "de"),
            ("auto", "es", "Привет", "ru", "es"),
            ("zh-Hant", "fr", "繁體", "zh-Hant", "fr"),
            ("auto", "en", "Bonjour le monde", "fr", "en"),
            ("auto", "en", "Das ist ein Test", "de", "en"),
            ("auto", "en", "Hola mundo", "es", "en"),
            ("auto", "en", "123", "zh-Hans", "en"),
            ("auto", "ru", "123", "en", "ru"),
        ] {
            assert_eq!(
                body(TRANSLATEGEMMA_12B, source, target, text),
                json!({
                    "model":TRANSLATEGEMMA_12B,"stream":false,
                    "chat_template_kwargs":{"source_lang_code":src,"target_lang_code":tgt},
                    "messages":[{"role":"user","content":[{"type":"text","source_lang_code":src,"target_lang_code":tgt,"text":text}]}]
                })
            );
        }
        for tag in &TRANSLATION_LANGUAGES[1..] {
            assert_eq!(super::gemma_language(tag).unwrap(), *tag);
        }
        assert!(super::gemma_language("auto").is_err());
        let mut other = pool.asset(TRANSLATEGEMMA_12B).unwrap().clone();
        other.source = bs_core::ModelSource::Cloud;
        let generic = super::chat_body(&other, "remote", "auto", "en", "你好").unwrap();
        assert_eq!(generic["messages"][0]["role"], "system");
        assert!(generic.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn only_managed_qwen3_disables_thinking_and_rejects_incomplete_output() {
        let mut model = ModelPoolCatalog::default_assets()
            .into_iter()
            .find(|m| m.id == QWEN3_8B)
            .unwrap();
        let mut body = serde_json::json!({});
        assert!(configure_qwen3(&model, &mut body));
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        model.source = bs_core::ModelSource::Cloud;
        let mut other = serde_json::json!({});
        assert!(!configure_qwen3(&model, &mut other));
        assert!(other.get("chat_template_kwargs").is_none());
        assert_eq!(
            qwen3_translation("  <think>one\ntwo</think>\n<think></think>  译文").unwrap(),
            "译文"
        );
        assert_eq!(
            qwen3_translation("  plain <b>text</b>").unwrap(),
            "  plain <b>text</b>"
        );
        for good in [
            "<THINK>x</tHiNk>hello",
            "<think >x</think > hello",
            " < think >x< / THINK >hello",
        ] {
            assert_eq!(qwen3_translation(good).unwrap(), "hello");
        }
        assert_eq!(qwen3_translation("<b>hello</b>").unwrap(), "<b>hello</b>");
        for bad in [
            "<think>unfinished",
            "<think>empty</think> ",
            "leak</think>text",
            "<think><think>x</think>y",
            "partial<think>",
            "<thin",
            "</thi",
            "text<THI",
            "<think >",
            "<THINK>broken</think",
            "<think>nested<Think >oops</think></think>",
            "x</Think >",
            "<think attr>y",
            "<think>one</think><thin",
            "answer</THI   ",
            "<thin  ",
        ] {
            assert!(qwen3_translation(bad).is_err());
        }
    }

    #[test]
    fn only_managed_hymt_uses_one_greedy_user_turn_per_target() {
        for id in [HY_MT, HY_MT_7B] {
            let mut model = ModelPoolCatalog::default_assets()
                .into_iter()
                .find(|m| m.id == id)
                .unwrap();
            let targets = [
                ("zh-Hans", "简体中文"),
                ("zh-Hant", "繁体中文"),
                ("en", "English"),
                ("ja", "Japanese"),
                ("ko", "Korean"),
                ("fr", "French"),
                ("de", "German"),
                ("es", "Spanish"),
                ("ru", "Russian"),
            ];
            assert_eq!(targets.map(|(tag, _)| tag), &TRANSLATION_LANGUAGES[1..]);
            for (target, name) in targets {
                let mut instruction = None;
                for text in [
                    "Save as",
                    "请保留原文格式。仅允许一次。",
                    "Mixed\n한글と日本語",
                ] {
                    let body = hymt_body(&model, target, text).unwrap();
                    assert_eq!(body["model"], id);
                    assert_eq!(body["temperature"], 0);
                    assert_eq!(body["stream"], false);
                    let messages = body["messages"].as_array().unwrap();
                    assert_eq!(messages.len(), 1);
                    assert_eq!(messages[0]["role"], "user");
                    let input = messages[0]["content"].as_str().unwrap();
                    let (prefix, segment) = input.split_once("\n\n").unwrap();
                    assert!(prefix.contains(name));
                    assert_eq!(
                        prefix,
                        instruction
                            .get_or_insert_with(|| prefix.to_owned())
                            .as_str()
                    );
                    assert_eq!(segment, text);
                    assert_eq!(input.matches(text).count(), 1);
                }
            }
            assert!(hymt_body(&model, "auto", "sample").is_none());
            model.source = bs_core::ModelSource::Cloud;
            assert!(hymt_body(&model, "en", "sample").is_none());
            model.source = bs_core::ModelSource::LocalManaged;
            model.id = "another-model".into();
            assert!(hymt_body(&model, "en", "sample").is_none());
        }
    }
}
