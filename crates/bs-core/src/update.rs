use std::collections::BTreeMap;

use thiserror::Error;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    Setup,
    Portable,
}

impl InstallKind {
    pub fn asset_name(self, tag: &str) -> String {
        match self {
            Self::Setup => format!("BabelSnap-Setup-{tag}-x64.exe"),
            Self::Portable => format!("BabelSnap-{tag}-windows-x64.zip"),
        }
    }
}

pub const MANIFEST_NAME: &str = "SHA256SUMS.txt";
pub const MAX_UPDATE_BYTES: u64 = 256 * 1024 * 1024;

pub fn valid_update_tag(tag: &str) -> bool {
    tag.starts_with('v')
        && tag.len() <= 80
        && !tag.ends_with('.')
        && !tag.contains("..")
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        && crate::parse_semver(tag).is_some()
}

pub fn show_background_update(settings: &crate::GeneralSettings, tag: &str) -> bool {
    settings.auto_check_updates && settings.ignored_update_version.as_deref() != Some(tag)
}

pub fn is_trusted_asset_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ChecksumError {
    #[error("更新校验清单格式无效。")]
    Malformed,
    #[error("更新校验清单缺少所需安装包。")]
    Missing,
    #[error("SHA-256 校验失败，已丢弃下载文件。请重试。")]
    Mismatch,
}

pub struct Sha256Manifest(BTreeMap<String, [u8; 32]>);

pub fn parse_sha256_manifest(text: &str) -> Result<Sha256Manifest, ChecksumError> {
    let mut entries = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let (hex, name) = line
            .split_once(char::is_whitespace)
            .ok_or(ChecksumError::Malformed)?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ChecksumError::Malformed);
        }
        let mut hash = [0; 32];
        for (i, byte) in hash.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
                .map_err(|_| ChecksumError::Malformed)?;
        }
        if name.is_empty()
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
            || entries.insert(name.to_owned(), hash).is_some()
        {
            return Err(ChecksumError::Malformed);
        }
    }
    if entries.is_empty() {
        return Err(ChecksumError::Malformed);
    }
    Ok(Sha256Manifest(entries))
}

impl Sha256Manifest {
    pub fn expected(&self, filename: &str) -> Result<[u8; 32], ChecksumError> {
        self.0.get(filename).copied().ok_or(ChecksumError::Missing)
    }
}

pub fn verify_sha256(expected: [u8; 32], actual: [u8; 32]) -> Result<(), ChecksumError> {
    (expected == actual)
        .then_some(())
        .ok_or(ChecksumError::Mismatch)
}

pub fn format_release_notes(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines().take(180) {
        let line = line.trim().trim_start_matches('#').trim_start();
        if line.starts_with("```") {
            continue;
        }
        let bullet = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
        if bullet.is_some() {
            out.push_str("• ");
        }
        // Slint renders this as plain text. Strip control characters and bidi overrides.
        out.extend(
            bullet
                .unwrap_or(line)
                .replace("**", "")
                .chars()
                .filter(|&c| visible(c) && c != '`')
                .take(600),
        );
        out.push('\n');
    }
    let mut clipped: String = out.trim().chars().take(6000).collect();
    if out.trim().chars().count() > 6000 || body.lines().nth(180).is_some() {
        clipped.push_str("\n…");
    }
    clipped
}

fn visible(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
