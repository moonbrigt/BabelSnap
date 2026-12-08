use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bs_core::{
    CoreError, ModelAsset, ModelKind, ModelSource, OcrLine, OcrPoint, OcrQuad, ProviderRegistry,
    contains_secret,
};
use reqwest::{Method, Url, header, multipart::Form};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::{
    ProviderError, TranslationHttpClient,
    discovery::remote_base,
    http::{base_url, join_url},
    signing::{
        TENCENT_CONTENT_TYPE, aliyun_headers, apply_headers, random_hex, tencent_headers,
        youdao_v3_sign,
    },
};

mod baidu;
mod parse;

use baidu::BaiduOcr;
use parse::{
    array, code, confidence, google_lines, line, polygon, rectangle, space_lines, text,
    vendor_failure, vision_lines, youdao_lines,
};

pub struct RemoteOcrContext<'a> {
    pub asset: &'a ModelAsset,
    pub secrets: &'a BTreeMap<String, String>,
    pub image_bytes: &'a [u8],
    pub mime_type: &'a str,
    pub image_width: u32,
    pub image_height: u32,
}

impl RemoteOcrContext<'_> {
    fn encoded(&self) -> String {
        STANDARD.encode(self.image_bytes)
    }

    fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime_type, self.encoded())
    }

    fn finish(
        &self,
        mut lines: Vec<OcrLine>,
        token: Option<&str>,
    ) -> Result<Vec<OcrLine>, ProviderError> {
        lines.retain(|line| !line.text.trim().is_empty());
        if lines.iter().any(|line| {
            line.bounds
                .points
                .iter()
                .any(|point| !point.x.is_finite() || !point.y.is_finite())
        }) {
            return Err(ProviderError::malformed());
        }
        let leaked = |text: &str| {
            contains_secret(self.secrets, text, None)
                || token.is_some_and(|token| !token.is_empty() && text.contains(token))
        };
        let joined = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if lines.iter().any(|line| leaked(&line.text)) || leaked(&joined) {
            return Err(ProviderError::Upstream(502, "OCR 服务返回无效结果".into()));
        }
        Ok(lines)
    }
}

#[async_trait]
pub trait RemoteOcrEngine: Send + Sync {
    async fn recognize(
        &self,
        http: &TranslationHttpClient,
        endpoint: &Url,
        context: &RemoteOcrContext<'_>,
    ) -> Result<Vec<OcrLine>, ProviderError>;
}

pub struct RemoteOcrEngines {
    http: Arc<TranslationHttpClient>,
    engines: BTreeMap<&'static str, Box<dyn RemoteOcrEngine>>,
}

