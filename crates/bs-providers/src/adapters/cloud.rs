use reqwest::{Method, header};
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::{
    Context, Segment, TranslationAdapter, array, checked_json, code, known_failure, required_text,
    vendor_failure,
};
use crate::{
    ProviderError,
    signing::{
        ALIYUN_CONTENT_TYPE, TENCENT_CONTENT_TYPE, VOLCENGINE_QUERY, aliyun_signed_request,
        apply_headers, baidu_sign, escape, random_hex, tencent_tc3_headers, volcengine_v4_headers,
        youdao_v3_sign,
    },
};

pub(super) struct Aliyun;

#[async_trait::async_trait]
impl TranslationAdapter for Aliyun {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        fn known(value: &Value) -> Option<ProviderError> {
            let code = code(&value["Code"]);
            let normalized = match code.as_deref() {
                Some("InvalidAccessKeyId.NotFound") => Some("InvalidAccessKeyId"),
                Some("Throttling.User" | "Throttling.Api" | "Throttling.System") => {
                    Some("Throttling")
                }
                other => other,
            };
            known_failure("阿里云翻译", normalized)
        }

        let body = format!(
            "FormatType=text&Scene=general&SourceLanguage={}&SourceText={}&TargetLanguage={}",
            escape(&c.source()),
            escape(c.text),
            escape(&c.target()),
        );
        let url = c.url("")?;
        let headers = aliyun_signed_request(
            c.key("appId")?,
            c.key("apiSecret")?,
            &url,
            body.as_bytes(),
            OffsetDateTime::now_utc(),
            &random_hex::<16>()?,
        );
        let request = c
            .http
            .request(Method::POST, url)
            .header(header::CONTENT_TYPE, ALIYUN_CONTENT_TYPE)
            .body(body);
        let value = checked_json(c, apply_headers(request, headers), known).await?;
        if code(&value["Code"]).as_deref() != Some("200") {
            return Err(vendor_failure("阿里云翻译", None));
        }
        let row = &value["Data"];
        Segment::read(row, "Translated", row["DetectedLanguage"].as_str())
    }
}

pub(super) struct Volcengine;

#[async_trait::async_trait]
impl TranslationAdapter for Volcengine {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let source = c.source();
        let mut body = String::from("{");
        if source != "auto" {
            body.push_str(&format!("\"SourceLanguage\":{},", json!(source)));
        }
        body.push_str(&format!(
            "\"TargetLanguage\":{},\"TextList\":[{}]}}",
            json!(c.target()),
            json!(c.text)
        ));
        if body.len() > 128 * 1024 {
            return Err(ProviderError::status(413));
        }
        let mut url = c.url("")?;
        url.set_query(Some(VOLCENGINE_QUERY));
        let headers = volcengine_v4_headers(
            c.key("appId")?,
            c.key("apiSecret")?,
            &url,
            body.as_bytes(),
            OffsetDateTime::now_utc(),
        );
        let request = c
            .http
            .request(Method::POST, url)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body);
        let value = checked_json(c, apply_headers(request, headers), |value| {
            let error = &value["ResponseMetadata"]["Error"];
            (!error.is_null())
                .then(|| vendor_failure("火山引擎翻译", code(&error["Code"]).as_deref()))
        })
        .await?;
        let row = &value["TranslationList"][0];
        Segment::read(row, "Translation", row["DetectedSourceLanguage"].as_str())
    }
}

pub(super) struct Tencent;

#[async_trait::async_trait]
impl TranslationAdapter for Tencent {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let region = c.model.remote_model_name.as_deref().unwrap_or_default();
        let url = c.url("")?;
        let body = format!(
            "{{\"SourceText\":{},\"Source\":{},\"Target\":{},\"ProjectId\":0}}",
            json!(c.text),
            json!(c.source()),
            json!(c.target()),
        );
        let headers = tencent_tc3_headers(
            c.key("appId")?,
            c.key("apiSecret")?,
            &url,
            region,
            body.as_bytes(),
            OffsetDateTime::now_utc(),
        );
        let request = c
            .http
            .request(Method::POST, url)
            .header(header::CONTENT_TYPE, TENCENT_CONTENT_TYPE)
            .body(body);
        let value = checked_json(c, apply_headers(request, headers), |value| {
            let error = &value["Response"]["Error"];
            if error.is_null() {
                return None;
            }
            let code = code(&error["Code"]).unwrap_or_default();
            Some(match code.as_str() {
                code if code.starts_with("AuthFailure")
                    || code.starts_with("UnauthorizedOperation") =>
                {
                    ProviderError::Unauthorized(
                        "腾讯云翻译认证失败，请检查 SecretId、SecretKey 和服务权限".into(),
                    )
                }
                code if code == "LimitExceeded.LimitedAccessFrequency"
                    || code.starts_with("RequestLimitExceeded") =>
                {
                    ProviderError::status(429)
                }
                "FailedOperation.NoFreeAmount"
                | "FailedOperation.ServiceIsolate"
                | "LimitExceeded" => ProviderError::RateLimited(
                    "腾讯云翻译额度不足，请检查账户余额或使用额度".into(),
                ),
                "FailedOperation.UserNotRegistered" | "FailedOperation.StopUsing" => {
                    ProviderError::Unauthorized(
                        "腾讯云翻译服务未开通或已停用，请检查服务状态".into(),
                    )
                }
                "UnsupportedOperation.UnsupportedLanguage"
                | "UnsupportedOperation.UnsupportedSourceLanguage"
                | "UnsupportedOperation.UnSupportedTargetLanguage" => {
                    ProviderError::Validation("腾讯云翻译不支持所选语言，请更换语言后重试".into())
                }
                "UnsupportedOperation.TextTooLong" => ProviderError::status(413),
                code => vendor_failure("腾讯云翻译", Some(code)),
            })
        })
        .await?;
        Segment::read(
            &value["Response"],
            "TargetText",
            value["Response"]["Source"].as_str(),
        )
    }
}

