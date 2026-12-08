use std::{
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use regex::Regex;
use reqwest::{Method, Url, header};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{
    Context, Segment, TranslationAdapter, array, checked_json, code, required_text, vendor_failure,
};
use crate::{
    ProviderError,
    http::{DESKTOP_USER_AGENT, body_text, fixed_url, join_url},
    signing::{escape, random_hex},
};

pub(super) struct VolcengineFree;

#[async_trait::async_trait]
impl TranslationAdapter for VolcengineFree {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let request = c.http.request(Method::POST, fixed_url("https://translate.volcengine.com/crx/translate/v1/"))
            .header(header::USER_AGENT, DESKTOP_USER_AGENT)
            .json(&json!({"source_language": c.source(), "target_language": c.target(), "text": c.text}));
        let value = checked_json(c, request, |value| {
            match code(&value["base_resp"]["status_code"]).as_deref() {
                None | Some("0") => None,
                Some("429" | "-429") => Some(ProviderError::status(429)),
                Some("413") => Some(ProviderError::status(413)),
                other => Some(vendor_failure("火山翻译 免费版", other)),
            }
        })
        .await?;
        Segment::read(&value, "translation", value["detected_language"].as_str())
    }
}

pub(super) struct YoudaoFree;

fn youdao_pair(source: &str, target: &str) -> Result<&'static str, ProviderError> {
    if matches!(target.to_ascii_lowercase().as_str(), "zh-hant" | "zh-tw") {
        return Err(ProviderError::Validation(
            "有道翻译 免费版只支持输出简体中文。请选择简体中文，或切换支持繁体中文的引擎。".into(),
        ));
    }
    fn normalize(code: &str) -> String {
        match code.to_ascii_lowercase().as_str() {
            "zh" | "zh-hans" | "zh-cn" | "zh-hant" | "zh-tw" => "zh".into(),
            "" => "auto".into(),
            code => code.into(),
        }
    }
    Ok(
        match (normalize(source).as_str(), normalize(target).as_str()) {
            ("auto", "zh") => "AUTO2ZH_CN",
            ("auto", "en") => "ZH_CN2EN",
            ("zh", "en") => "ZH_CN2EN",
            ("auto" | "zh", "ja") => "ZH_CN2JA",
            ("auto" | "zh", "ko") => "ZH_CN2KR",
            ("auto" | "zh", "fr") => "ZH_CN2FR",
            ("auto" | "zh", "ru") => "ZH_CN2RU",
            ("auto" | "zh", "es") => "ZH_CN2SP",
            ("en", "zh") => "EN2ZH_CN",
            ("ja", "zh") => "JA2ZH_CN",
            ("ko", "zh") => "KR2ZH_CN",
            ("fr", "zh") => "FR2ZH_CN",
            ("ru", "zh") => "RU2ZH_CN",
            ("es", "zh") => "SP2ZH_CN",
            _ => {
                return Err(ProviderError::Validation(
                    "有道翻译 免费版仅支持中文与英/日/韩/法/俄/西互译，请切换其他引擎".into(),
                ));
            }
        },
    )
}

#[async_trait::async_trait]
impl TranslationAdapter for YoudaoFree {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        const URL: &str = "https://m.youdao.com/translate";
        const MOBILE_AGENT: &str = "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36";
        static LIST: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?is)<ul\s+id=["']translateResult["'][^>]*>(.*?)</ul>"#)
                .expect("valid pattern")
        });
        static ITEM: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?is)<li\b[^>]*>(.*?)</li>").expect("valid pattern"));
        static TAG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"<[^>]+>").expect("valid pattern"));
        let pair = youdao_pair(&c.source(), &c.target())?;
        let request = c
            .http
            .request(Method::POST, fixed_url(URL))
            .header(header::USER_AGENT, MOBILE_AGENT)
            .header(header::REFERER, URL)
            .form(&[("inputtext", c.text), ("type", pair)]);
        let html = c.http.send_text(request).await?;
        let list = capture(&LIST, &html)?;
        let items = ITEM
            .captures_iter(list)
            .filter_map(|item| {
                let content = TAG.replace_all(&item[1], "");
                let decoded = html_escape::decode_html_entities(&content);
                let text = decoded.trim();
                (!text.is_empty()).then(|| text.to_owned())
            })
            .collect::<Vec<_>>();
        if items.is_empty() {
            return Err(ProviderError::malformed());
        }
        Ok(Segment::new(items.join("\n"), None))
    }
}

pub(super) struct MyMemoryFree;

