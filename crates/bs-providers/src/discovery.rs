use std::{collections::BTreeSet, sync::Arc};

use reqwest::{Method, Url};
use serde_json::Value;

use crate::{
    ProviderError, TranslationHttpClient,
    adapters::{anthropic_headers, bearer},
    http::{base_url, join_url},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteModelsResult {
    pub ok: bool,
    pub endpoint: Option<String>,
    pub models: Vec<String>,
    pub error: Option<String>,
}

pub struct ModelDiscoveryService {
    http: Arc<TranslationHttpClient>,
}

impl ModelDiscoveryService {
    pub fn new(http: Arc<TranslationHttpClient>) -> Self {
        Self { http }
    }

    pub async fn discover_local(&self, base: &str, api_key: Option<&str>) -> RemoteModelsResult {
        let result = async {
            let mut root = checked_base(base, api_key, true)?;
            let path = root.path().trim_end_matches('/');
            if path.to_ascii_lowercase().ends_with("/v1") {
                let path = format!("{}/", &path[..path.len() - 3]);
                root.set_path(&path);
            }
            let base = &root;
            let fetch = |path, array, field| async move {
                let request = self.http.request(Method::GET, join_url(base, path)?);
                let value = self.http.send_json(bearer(request, api_key)).await?;
                names(&value, array, field, api_key)
            };
            let (ollama, openai) = tokio::join!(
                fetch("api/tags", "models", "name"),
                fetch("v1/models", "data", "id")
            );
            let mut models = BTreeSet::new();
            match (ollama, openai) {
                (Err(_), Err(error)) => return Err(error),
                (Ok(ollama), Ok(openai)) => {
                    models.extend(ollama);
                    models.extend(openai);
                }
                (Ok(names), Err(_)) | (Err(_), Ok(names)) => models.extend(names),
            }
            Ok((root, models.into_iter().collect()))
        }
        .await;
        RemoteModelsResult::from_result(result)
    }

    pub async fn fetch_remote_models(
        &self,
        endpoint: &str,
        api_key: Option<&str>,
        is_ocr: bool,
        anthropic: bool,
    ) -> RemoteModelsResult {
        let result = async {
            let root = with_v1(checked_base(endpoint, api_key, false)?);
            let request = self.http.request(Method::GET, join_url(&root, "models")?);
            let request = if anthropic {
                anthropic_headers(request, api_key)
            } else {
                bearer(request, api_key)
            };
            let value = self.http.send_json(request).await?;
            let mut models = if value.get("data").is_some() {
                names(&value, "data", "id", api_key)?
            } else {
                names(&value, "models", "name", api_key)?
            };
            models.sort_unstable();
            models.dedup();
            if is_ocr {
                models.sort_by_key(|model| !likely_vision(model));
            }
            Ok((root, models))
        }
        .await;
        RemoteModelsResult::from_result(result)
    }
}

impl RemoteModelsResult {
    fn from_result(result: Result<(Url, Vec<String>), ProviderError>) -> Self {
        match result {
            Ok((root, models)) => Self {
                ok: true,
                endpoint: Some(root.into()),
                models,
                error: None,
            },
            Err(error) => Self {
                ok: false,
                endpoint: None,
                models: Vec::new(),
                error: Some(error.to_string()),
            },
        }
    }
}

fn names(
    value: &Value,
    array: &str,
    field: &str,
    api_key: Option<&str>,
) -> Result<Vec<String>, ProviderError> {
    let key = api_key.filter(|key| !key.trim().is_empty());
    let rows = value[array]
        .as_array()
        .ok_or_else(ProviderError::malformed)?;
    Ok(rows
        .iter()
        .filter_map(|row| row[field].as_str())
        .map(str::trim)
        .filter(|name| {
            !name.is_empty()
                && !name.chars().any(char::is_control)
                && key.is_none_or(|key| !name.contains(key))
        })
        .map(str::to_owned)
        .collect())
}

fn likely_vision(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "gpt-4o", "gpt-4.1", "gpt-5", "vision", "vl", "gemini", "claude", "omni", "qvq",
    ]
    .iter()
    .any(|tag| name.contains(tag))
}

fn checked_base(endpoint: &str, key: Option<&str>, loopback: bool) -> Result<Url, ProviderError> {
    if endpoint.chars().any(char::is_control)
        || key.is_some_and(|key| {
            !key.trim().is_empty()
                && (key.chars().any(char::is_control)
                    || endpoint.contains(key)
                    || percent_encoding::percent_decode_str(endpoint)
                        .decode_utf8_lossy()
                        .contains(key))
        })
    {
        return Err(bs_core::CoreError::InvalidEndpoint.into());
    }
    base_url(endpoint, loopback)
}

pub(crate) fn remote_base(endpoint: &str, local: bool) -> Result<Url, ProviderError> {
    Ok(with_v1(base_url(endpoint, local)?))
}

fn with_v1(mut url: Url) -> Url {
    if url.path() == "/" {
        url.set_path("/v1/");
    }
    url
}
