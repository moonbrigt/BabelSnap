mod download;

pub use download::{DownloadProgress, UpdateDownloadError, VerifiedUpdate, download_update};

#[cfg(any(windows, test))]
use std::time::Duration;

use bs_core::update::{
    InstallKind, MANIFEST_NAME, format_release_notes, is_trusted_asset_url, valid_update_tag,
};
use bs_core::{
    APP_NAME, UPDATE_RELEASES_API_URL, UPDATE_RELEASES_PAGE_URL, is_newer_version,
    sanitize_release_url,
};
use reqwest::{Method, Url, header};
use serde_json::Value;
#[cfg(any(windows, test))]
use {reqwest::Response, tokio_util::sync::CancellationToken};

use crate::TranslationHttpClient;

#[cfg(any(windows, test))]
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub page: String,
    pub notes: String,
    setup: Option<Url>,
    portable: Option<Url>,
    manifest: Option<Url>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    Available(Box<Release>),
    NoReleasePublished,
    Unavailable,
}

pub async fn check_latest_release(
    http: &TranslationHttpClient,
    current_version: &str,
) -> UpdateCheckOutcome {
    let url = Url::parse(UPDATE_RELEASES_API_URL).expect("fixed release API URL");
    let request = http
        .request(Method::GET, url)
        .header(header::USER_AGENT, format!("{APP_NAME}/{current_version}"))
        .header(header::ACCEPT, "application/vnd.github+json");
    let Ok(response) = http.send_accepting(request, &[404]).await else {
        return UpdateCheckOutcome::Unavailable;
    };
    if response.status().as_u16() == 404 {
        return UpdateCheckOutcome::NoReleasePublished;
    }
    if !response.status().is_success() {
        return UpdateCheckOutcome::Unavailable;
    }
    let Ok(body) = crate::http::body_text(response).await else {
        return UpdateCheckOutcome::Unavailable;
    };
    let Ok(release) = serde_json::from_str::<Value>(&body) else {
        return UpdateCheckOutcome::Unavailable;
    };
    if ["draft", "prerelease"]
        .iter()
        .any(|key| release[key].as_bool() == Some(true))
    {
        return UpdateCheckOutcome::NoReleasePublished;
    }
    let Some(tag) = release["tag_name"]
        .as_str()
        .filter(|tag| valid_update_tag(tag))
    else {
        return UpdateCheckOutcome::Unavailable;
    };
    match is_newer_version(current_version, tag) {
        Some(true) => UpdateCheckOutcome::Available(Box::new(Release {
            tag: tag.into(),
            page: sanitize_release_url(release["html_url"].as_str()),
            notes: format_release_notes(release["body"].as_str().unwrap_or_default()),
            setup: asset(&release, tag, &InstallKind::Setup.asset_name(tag)),
            portable: asset(&release, tag, &InstallKind::Portable.asset_name(tag)),
            manifest: asset(&release, tag, MANIFEST_NAME),
        })),
        Some(false) => UpdateCheckOutcome::UpToDate,
        None => UpdateCheckOutcome::Unavailable,
    }
}

fn asset(release: &Value, tag: &str, name: &str) -> Option<Url> {
    let mut assets = release["assets"]
        .as_array()?
        .iter()
        .filter(|asset| asset["name"].as_str() == Some(name));
    let url = Url::parse(assets.next()?["browser_download_url"].as_str()?).ok()?;
    let official = format!("{UPDATE_RELEASES_PAGE_URL}/download/{tag}/{name}");
    (assets.next().is_none()
        && is_trusted_asset_url(&url)
        && (url.host_str() != Some("github.com") || url.as_str() == official))
        .then_some(url)
}

#[cfg(any(windows, test))]
async fn asset_response(
    http: &TranslationHttpClient,
    mut url: Url,
    cancelled: &CancellationToken,
) -> Result<Response, UpdateDownloadError> {
    use crate::http::FOLLOWED_REDIRECTS;
    use UpdateDownloadError as Error;
    for _ in 0..=5 {
        if !is_trusted_asset_url(&url) {
            return Err(Error::Untrusted);
        }
        let request = http
            .request(Method::GET, url.clone())
            .header(header::USER_AGENT, APP_NAME)
            .timeout(Duration::from_secs(20 * 60));
        let response = tokio::select! {
            biased;
            _ = cancelled.cancelled() => return Err(Error::Cancelled),
            response = tokio::time::timeout(IDLE_TIMEOUT, http.send_accepting(request, FOLLOWED_REDIRECTS)) => {
                response.map_err(|_| Error::Network)?.map_err(|_| Error::Network)?
            }
        };
        if response.status().is_success() {
            return Ok(response);
        }
        if !FOLLOWED_REDIRECTS.contains(&response.status().as_u16()) {
            return Err(Error::Network);
        }
        url = response
            .headers()
            .get(header::LOCATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|next| url.join(next).ok())
            .ok_or(Error::Untrusted)?;
    }
    Err(Error::Untrusted)
}

#[cfg(test)]
mod tests;
