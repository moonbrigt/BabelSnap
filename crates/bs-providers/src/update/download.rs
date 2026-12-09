#[cfg(windows)]
use std::fs;
use std::path::{Path, PathBuf};

use bs_core::update::{ChecksumError, InstallKind};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::Release;
use crate::TranslationHttpClient;

#[cfg(windows)]
use {
    super::{IDLE_TIMEOUT, asset_response},
    bs_core::update::{MAX_UPDATE_BYTES, parse_sha256_manifest, verify_sha256},
    bs_platform::update::{UpdateAttempt, UpdateCache},
    reqwest::{Response, Url},
    sha2::{Digest, Sha256},
    tokio::io::AsyncWriteExt,
};

#[cfg(windows)]
const MANIFEST_LIMIT: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum DownloadProgress {
    Bytes(u64, Option<u64>),
    Verifying(u64),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum UpdateDownloadError {
    #[error("此版本没有可用的安装包或校验清单，请在浏览器查看发布页。")]
    MissingAsset,
    #[error("更新下载地址未通过安全检查，请在浏览器查看发布页。")]
    Untrusted,
    #[error("无法下载更新，请检查网络后重试。")]
    Network,
    #[error("更新文件超过大小限制。")]
    TooLarge,
    #[error("无法写入私有更新缓存，请检查磁盘空间和本地用户目录权限。")]
    Storage,
    #[error("已取消下载。")]
    Cancelled,
    #[error(transparent)]
    Checksum(#[from] ChecksumError),
}

use UpdateDownloadError as Error;

pub struct VerifiedUpdate {
    #[cfg(windows)]
    attempt: UpdateAttempt,
    path: PathBuf,
    #[cfg(windows)]
    digest: [u8; 32],
}

impl VerifiedUpdate {
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(windows)]
    pub fn into_parts(self) -> (UpdateAttempt, [u8; 32]) {
        (self.attempt, self.digest)
    }
}

#[cfg(windows)]
pub async fn download_update(
    http: &TranslationHttpClient,
    release: &Release,
    kind: InstallKind,
    cancelled: CancellationToken,
    progress: impl FnMut(DownloadProgress),
) -> Result<VerifiedUpdate, Error> {
    let asset = match kind {
        InstallKind::Setup => release.setup.as_ref(),
        InstallKind::Portable => release.portable.as_ref(),
    }
    .ok_or(Error::MissingAsset)?;
    let manifest = release.manifest.as_ref().ok_or(Error::MissingAsset)?;
    let name = kind.asset_name(&release.tag);
    let expected = fetch_digest(http, manifest, &name, &cancelled).await?;
    let attempt = UpdateCache::user()
        .and_then(|cache| cache.new_attempt(&release.tag))
        .map_err(|_| Error::Storage)?;
    let path = attempt.package(kind);
    let part = attempt.directory().join(format!("{name}.part"));
    let mut response = asset_response(http, asset.clone(), &cancelled).await?;
    let total = response.content_length();
    if total.is_some_and(|size| size > MAX_UPDATE_BYTES) {
        return Err(Error::TooLarge);
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .await
        .map_err(|_| Error::Storage)?;
    let result = write_body(&mut response, &mut file, total, &cancelled, progress).await;
    // Let any already queued filesystem write finish and close the handle before cleanup.
    drop(file.into_std().await);
    verify_sha256(expected, result?)?;
    if cancelled.is_cancelled() {
        return Err(Error::Cancelled);
    }
    fs::rename(part, &path).map_err(|_| Error::Storage)?;
    Ok(VerifiedUpdate {
        attempt,
        path,
        digest: expected,
    })
}

#[cfg(not(windows))]
pub async fn download_update(
    _: &TranslationHttpClient,
    _: &Release,
    _: InstallKind,
    _: CancellationToken,
    _: impl FnMut(DownloadProgress),
) -> Result<VerifiedUpdate, Error> {
    Err(Error::MissingAsset)
}

#[cfg(windows)]
async fn fetch_digest(
    http: &TranslationHttpClient,
    manifest: &Url,
    name: &str,
    cancelled: &CancellationToken,
) -> Result<[u8; 32], Error> {
    let mut response = asset_response(http, manifest.clone(), cancelled).await?;
    let mut body = Vec::new();
    while let Some(chunk) = next_chunk(&mut response, cancelled).await? {
        if (body.len() + chunk.len()) as u64 > MANIFEST_LIMIT {
            return Err(Error::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    let text = std::str::from_utf8(&body).map_err(|_| ChecksumError::Malformed)?;
    Ok(parse_sha256_manifest(text)?.expected(name)?)
}

#[cfg(windows)]
async fn write_body(
    response: &mut Response,
    file: &mut tokio::fs::File,
    total: Option<u64>,
    cancelled: &CancellationToken,
    mut progress: impl FnMut(DownloadProgress),
) -> Result<[u8; 32], Error> {
    let (mut bytes, mut hasher) = (0, Sha256::new());
    progress(DownloadProgress::Bytes(bytes, total));
    while let Some(chunk) = next_chunk(response, cancelled).await? {
        bytes += chunk.len() as u64;
        if bytes > MAX_UPDATE_BYTES {
            return Err(Error::TooLarge);
        }
        file.write_all(&chunk).await.map_err(|_| Error::Storage)?;
        hasher.update(&*chunk);
        progress(DownloadProgress::Bytes(bytes, total));
    }
    file.sync_all().await.map_err(|_| Error::Storage)?;
    progress(DownloadProgress::Verifying(bytes));
    Ok(hasher.finalize().into())
}

#[cfg(windows)]
async fn next_chunk(
    response: &mut Response,
    cancelled: &CancellationToken,
) -> Result<Option<impl std::ops::Deref<Target = [u8]>>, Error> {
    tokio::select! {
        biased;
        _ = cancelled.cancelled() => Err(Error::Cancelled),
        chunk = tokio::time::timeout(IDLE_TIMEOUT, response.chunk()) => {
            chunk.map_err(|_| Error::Network)?.map_err(|_| Error::Network)
        }
    }
}