impl RemoteOcrEngines {
    pub fn new(http: Arc<TranslationHttpClient>) -> Self {
        let mut engines: BTreeMap<&'static str, Box<dyn RemoteOcrEngine>> = BTreeMap::from([
            (
                "cloud-vision-ocr",
                Box::new(CoordinateEngine::Vision) as Box<dyn RemoteOcrEngine>,
            ),
            ("tencent-ocr", Box::new(CoordinateEngine::Tencent) as _),
            ("aliyun-ocr", Box::new(CoordinateEngine::Aliyun) as _),
            ("youdao-ocr", Box::new(CoordinateEngine::Youdao) as _),
            ("google-vision-ocr", Box::new(CoordinateEngine::Google) as _),
            ("ocr-space", Box::new(CoordinateEngine::Space) as _),
        ]);
        engines.insert("baidu-ocr", Box::new(BaiduOcr::default()));
        Self { http, engines }
    }

    pub fn registered_providers(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.engines.keys().copied()
    }

    pub async fn recognize(
        &self,
        context: &RemoteOcrContext<'_>,
    ) -> Result<Vec<OcrLine>, ProviderError> {
        let asset = context.asset;
        let engine = self
            .engines
            .get(asset.provider_key.as_str())
            .ok_or(CoreError::UnknownProvider)?;
        let endpoint = asset
            .endpoint
            .as_deref()
            .ok_or(CoreError::InvalidEndpoint)?;
        let local = asset.source == ModelSource::LocalExternal;
        let endpoint = if asset.provider_key == "cloud-vision-ocr" {
            if asset.remote_model_name.as_ref().is_none_or(|name| {
                name.trim().is_empty()
                    || name.chars().any(char::is_control)
                    || contains_secret(context.secrets, name, None)
            }) {
                return Err(ProviderError::Validation(
                    "请配置有效的视觉识别模型名称".into(),
                ));
            }
            remote_base(endpoint, local)?
        } else {
            base_url(endpoint, local)?
        };
        if asset.kind != ModelKind::Ocr
            || (asset.source != ModelSource::Cloud
                && !(local && asset.provider_key == "cloud-vision-ocr"))
            || contains_secret(context.secrets, endpoint.as_str(), None)
            || context
                .secrets
                .get("apiKey")
                .is_some_and(|key| !key.is_empty() && header::HeaderValue::from_str(key).is_err())
        {
            return Err(ProviderError::Validation("OCR 服务配置无效".into()));
        }
        for key in ProviderRegistry::required_keys(asset) {
            if context
                .secrets
                .get(key)
                .is_none_or(|value| value.trim().is_empty() || value.chars().any(char::is_control))
            {
                return Err(ProviderError::Unauthorized(
                    "请配置有效的 OCR 服务凭据".into(),
                ));
            }
        }
        engine
            .recognize(&self.http, &endpoint, context)
            .await
            .map_err(|error| match error {
                ProviderError::PayloadTooLarge(_) => {
                    ProviderError::PayloadTooLarge("图片超过 OCR 服务大小限制，请裁剪后重试".into())
                }
                other => other,
            })
    }
}

enum CoordinateEngine {
    Vision,
    Tencent,
    Aliyun,
    Youdao,
    Google,
    Space,
}

#[async_trait]
impl RemoteOcrEngine for CoordinateEngine {
    async fn recognize(
        &self,
        http: &TranslationHttpClient,
        endpoint: &Url,
        c: &RemoteOcrContext<'_>,
    ) -> Result<Vec<OcrLine>, ProviderError> {
        let now = OffsetDateTime::now_utc();
        let post = |url| http.request(Method::POST, url);
        let request = match self {
            Self::Vision => {
                if !matches!(c.mime_type, "image/png" | "image/jpeg" | "image/webp") {
                    return Err(ProviderError::Validation(
                        "云端视觉 OCR 支持 PNG、JPEG 或 WebP".into(),
                    ));
                }
                let request = post(join_url(endpoint, "chat/completions")?).json(&json!({
                    "model": c.asset.remote_model_name, "messages": [{"role":"user","content":[
                        {"type":"text","text":"Transcribe only visible text. Prefer JSON with a lines array of objects {text, points: [{x,y},{x,y},{x,y},{x,y}]} in original image pixels, clockwise from the top left. If unable to give coordinates, return plain text preserving line breaks."},
                        {"type":"image_url","image_url":{"url":c.data_url()}}
                    ]}]
                }));
                if let Some(key) = c.secrets.get("apiKey").filter(|key| !key.is_empty()) {
                    request.bearer_auth(key)
                } else {
                    request
                }
            }
            Self::Tencent => {
                let body = json!({"ImageBase64":c.encoded()}).to_string();
                let region = c.asset.remote_model_name.as_deref().unwrap_or_default();
                let headers = tencent_headers(
                    &c.secrets["appId"],
                    &c.secrets["apiSecret"],
                    endpoint,
                    region,
                    body.as_bytes(),
                    now,
                    ("ocr", "GeneralAccurateOCR", "2018-11-19"),
                );
                apply_headers(
                    post(endpoint.clone())
                        .header(header::CONTENT_TYPE, TENCENT_CONTENT_TYPE)
                        .body(body),
                    headers,
                )
            }
            Self::Aliyun => {
                let content_type = "application/octet-stream";
                let headers = aliyun_headers(
                    &c.secrets["appId"],
                    &c.secrets["apiSecret"],
                    endpoint,
                    c.image_bytes,
                    now,
                    &random_hex::<16>()?,
                    ("RecognizeGeneral", "2021-07-07", content_type),
                );
                apply_headers(
                    post(endpoint.clone())
                        .header(header::CONTENT_TYPE, content_type)
                        .body(c.image_bytes.to_vec()),
                    headers,
                )
            }
            Self::Youdao => {
                let image = c.encoded();
                let salt = random_hex::<16>()?;
                let timestamp = now.unix_timestamp().to_string();
                let id = &c.secrets["appId"];
                let sign = youdao_v3_sign(id, &image, &salt, &timestamp, &c.secrets["apiSecret"]);
                post(join_url(endpoint, "ocrapi")?).form(&[
                    ("img", image.as_str()),
                    ("langType", "auto"),
                    ("detectType", "10012"),
                    ("imageType", "1"),
                    ("appKey", id),
                    ("salt", &salt),
                    ("signType", "v3"),
                    ("curtime", &timestamp),
                    ("docType", "json"),
                    ("rotate", "donot_rotate"),
                    ("sign", &sign),
                ])
            }
            Self::Google => post(join_url(endpoint, "v1/images:annotate")?)
                .header("X-Goog-Api-Key", &c.secrets["apiKey"])
                .json(&json!({"requests":[{"image":{"content":c.encoded()},
                    "features":[{"type":"TEXT_DETECTION"}]}]})),
            Self::Space => post(join_url(endpoint, "parse/image")?)
                .header("apikey", &c.secrets["apiKey"])
                .multipart(
                    Form::new()
                        .text("base64Image", c.data_url())
                        .text("language", "auto")
                        .text("OCREngine", "2")
                        .text("isOverlayRequired", "true"),
                ),
        };
        let response = http.send_json(request).await?;
        let lines = match self {
            Self::Vision => vision_lines(&response, c),
            Self::Tencent => tencent_lines(&response),
            Self::Aliyun => aliyun_lines(&response),
            Self::Youdao => youdao_lines(&response),
            Self::Google => google_lines(&response, c),
            Self::Space => space_lines(&response, c),
        }?;
        c.finish(lines, None)
    }
}