pub(super) struct Baidu;

#[async_trait::async_trait]
impl TranslationAdapter for Baidu {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let id = c.key("appId")?;
        let salt = random_hex::<16>()?;
        let sign = baidu_sign(id, c.text, &salt, c.key("apiSecret")?);
        let request = c.form(
            "api/trans/vip/translate",
            &[
                ("q", c.text),
                ("from", &c.source()),
                ("to", &c.target()),
                ("appid", id),
                ("salt", &salt),
                ("sign", &sign),
            ],
        )?;
        let value = checked_json(c, request, |value| {
            Some(match code(&value["error_code"]).as_deref() {
                None | Some("0" | "52000") => return None,
                Some("54003" | "54005") => ProviderError::status(429),
                Some("52003" | "54001") => ProviderError::Unauthorized(
                    "百度翻译认证失败，请检查应用 ID、密钥和权限".into(),
                ),
                Some("54004") => {
                    ProviderError::Upstream(402, "百度翻译余额不足，请检查账户".into())
                }
                Some("52001") => ProviderError::status(504),
                _ => vendor_failure("百度翻译", None),
            })
        })
        .await?;
        let text = array(&value["trans_result"])?
            .iter()
            .map(|row| required_text(&row["dst"]))
            .collect::<Result<Vec<_>, _>>()?
            .join("\n");
        Ok(Segment::new(text, value["from"].as_str()))
    }
}

pub(super) struct Youdao;

#[async_trait::async_trait]
impl TranslationAdapter for Youdao {
    async fn translate(&self, c: &Context<'_>) -> Result<Segment, ProviderError> {
        let id = c.key("appId")?;
        let salt = random_hex::<16>()?;
        let now = OffsetDateTime::now_utc().unix_timestamp().to_string();
        let sign = youdao_v3_sign(id, c.text, &salt, &now, c.key("apiSecret")?);
        let request = c.form(
            "api",
            &[
                ("q", c.text),
                ("from", &c.source()),
                ("to", &c.target()),
                ("appKey", id),
                ("salt", &salt),
                ("curtime", &now),
                ("signType", "v3"),
                ("sign", &sign),
                ("strict", "true"),
            ],
        )?;
        let value = checked_json(c, request, |value| {
            Some(match code(&value["errorCode"]).as_deref() {
                None | Some("0") => return None,
                Some("108" | "202" | "203" | "405") => ProviderError::Unauthorized(
                    "有道翻译认证失败，请检查应用 ID、密钥和权限".into(),
                ),
                Some("411" | "412") => ProviderError::status(429),
                Some("401") => {
                    ProviderError::Upstream(402, "有道翻译账户余额不足，请检查账户".into())
                }
                Some("110") => ProviderError::Unauthorized(
                    "有道翻译应用尚未绑定服务，请在有道控制台检查配置".into(),
                ),
                Some("102") => {
                    ProviderError::Validation("有道翻译不支持所选语言，请更换语言".into())
                }
                Some("103") => ProviderError::status(413),
                _ => vendor_failure("有道翻译", None),
            })
        })
        .await?;
        if code(&value["errorCode"]).as_deref() != Some("0") {
            return Err(vendor_failure("有道翻译", None));
        }
        let text = array(&value["translation"])?
            .iter()
            .map(required_text)
            .collect::<Result<Vec<_>, _>>()?
            .join("\n");
        Ok(Segment::new(
            text,
            value["l"].as_str().and_then(|lang| lang.split('2').next()),
        ))
    }
}
