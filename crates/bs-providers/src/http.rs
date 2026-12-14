use std::{collections::HashMap, time::Duration};

use bs_core::validate_endpoint_url;
use bs_platform::diagnostics::{Stage, Trace};
use reqwest::{Client, Method, RequestBuilder, Response, Url, header, redirect::Policy};
use serde_json::Value;

use crate::ProviderError;

pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const DESKTOP_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

pub struct TranslationHttpClient {
    client: Client,
    loopback: Client,
    origin_overrides: HashMap<String, Url>,
}

// Unscoped support traffic (such as model discovery) has no translation
// request. Do not emit unrelated trace IDs for the headers and body.
fn request_trace() -> Trace {
    crate::REQUEST_TRACE
        .try_with(|&trace| trace)
        .unwrap_or_default()
}

impl TranslationHttpClient {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_timeout(Duration::from_secs(30))
    }

    pub fn with_timeout(timeout: Duration) -> Result<Self, ProviderError> {
        let builder = || {
            Client::builder()
                .redirect(Policy::none())
                .referer(false)
                .connect_timeout(Duration::from_secs(5))
                .timeout(timeout)
        };
        Ok(Self {
            client: builder().build().map_err(ProviderError::http)?,
            loopback: builder().no_proxy().build().map_err(ProviderError::http)?,
            origin_overrides: HashMap::new(),
        })
    }

    /// Route a fixed upstream origin to a loopback mock, retaining its request path and query.
    #[doc(hidden)]
    pub fn with_origin_override(
        mut self,
        upstream: &str,
        mock: &str,
    ) -> Result<Self, ProviderError> {
        let upstream = base_url(upstream, false)?;
        let mock = base_url(mock, true)?;
        self.origin_overrides
            .insert(upstream.origin().ascii_serialization(), mock);
        Ok(self)
    }

    pub fn request(&self, method: Method, url: Url) -> RequestBuilder {
        let client = if is_loopback(&url) {
            &self.loopback
        } else {
            &self.client
        };
        client.request(method, url)
    }

    pub(crate) async fn send(&self, request: RequestBuilder) -> Result<Response, ProviderError> {
        let mut request = request.build().map_err(ProviderError::http)?;
        if let Some(mock) = self
            .origin_overrides
            .get(&request.url().origin().ascii_serialization())
        {
            let mut url = mock.clone();
            url.set_path(request.url().path());
            url.set_query(request.url().query());
            *request.url_mut() = url;
        }
        let client = if is_loopback(request.url()) {
            &self.loopback
        } else {
            &self.client
        };
        let trace = request_trace();
        trace.step(Stage::NetworkRequest);
        // This boundary is response headers (or transport error). Reading and
        // validating the body remains part of the adapter's end-to-end time.
        let response = client.execute(request).await;
        trace.step(Stage::NetworkResponse);
        response.map_err(ProviderError::http)
    }

    pub async fn send_text(&self, request: RequestBuilder) -> Result<String, ProviderError> {
        let response = self.send(request).await?;
        check_status(&response)?;
        body_text(response).await
    }

    pub async fn send_json(&self, request: RequestBuilder) -> Result<Value, ProviderError> {
        self.send_json_with_failure_reader(request, |_| None).await
    }

    /// A failure reader maps recognized vendor codes to fixed local diagnostics.
    pub async fn send_json_with_failure_reader(
        &self,
        request: RequestBuilder,
        failure: impl FnOnce(&Value) -> Option<ProviderError>,
    ) -> Result<Value, ProviderError> {
        let response = self.send(request).await?;
        let status = response.status();
        let text = body_text(response).await?;
        let json = serde_json::from_str(&text);
        if status.is_success() {
            json.map_err(|_| ProviderError::malformed())
        } else {
            Err(json
                .ok()
                .as_ref()
                .and_then(failure)
                .unwrap_or_else(|| ProviderError::status(status.as_u16())))
        }
    }

    pub async fn bing_translator_page(&self) -> Result<(Url, String), ProviderError> {
        let mut url = fixed_url("https://www.bing.com/translator");
        for redirects in 0..=3 {
            let response = self
                .send(
                    self.request(Method::GET, url.clone())
                        .header(header::USER_AGENT, DESKTOP_USER_AGENT),
                )
                .await?;
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                url = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|location| url.join(location).ok())
                    .filter(|next| {
                        redirects < 3
                            && next.scheme() == "https"
                            && next.port().is_none()
                            && matches!(next.host_str(), Some("www.bing.com" | "cn.bing.com"))
                            && next.path() == "/translator"
                            && next.username().is_empty()
                            && next.password().is_none()
                            && next.fragment().is_none()
                    })
                    .ok_or_else(|| {
                        ProviderError::Upstream(502, "必应翻译页面跳转异常，请稍后重试".into())
                    })?;
                continue;
            }
            check_status(&response)?;
            return Ok((url, body_text(response).await?));
        }
        unreachable!("the last redirect is rejected")
    }
}

pub(crate) fn base_url(endpoint: &str, local_only: bool) -> Result<Url, ProviderError> {
    let endpoint = validate_endpoint_url(endpoint, local_only)?;
    Url::parse(&endpoint).map_err(|_| bs_core::CoreError::InvalidEndpoint.into())
}

pub(crate) fn fixed_url(url: &str) -> Url {
    Url::parse(url).expect("valid static service URL")
}

pub(crate) fn join_url(root: &Url, path: &str) -> Result<Url, ProviderError> {
    root.join(path)
        .map_err(|_| bs_core::CoreError::InvalidEndpoint.into())
}

fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

pub(crate) fn check_status(response: &Response) -> Result<(), ProviderError> {
    if response.status().is_success() {
        Ok(())
    } else {
        Err(ProviderError::status(response.status().as_u16()))
    }
}

async fn body_bytes(mut response: Response) -> Result<Vec<u8>, ProviderError> {
    let too_large = || ProviderError::Upstream(502, "服务响应超过 4 MB，请缩短文本后重试".into());
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(ProviderError::http)? {
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) async fn body_text(response: Response) -> Result<String, ProviderError> {
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok());
    let encoding = content_type
        .as_ref()
        .and_then(|value| value.get_param(mime::CHARSET))
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_str().as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    let bytes = body_bytes(response).await;
    request_trace().step(Stage::NetworkBody);
    let bytes = bytes?;
    Ok(encoding.decode(&bytes).0.into_owned())
}
