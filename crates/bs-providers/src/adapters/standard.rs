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
    let mut body = json!({"model": model, "stream": false});
    body["messages"] = match hymt_prompt_for_input(
        &c.model.id,
        &c.request.source_language,
        &c.request.target_language,
        c.text,
        c.image_label,
    ) {
        Some(input) if crate::hymt_trial_enabled(c.model) => {
            // Greedy decoding keeps retries of a short instruction reproducible.
            body["temperature"] = json!(0);
            json!([{"role":"user","content":input}])
        }
        _ => json!([
            {"role": "system", "content": prompt(c)},
            {"role": "user", "content": c.text}
        ]),
    };
    send_chat(c, url, key, timeout, body).await
}

pub(crate) async fn image_chat(
    c: &Context<'_>,
    png: &[u8],
    instruction: &str,
) -> Result<Segment, ProviderError> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let url = c.url("chat/completions")?;
    // Never send a direct screenshot to a text-only or non-local destination.
    bs_core::validate_endpoint_url(url.as_str(), true)?;
    let body = json!({
        "model": c.model.remote_model_name, "stream": false,
        "messages": [{"role":"user","content":[
            {"type":"text","text":instruction},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", STANDARD.encode(png))}}
        ]}]
    });
    send_chat(c, url, c.optional_key("apiKey"), None, body).await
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

// HY-MT 1.5 uses a single instruction + segment in the user turn.
// A bare BCP 47 tag in a system message can reverse Simplified/Traditional.
fn hymt_prompt_for_input(
    id: &str,
    source: &str,
    target: &str,
    text: &str,
    image_label: bool,
) -> Option<String> {
    if id != bs_core::catalog::HY_MT {
        return None;
    }
    let (zh, en) = match target {
        "zh-Hans" => ("简体中文", "Simplified Chinese"),
        "zh-Hant" => ("繁体中文", "Traditional Chinese"),
        "en" => ("英语", "English"),
        "ja" => ("日语", "Japanese"),
        "ko" => ("韩语", "Korean"),
        "fr" => ("法语", "French"),
        "de" => ("德语", "German"),
        "es" => ("西班牙语", "Spanish"),
        "ru" => ("俄语", "Russian"),
        _ => return None,
    };
    // This is an instruction choice, not a detection result. Do not change
    // the language recorded in history when the engine returns no code.
    let auto_han =
        source == "auto" && matches!(target, "en" | "ja" | "ko") && predominantly_han(text);
    if target == "en" && (source == "zh-Hans" || auto_han) {
        // Repeating an instruction in the input can make the small model
        // translate the instruction itself ("keep the original file" became
        // "keep the original format and meaning of the file").
        return Some(
            if ["保留", "原文", "格式", "含义", "原意"]
                .iter()
                .any(|term| text.contains(term))
            {
                format!("请将以下内容翻译成英语。只输出译文。\n\n{text}")
            } else if text.contains('次') {
                format!(
                    "请将以下内容翻译成英语，准确保留原意及格式，尤其注意否定、条件和次数。只输出译文。\n\n{text}"
                )
            } else {
                format!("请将以下内容翻译成英语，保留原文的格式和含义。只输出译文。\n\n{text}")
            },
        );
    }
    if image_label && matches!(source, "en" | "auto") && target == "zh-Hans" && short_label(text) {
        return Some(format!(
            "将以下软件界面文字翻译成简体中文，保留产品名称、快捷键和占位符，只输出译文：\n\n{text}"
        ));
    }
    // For an explicit count in a predominantly Han input, the Chinese
    // template better preserves who performs the action. Do not apply it to
    // generic time markers such as "next time" or to all CJK scripts.
    let counted = auto_han
        && text.match_indices('次').any(|(at, _)| {
            text[..at].trim_end().ends_with(|c: char| {
                c.is_numeric() || "一二两兩三四五六七八九十百千万萬".contains(c)
            })
        });
    Some(
        if source.starts_with("zh") || target.starts_with("zh") || counted {
            format!("将以下文本翻译为{zh}，注意只需要输出翻译后的结果，不要额外解释：\n\n{text}")
        } else {
            format!(
                "Translate the following segment into {en}, without additional explanation.\n\n{text}"
            )
        },
    )
}

