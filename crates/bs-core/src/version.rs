use std::cmp::Ordering;

pub const UPDATE_RELEASES_API_URL: &str =
    "https://api.github.com/repos/moonbrigt/BabelSnap/releases/latest";
pub const UPDATE_RELEASES_PAGE_URL: &str = "https://github.com/moonbrigt/BabelSnap/releases";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = without_v.split('+').next()?;
    let (core, pre_raw) = match without_build.split_once('-') {
        Some((core, pre)) if !pre.is_empty() => (core, Some(pre)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let mut pre = Vec::new();
    if let Some(pre_str) = pre_raw {
        for segment in pre_str.split('.') {
            if segment.is_empty()
                || !segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }
            if segment.bytes().all(|b| b.is_ascii_digit()) {
                pre.push(PreId::Numeric(segment.parse::<u64>().ok()?));
            } else {
                pre.push(PreId::AlphaNumeric(segment.to_owned()));
            }
        }
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn is_newer_version(current: &str, candidate: &str) -> Option<bool> {
    let current = parse_semver(current)?;
    let candidate = parse_semver(candidate)?;
    Some(candidate > current)
}

pub fn is_allowed_release_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed == UPDATE_RELEASES_PAGE_URL
        || (trimmed.starts_with("https://github.com/moonbrigt/BabelSnap/releases/")
            && !trimmed.bytes().any(|b| {
                b.is_ascii_control() || b.is_ascii_whitespace() || b == b'"' || b == b'\''
            }))
}

pub fn sanitize_release_url(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(url) if is_allowed_release_url(url) => url.to_owned(),
        _ => UPDATE_RELEASES_PAGE_URL.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_handles_prerelease_and_v_prefix() {
        assert_eq!(is_newer_version("2.0.0-alpha.1", "v2.0.0"), Some(true));
        assert_eq!(
            is_newer_version("2.0.0-alpha.1", "v2.0.0-alpha.2"),
            Some(true)
        );
        assert_eq!(
            is_newer_version("2.0.0-alpha.2", "v2.0.0-alpha.10"),
            Some(true)
        );
        assert_eq!(is_newer_version("2.0.0", "v2.0.0-alpha.9"), Some(false));
        assert_eq!(is_newer_version("2.0.0", "v2.0.0"), Some(false));
        assert_eq!(is_newer_version("2.0.0", "v2.0.1"), Some(true));
        assert_eq!(is_newer_version("2.0.0", "invalid"), None);
    }

    #[test]
    fn semver_ordering_distinguishes_newer_and_current_stable_tags() {
        assert_eq!(is_newer_version("0.1.0", "v0.2.0"), Some(true));
        assert_eq!(is_newer_version("0.1.0", "v0.1.0"), Some(false));
    }

    #[test]
    fn release_url_sanitizer_restricts_to_official_repo_releases() {
        assert_eq!(
            sanitize_release_url(Some(
                "https://github.com/moonbrigt/BabelSnap/releases/tag/v2.0.0"
            )),
            "https://github.com/moonbrigt/BabelSnap/releases/tag/v2.0.0"
        );
        assert_eq!(
            sanitize_release_url(Some("https://evil.example/payload.exe")),
            UPDATE_RELEASES_PAGE_URL
        );
        assert_eq!(
            sanitize_release_url(Some("file:///C:/Windows/System32/cmd.exe")),
            UPDATE_RELEASES_PAGE_URL
        );
        assert_eq!(
            sanitize_release_url(Some(
                "https://github.com/moonbrigt/BabelSnap/releases/tag/v2.0.0\nrm"
            )),
            UPDATE_RELEASES_PAGE_URL
        );
        assert_eq!(sanitize_release_url(None), UPDATE_RELEASES_PAGE_URL);
    }
}