#[async_trait::async_trait]
impl TranslationAdapter for MyMemoryFree {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        fn quota() -> ProviderError {
            ProviderError::RateLimited(
                "MyMemory 免费翻译今日免费额度已用完，请明天再试或切换其他引擎".into(),
            )
        }
        let pair = escape(&format!("{}|{}", c.source(), c.target()));
        let url = fixed_url(&format!(
            "https://api.mymemory.translated.net/get?q={}&langpair={pair}",
            escape(c.text)
        ));
        let request = c
            .http
            .request(Method::GET, url)
            .header(header::USER_AGENT, DESKTOP_USER_AGENT);
        let value = checked_json(c, request, |value| {
            if value["quotaFinished"].as_bool() == Some(true) {
                return Some(quota());
            }
            match code(&value["responseStatus"]).as_deref() {
                None | Some("200") => None,
                Some("429") => Some(quota()),
                Some("401" | "403") => Some(ProviderError::Unauthorized(
                    "MyMemory 免费翻译暂时无法访问或语言组合不支持，请检查目标语言或稍后重试"
                        .into(),
                )),
                Some("400" | "422") => Some(ProviderError::status(422)),
                Some("413") => Some(ProviderError::status(413)),
                other => Some(vendor_failure("MyMemory 免费翻译", other)),
            }
        })
        .await?;
        let data = &value["responseData"];
        let translation = required_text(&data["translatedText"])?;
        let starts_with = |prefix: &str| {
            translation
                .get(..prefix.len())
                .is_some_and(|text| text.eq_ignore_ascii_case(prefix))
        };
        if starts_with("MYMEMORY WARNING:") {
            return Err(quota());
        }
        if starts_with("QUERY LENGTH LIMIT") {
            return Err(ProviderError::status(413));
        }
        let source = data["detectedLanguage"]
            .as_str()
            .filter(|name| !name.trim().is_empty() && !name.eq_ignore_ascii_case("autodetect"));
        Ok(Segment::new(translation, source))
    }
}

#[derive(Default)]
pub(super) struct BingFree {
    current: Mutex<Option<Arc<BingSession>>>,
}

struct BingSession {
    page: Url,
    ig: String,
    iid: String,
    key: String,
    token: String,
    expires: Instant,
}

fn capture<'a>(regex: &Regex, text: &'a str) -> Result<&'a str, ProviderError> {
    regex
        .captures(text)
        .and_then(|m| m.get(1))
        .map(|m| m.as_str())
        .ok_or_else(ProviderError::malformed)
}

impl BingFree {
    async fn session(
        &self,
        http: &crate::TranslationHttpClient,
    ) -> Result<Arc<BingSession>, ProviderError> {
        static IG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"IG:"([A-Za-z0-9]+)""#).expect("valid pattern"));
        static IID: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"id="rich_tta"[^>]{0,256}?data-iid="([0-9A-Za-z._-]{1,128})""#)
                .expect("valid pattern")
        });
        static ANY_IID: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"data-iid="([0-9A-Za-z._-]{1,128})""#).expect("valid pattern")
        });
        static PARAMETERS: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"params_AbusePreventionHelper\s*=\s*(\[[^\]]+\])").expect("valid pattern")
        });
        let mut current = self.current.lock().await;
        if let Some(session) = current
            .as_ref()
            .filter(|session| session.expires > Instant::now())
        {
            return Ok(session.clone());
        }
        let (page, html) = http.bing_translator_page().await?;
        let ig = capture(&IG, &html)?;
        let iid = capture(&IID, &html).or_else(|_| capture(&ANY_IID, &html))?;
        let parameters: Value = serde_json::from_str(capture(&PARAMETERS, &html)?)
            .map_err(|_| ProviderError::malformed())?;
        let key = parameters[0]
            .as_number()
            .ok_or_else(ProviderError::malformed)?;
        let token = required_text(&parameters[1])?;
        if token.trim().is_empty() {
            return Err(ProviderError::malformed());
        }
        let ttl = parameters[2]
            .as_i64()
            .unwrap_or(300_000)
            .clamp(0, 3_600_000) as u64;
        let session = Arc::new(BingSession {
            page,
            ig: ig.into(),
            iid: iid.into(),
            key: key.to_string(),
            token: token.into(),
            expires: Instant::now() + Duration::from_millis(ttl * 9 / 10),
        });
        *current = Some(session.clone());
        Ok(session)
    }
}

#[async_trait::async_trait]
impl TranslationAdapter for BingFree {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        for attempt in 0..=1 {
            let session = self.session(c.http).await?;
            let url = join_url(
                &session.page,
                &format!(
                    "/ttranslatev3?isVertical=1&IG={}&IID={}&SFX=1",
                    session.ig, session.iid
                ),
            )?;
            let request = c
                .http
                .request(Method::POST, url)
                .header(header::USER_AGENT, DESKTOP_USER_AGENT)
                .form(&[
                    ("fromLang", c.source().as_str()),
                    ("to", c.target().as_str()),
                    ("text", c.text),
                    ("key", &session.key),
                    ("token", &session.token),
                ]);
            let response = c.http.send(request).await?;
            let status = if response.status().is_success() {
                let value: Value = serde_json::from_str(&body_text(response).await?)
                    .map_err(|_| ProviderError::malformed())?;
                let result = if value.is_array() { &value[0] } else { &value };
                let status = code(&result["statusCode"])
                    .and_then(|code| code.parse::<u16>().ok())
                    .filter(|code| (400..=599).contains(code));
                if let Some(status) = status {
                    status
                } else {
                    let segment = Segment::read(
                        &result["translations"][0],
                        "text",
                        result["detectedLanguage"]["language"].as_str(),
                    )?;
                    if [&session.token, &session.key].iter().any(|s| {
                        segment.text.contains(s.as_str())
                            || segment
                                .source
                                .as_ref()
                                .is_some_and(|lang| lang.contains(s.as_str()))
                    }) {
                        return Err(ProviderError::invalid_output());
                    }
                    return Ok(segment);
                }
            } else {
                response.status().as_u16()
            };
            if matches!(status, 400 | 401) {
                let mut current = self.current.lock().await;
                if current
                    .as_ref()
                    .is_some_and(|cached| Arc::ptr_eq(cached, &session))
                {
                    *current = None;
                }
                if attempt == 0 {
                    continue;
                }
            }
            return Err(ProviderError::status(status));
        }
        unreachable!("the second request returns its result")
    }
}

