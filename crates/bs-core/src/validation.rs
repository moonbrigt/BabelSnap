use std::collections::BTreeMap;

use url::Url;

use crate::CoreError;

pub fn validate_endpoint_url(endpoint: &str, local_only: bool) -> Result<String, CoreError> {
    if endpoint.trim() != endpoint
        || endpoint
            .bytes()
            .any(|byte| byte.is_ascii_control() || b"?;#\\\"".contains(&byte))
        || endpoint
            .as_bytes()
            .windows(3)
            .any(|part| part.eq_ignore_ascii_case(b"%3b"))
    {
        return Err(CoreError::InvalidEndpoint);
    }
    let (_, hier_part) = endpoint
        .split_once("://")
        .ok_or(CoreError::InvalidEndpoint)?;
    let authority = hier_part.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(CoreError::InvalidEndpoint);
    }

    let mut url = Url::parse(endpoint).map_err(|_| CoreError::InvalidEndpoint)?;
    let host = url.host_str().ok_or(CoreError::InvalidEndpoint)?;
    // Check the input authority too. WHATWG parsing accepts alternate IPv4 spellings.
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "[::1]")
        && authority
            .get(..host.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(host))
        && matches!(authority.as_bytes().get(host.len()), None | Some(b':'));
    if !matches!(url.scheme(), "https" | "http")
        || ((local_only || url.scheme() == "http") && !loopback)
    {
        return Err(CoreError::InvalidEndpoint);
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url.into())
}

pub fn contains_secret(
    secrets: &BTreeMap<String, String>,
    text: &str,
    extra: Option<&str>,
) -> bool {
    secrets.iter().any(|(key, value)| {
        !value.is_empty()
            && (matches!(key.as_str(), "apiKey" | "apiSecret")
                || value.encode_utf16().take(8).count() == 8)
            && (text.contains(value) || extra.is_some_and(|other| other.contains(value)))
    })
}