fn predominantly_han(text: &str) -> bool {
    let mut han = 0;
    let mut letters = 0;
    for c in text.chars().filter(|c| c.is_alphabetic()) {
        if matches!(c, '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7af}' | '\u{ff66}'..='\u{ff9f}')
        {
            return false;
        }
        letters += 1;
        han += usize::from(matches!(c, '\u{3400}'..='\u{9fff}'));
    }
    han >= 3 && han * 2 > letters
}

fn short_label(text: &str) -> bool {
    text.len() <= 48
        && text.split_whitespace().count() <= 5
        && text.starts_with(|c: char| c.is_ascii_uppercase())
        && text
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | '…' | '-'))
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

#[cfg(test)]
mod tests {
    use super::hymt_prompt_for_input;
    fn hymt_prompt(id: &str, source: &str, target: &str, text: &str) -> Option<String> {
        hymt_prompt_for_input(id, source, target, text, false)
    }

    #[test]
    fn label_context_does_not_reinterpret_sentences_code_or_plain_text() {
        let image = |t| hymt_prompt_for_input(HY_MT, "auto", "zh-Hans", t, true).unwrap();
        assert!(image("Save as").contains("软件界面"));
        assert!(image("Open in private window").ends_with("Open in private window"));
        for input in [
            "Do not retry.",
            "X = 2",
            "New\nFile",
            "S再試行",
            "Use this file to review your changes",
        ] {
            assert!(!image(input).contains("软件界面"));
        }
        assert!(
            !hymt_prompt(HY_MT, "en", "zh-Hans", "Save as")
                .unwrap()
                .contains("软件界面")
        );
        for input in ["仅允许一次", "每天最多三次。"] {
            assert!(
                hymt_prompt(HY_MT, "auto", "en", input)
                    .unwrap()
                    .contains("次数")
            );
        }
        for input in ["一度だけ返金します", "지불한 금액", "foo()"] {
            assert!(
                hymt_prompt(HY_MT, "auto", "en", input)
                    .unwrap()
                    .starts_with("Translate")
            );
        }
    }
    use bs_core::catalog::HY_MT;

    #[test]
    fn language_hints_do_not_repeat_the_request_or_turn_time_markers_into_counts() {
        for text in ["请保留原文件！", "保留原文", "这个格式正确吗？"] {
            let p = hymt_prompt(HY_MT, "zh-Hans", "en", text).unwrap();
            assert_eq!(p.matches(text).count(), 1);
            assert!(!p.contains("格式和含义"));
        }
        for target in ["ja", "ko"] {
            for text in ["只允许一次。", "每隔两次更新", "请检查 3 次。"] {
                assert_eq!(
                    hymt_prompt(HY_MT, "auto", target, text),
                    hymt_prompt(HY_MT, "zh-Hans", target, text)
                );
            }
            for text in [
                "下次登录时重试。",
                "本次更新",
                "一度だけ返金します",
                "지불한 금액",
                "version 1.0",
            ] {
                assert!(
                    hymt_prompt(HY_MT, "auto", target, text)
                        .unwrap()
                        .starts_with("Translate")
                );
            }
        }
    }

    #[test]
    fn local_translation_spells_out_targets_only_for_hymt() {
        let text = "Do not disconnect the cable\nuntil the update is complete.";
        for (target, script) in [("zh-Hans", "简体中文"), ("zh-Hant", "繁体中文")] {
            let prompt = hymt_prompt(HY_MT, "en", target, text).unwrap();
            assert!(prompt.contains(script));
            assert!(prompt.ends_with(text));
            assert_eq!(prompt.matches(text).count(), 1);
            assert_eq!(hymt_prompt("openai-compatible", "en", target, text), None);
        }
        for target in bs_core::registry::TRANSLATION_LANGUAGES.iter().skip(1) {
            assert!(hymt_prompt(HY_MT, "auto", target, text).is_some());
        }
        assert!(
            hymt_prompt(HY_MT, "en", "ja", text)
                .unwrap()
                .contains("Japanese")
        );
        assert!(
            hymt_prompt(HY_MT, "en", "ko", text)
                .unwrap()
                .contains("Korean")
        );
        assert!(
            hymt_prompt(HY_MT, "zh-Hans", "ja", text)
                .unwrap()
                .contains("日语")
        );
        assert_eq!(hymt_prompt(HY_MT, "en", "auto", text), None);
    }
}