pub(super) struct YandexFree;

#[async_trait::async_trait]
impl TranslationAdapter for YandexFree {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let source = c.source();
        let target = c.target();
        let direction = if source == "auto" {
            target.clone()
        } else {
            format!("{source}-{target}")
        };
        let id = random_hex::<16>()?;
        let url = fixed_url(&format!(
            "https://translate.yandex.net/api/v1/tr.json/translate?id={id}-0-0&srv=android&lang={}",
            escape(&direction)
        ));
        let request = c.http.request(Method::POST, url).form(&[("text", c.text)]);
        let value = checked_json(c, request, |value| {
            Some(match code(&value["code"]).as_deref() {
                None | Some("200") => return None,
                Some("401" | "402" | "403") => {
                    ProviderError::Upstream(502, "Yandex 免费翻译暂时无法访问，请稍后重试".into())
                }
                Some("404" | "429") => {
                    ProviderError::RateLimited("Yandex 免费翻译已达到用量限制，请稍后重试".into())
                }
                Some("413") => ProviderError::status(413),
                Some("422" | "501") => ProviderError::status(422),
                other => vendor_failure("Yandex 免费翻译", other),
            })
        })
        .await?;
        let translation = array(&value["text"])?
            .iter()
            .map(required_text)
            .collect::<Result<String, _>>()?;
        let suffix = format!("-{target}");
        let source = value["lang"].as_str().and_then(|lang| {
            let offset = lang.len().checked_sub(suffix.len())?;
            let ending = lang.get(offset..)?;
            (offset > 0 && ending.eq_ignore_ascii_case(&suffix)).then(|| &lang[..offset])
        });
        Ok(Segment::new(translation, source))
    }
}

pub(super) struct GoogleFree;

#[async_trait::async_trait]
impl TranslationAdapter for GoogleFree {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        const ENDPOINTS: [&str; 3] = [
            "https://clients5.google.com/translate_a/t?client=dict-chrome-ex",
            "https://translate.google.com/translate_a/single?client=at&dt=t",
            "https://translate.googleapis.com/translate_a/single?client=gtx&dj=1&dt=t",
        ];
        let query = format!(
            "&sl={}&tl={}&q={}",
            escape(&c.source()),
            escape(&c.target()),
            escape(c.text)
        );
        let mut failure = ProviderError::malformed();
        for (index, endpoint) in ENDPOINTS.into_iter().enumerate() {
            let request = c
                .http
                .request(Method::GET, fixed_url(&format!("{endpoint}{query}")))
                .header(header::USER_AGENT, DESKTOP_USER_AGENT)
                .timeout(Duration::from_secs(10));
            let response = match c.http.send(request).await {
                Ok(response) => response,
                Err(error) => {
                    failure = error;
                    continue;
                }
            };
            let status = response.status().as_u16();
            if !response.status().is_success() {
                failure = ProviderError::status(status);
                if matches!(status, 403 | 414 | 429 | 500..=599) {
                    continue;
                }
                return Err(failure);
            }
            let result = async {
                let value: Value = serde_json::from_str(&body_text(response).await?)
                    .map_err(|_| ProviderError::malformed())?;
                let segment = parse_google(&value, index)?;
                if segment.text.trim().is_empty() {
                    return Err(ProviderError::malformed());
                }
                Ok(segment)
            }
            .await;
            match result {
                Ok(segment) => return Ok(segment),
                Err(error) => failure = error,
            }
        }
        Err(failure)
    }
}

fn parse_google(value: &Value, endpoint: usize) -> Result<Segment, ProviderError> {
    let item = &value[0];
    match endpoint {
        0 if item.is_array() => Ok(Segment::new(required_text(&item[0])?, item[1].as_str())),
        0 => Ok(Segment::new(required_text(item)?, None)),
        1 => {
            let text = array(item)?
                .iter()
                .map(|row| required_text(&row[0]))
                .collect::<Result<String, _>>()?;
            Ok(Segment::new(text, value[2].as_str()))
        }
        _ => {
            let text = array(&value["sentences"])?
                .iter()
                .filter(|row| {
                    !row.is_object()
                        || row.get("trans").is_some()
                        || (row.get("translit").is_none() && row.get("src_translit").is_none())
                })
                .map(|row| required_text(&row["trans"]))
                .collect::<Result<String, _>>()?;
            Ok(Segment::new(text, value["src"].as_str()))
        }
    }
}
