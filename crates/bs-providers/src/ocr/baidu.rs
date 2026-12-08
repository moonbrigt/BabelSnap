use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bs_core::OcrLine;
use reqwest::{Method, Url};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::{ProviderError, TranslationHttpClient, http::join_url};

use super::{RemoteOcrContext, RemoteOcrEngine, array, code, confidence, line, rectangle, text};

#[derive(Default)]
pub(super) struct BaiduOcr {
    tokens: Mutex<HashMap<[u8; 32], Arc<Token>>>,
}

struct Token {
    value: Zeroizing<String>,
    expires: Instant,
}

impl BaiduOcr {
    async fn token(
        &self,
        http: &TranslationHttpClient,
        endpoint: &Url,
        c: &RemoteOcrContext<'_>,
        key: [u8; 32],
    ) -> Result<Arc<Token>, ProviderError> {
        let mut tokens = self.tokens.lock().await;
        let now = Instant::now();
        tokens.retain(|_, token| token.expires > now);
        if let Some(token) = tokens.get(&key) {
            return Ok(token.clone());
        }
        let mut url = join_url(endpoint, "oauth/2.0/token")?;
        url.query_pairs_mut().extend_pairs([
            ("grant_type", "client_credentials"),
            ("client_id", c.secrets["appId"].as_str()),
            ("client_secret", c.secrets["apiSecret"].as_str()),
        ]);
        let response = http.send_json(http.request(Method::POST, url)).await?;
        let value = response["access_token"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| failure("110"))?;
        let expires = response["expires_in"]
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(ProviderError::malformed)?;
        let ttl = expires.min(30 * 86400) - (expires / 2).min(300);
        let token = Arc::new(Token {
            value: Zeroizing::new(value.into()),
            expires: now + Duration::from_secs(ttl),
        });
        tokens.insert(key, token.clone());
        Ok(token)
    }
}

#[async_trait]
impl RemoteOcrEngine for BaiduOcr {
    async fn recognize(
        &self,
        http: &TranslationHttpClient,
        endpoint: &Url,
        c: &RemoteOcrContext<'_>,
    ) -> Result<Vec<OcrLine>, ProviderError> {
        let mut hash = Sha256::new();
        for field in [
            endpoint.as_str(),
            &c.secrets["appId"],
            &c.secrets["apiSecret"],
        ] {
            hash.update(field.len().to_be_bytes());
            hash.update(field.as_bytes());
        }
        let key = hash.finalize().into();
        let image = c.encoded();
        for attempt in 0..2 {
            let token = self.token(http, endpoint, c, key).await?;
            let mut url = join_url(endpoint, "rest/2.0/ocr/v1/accurate")?;
            url.query_pairs_mut()
                .append_pair("access_token", &token.value);
            let response = http
                .send_json_with_failure_reader(
                    http.request(Method::POST, url).form(&[("image", &image)]),
                    |error| {
                        code(&error["error_code"]).and_then(|code| {
                            matches!(code.as_str(), "110" | "111")
                                .then(|| ProviderError::Unauthorized("百度访问令牌已失效".into()))
                        })
                    },
                )
                .await;
            let expired = response.as_ref().is_ok_and(|json| {
                matches!(code(&json["error_code"]).as_deref(), Some("110" | "111"))
            }) || matches!(&response, Err(ProviderError::Unauthorized(message)) if message == "百度访问令牌已失效");
            if expired {
                let mut tokens = self.tokens.lock().await;
                if tokens
                    .get(&key)
                    .is_some_and(|cached| Arc::ptr_eq(cached, &token))
                {
                    tokens.remove(&key);
                }
                if attempt == 0 {
                    continue;
                }
                return Err(failure("110"));
            }
            let response = response?;
            if let Some(code) = code(&response["error_code"]).filter(|code| code != "0") {
                return Err(failure(&code));
            }
            let lines = array(&response["words_result"])?
                .iter()
                .map(|item| {
                    Ok(line(
                        text(&item["words"])?,
                        rectangle(&item["location"], ["left", "top", "width", "height"])?,
                        confidence(&item["probability"]["average"], 1.0),
                    ))
                })
                .collect::<Result<_, ProviderError>>()?;
            return c.finish(lines, Some(&token.value));
        }
        unreachable!("second recognition attempt returns")
    }
}

fn failure(code: &str) -> ProviderError {
    match code {
        "6" | "110" | "111" => {
            ProviderError::Unauthorized("百度 OCR 认证失败，请检查凭据和服务权限".into())
        }
        "4" | "17" | "18" | "19" => {
            ProviderError::RateLimited("百度 OCR 请求过于频繁或额度不足".into())
        }
        "216201" | "216202" | "216203" => {
            ProviderError::Validation("百度 OCR 无法读取图片，请检查图片格式和尺寸".into())
        }
        _ => super::vendor_failure("百度", None),
    }
}