fn tencent_lines(json: &Value) -> Result<Vec<OcrLine>, ProviderError> {
    let response = &json["Response"];
    if response["Error"].is_object() {
        return Err(vendor_failure(
            "腾讯云",
            code(&response["Error"]["Code"]).as_deref(),
        ));
    }
    array(&response["TextDetections"])?
        .iter()
        .map(|item| {
            let bounds = if item["Polygon"]
                .as_array()
                .is_some_and(|points| !points.is_empty())
            {
                polygon(&item["Polygon"], "X", "Y", false)?
            } else {
                rectangle(&item["ItemPolygon"], ["X", "Y", "Width", "Height"])?
            };
            Ok(line(
                text(&item["DetectedText"])?,
                bounds,
                confidence(&item["Confidence"], 100.0),
            ))
        })
        .collect()
}

fn aliyun_lines(json: &Value) -> Result<Vec<OcrLine>, ProviderError> {
    if let Some(code) = code(&json["Code"])
        && !matches!(code.as_str(), "200" | "Success" | "OK")
    {
        return Err(vendor_failure("阿里云", Some(&code)));
    }
    let decoded;
    let data = if let Some(raw) = json["Data"].as_str() {
        decoded = serde_json::from_str::<Value>(raw).map_err(|_| ProviderError::malformed())?;
        &decoded
    } else {
        &json["Data"]
    };
    array(&data["prism_wordsInfo"])?
        .iter()
        .map(|item| {
            Ok(line(
                text(&item["word"])?,
                polygon(&item["pos"], "x", "y", false)?,
                confidence(&item["prob"], 100.0),
            ))
        })
        .collect()
}

fn point(x: f64, y: f64) -> Result<OcrPoint, ProviderError> {
    if x.is_finite() && y.is_finite() {
        Ok(OcrPoint { x, y })
    } else {
        Err(ProviderError::malformed())
    }
}
