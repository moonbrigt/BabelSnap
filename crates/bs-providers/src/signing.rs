use hmac::{Hmac, Mac};
use md5::Md5;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use reqwest::{RequestBuilder, Url};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, macros::format_description};
use url::Position;

use crate::ProviderError;

const RFC3986: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');
pub(crate) const ALIYUN_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";
pub(crate) const TENCENT_CONTENT_TYPE: &str = "application/json; charset=utf-8";
pub(crate) const VOLCENGINE_QUERY: &str = "Action=TranslateText&Version=2020-06-01";

pub(crate) fn escape(value: &str) -> String {
    utf8_percent_encode(value, RFC3986).to_string()
}

pub(crate) fn random_hex<const N: usize>() -> Result<String, ProviderError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)
        .map_err(|_| ProviderError::Upstream(502, "无法生成安全随机数，请稍后重试".into()))?;
    // Match Guid.NewGuid(): 32 lowercase hex digits with the UUID v4 bits.
    if N == 16 {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
    }
    Ok(hex::encode(bytes))
}

fn sha256(value: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(value))
}

fn hmac(key: &[u8], data: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC supports arbitrary key sizes");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().into()
}

type SigningHeaders = Vec<(&'static str, String)>;

fn canonical(path: &str, query: &str, mut headers: SigningHeaders, hash: &str) -> (String, String) {
    headers.sort_unstable_by_key(|(name, _)| *name);
    let names = headers
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(";");
    let mut fields = String::new();
    for (name, value) in headers {
        fields.push_str(name);
        fields.push(':');
        fields.push_str(value.trim());
        fields.push('\n');
    }
    (
        format!("POST\n{path}\n{query}\n{fields}\n{names}\n{hash}"),
        names,
    )
}

pub(crate) fn apply_headers(
    mut request: RequestBuilder,
    headers: SigningHeaders,
) -> RequestBuilder {
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request
}

pub fn tencent_tc3_headers(
    id: &str,
    secret: &str,
    url: &Url,
    region: &str,
    body: &[u8],
    now: OffsetDateTime,
) -> SigningHeaders {
    tencent_headers(
        id,
        secret,
        url,
        region,
        body,
        now,
        ("tmt", "TextTranslate", "2018-03-21"),
    )
}

pub(crate) fn tencent_headers(
    id: &str,
    secret: &str,
    url: &Url,
    region: &str,
    body: &[u8],
    now: OffsetDateTime,
    (service, action, version): (&str, &str, &str),
) -> SigningHeaders {
    let now = now.to_offset(time::UtcOffset::UTC);
    let date = now
        .format(format_description!("[year]-[month]-[day]"))
        .expect("valid date");
    let seconds = now.unix_timestamp();
    let host = &url[Position::BeforeHost..Position::AfterPort];
    let scope = format!("{date}/{service}/tc3_request");
    let algorithm = "TC3-HMAC-SHA256";
    let (request, signed) = canonical(
        url.path(),
        "",
        vec![
            ("content-type", TENCENT_CONTENT_TYPE.into()),
            ("host", host.into()),
        ],
        &sha256(body),
    );
    let date_key = hmac(format!("TC3{secret}").as_bytes(), &date);
    let key = hmac(&hmac(&date_key, service), "tc3_request");
    let signature = hex::encode(hmac(
        &key,
        &format!("{algorithm}\n{seconds}\n{scope}\n{}", sha256(request)),
    ));
    vec![
        ("host", host.into()),
        ("x-tc-action", action.into()),
        ("x-tc-version", version.into()),
        (
            "x-tc-region",
            if region.trim().is_empty() {
                "ap-beijing"
            } else {
                region.trim()
            }
            .into(),
        ),
        ("x-tc-timestamp", seconds.to_string()),
        (
            "authorization",
            format!(
                "{algorithm} Credential={id}/{scope}, SignedHeaders={signed}, Signature={signature}"
            ),
        ),
    ]
}

pub fn volcengine_v4_headers(
    id: &str,
    secret: &str,
    url: &Url,
    body: &[u8],
    now: OffsetDateTime,
) -> SigningHeaders {
    let date = now
        .to_offset(time::UtcOffset::UTC)
        .format(format_description!(
            "[year][month][day]T[hour][minute][second]Z"
        ))
        .expect("valid date");
    let scope_date = &date[..8];
    let scope = format!("{scope_date}/cn-north-1/translate/request");
    let host = &url[Position::BeforeHost..Position::AfterPort];
    let hash = sha256(body);
    let path = url
        .path()
        .split('/')
        .map(escape)
        .collect::<Vec<_>>()
        .join("/");
    let mut headers = vec![
        ("host", host.into()),
        ("x-content-sha256", hash.clone()),
        ("x-date", date.clone()),
    ];
    let mut signed_headers = headers.clone();
    signed_headers.push(("content-type", "application/json".into()));
    let (request, signed) = canonical(&path, VOLCENGINE_QUERY, signed_headers, &hash);
    let algorithm = "HMAC-SHA256";
    let key = hmac(
        &hmac(
            &hmac(&hmac(secret.as_bytes(), scope_date), "cn-north-1"),
            "translate",
        ),
        "request",
    );
    let signature = hex::encode(hmac(
        &key,
        &format!("{algorithm}\n{date}\n{scope}\n{}", sha256(request)),
    ));
    headers.push((
        "authorization",
        format!(
            "{algorithm} Credential={id}/{scope}, SignedHeaders={signed}, Signature={signature}"
        ),
    ));
    headers
}

pub fn aliyun_signed_request(
    id: &str,
    secret: &str,
    url: &Url,
    body: &[u8],
    now: OffsetDateTime,
    nonce: &str,
) -> SigningHeaders {
    aliyun_headers(
        id,
        secret,
        url,
        body,
        now,
        nonce,
        ("TranslateGeneral", "2018-10-12", ALIYUN_CONTENT_TYPE),
    )
}

pub(crate) fn aliyun_headers(
    id: &str,
    secret: &str,
    url: &Url,
    body: &[u8],
    now: OffsetDateTime,
    nonce: &str,
    (action, version, content_type): (&str, &str, &str),
) -> SigningHeaders {
    let date = now
        .to_offset(time::UtcOffset::UTC)
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second]Z"
        ))
        .expect("valid date");
    let host = &url[Position::BeforeHost..Position::AfterPort];
    let hash = sha256(body);
    let mut headers = vec![
        ("host", host.into()),
        ("x-acs-action", action.into()),
        ("x-acs-version", version.into()),
        ("x-acs-date", date),
        ("x-acs-signature-nonce", nonce.into()),
        ("x-acs-content-sha256", hash.clone()),
    ];
    let path = url
        .path()
        .split('/')
        .map(|part| escape(&percent_decode_str(part).decode_utf8_lossy()))
        .collect::<Vec<_>>()
        .join("/");
    let mut signed_headers = headers.clone();
    signed_headers.push(("content-type", content_type.into()));
    let (request, signed) = canonical(&path, "", signed_headers, &hash);
    let algorithm = "ACS3-HMAC-SHA256";
    let signature = hex::encode(hmac(
        secret.as_bytes(),
        &format!("{algorithm}\n{}", sha256(request)),
    ));
    headers.push((
        "authorization",
        format!("{algorithm} Credential={id},SignedHeaders={signed},Signature={signature}"),
    ));
    headers
}

pub fn baidu_sign(app_id: &str, query: &str, salt: &str, secret: &str) -> String {
    hex::encode(Md5::digest(format!("{app_id}{query}{salt}{secret}")))
}

pub fn youdao_v3_sign(
    app_key: &str,
    query: &str,
    salt: &str,
    curtime: &str,
    secret: &str,
) -> String {
    let units: Vec<u16> = query.encode_utf16().collect();
    let replace_unpaired = |slice: &[u16]| {
        char::decode_utf16(slice.iter().copied())
            .map(|ch| ch.unwrap_or('?'))
            .collect::<String>()
    };
    let input = if units.len() <= 20 {
        query.to_owned()
    } else {
        format!(
            "{}{}{}",
            replace_unpaired(&units[..10]),
            units.len(),
            replace_unpaired(&units[units.len() - 10..])
        )
    };
    sha256(format!("{app_key}{input}{salt}{curtime}{secret}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn authorization(headers: SigningHeaders) -> String {
        headers
            .into_iter()
            .find(|(name, _)| *name == "authorization")
            .unwrap()
            .1
    }

    #[test]
    fn tencent_matches_the_archived_tc3_vector() {
        let headers = tencent_tc3_headers(
            "fixture-tc3-id",
            "fixture-tc3-key",
            &Url::parse("https://tmt.tencentcloudapi.com/").unwrap(),
            "",
            br#"{"SourceText":"Hello","Source":"auto","Target":"zh-TW","ProjectId":0}"#,
            datetime!(2025-01-02 08:00 +08:00),
        );
        assert!(
            headers
                .iter()
                .any(|(name, value)| *name == "x-tc-region" && value == "ap-beijing")
        );
        assert_eq!(
            authorization(headers),
            concat!(
                "TC3-HMAC-SHA256 Credential=fixture-tc3-id/2025-01-02/tmt/tc3_request, ",
                "SignedHeaders=content-type;host, Signature=05e69eef54ff3ba701c1f4a00a53f898952aed7c8a2dab01d5860de560f29550",
            )
        );
    }

    #[test]
    fn aliyun_and_volcengine_sign_encoded_paths_with_distinct_canonical_rules() {
        // Fixed vectors cross-checked using Python hashlib/hmac and the archived canonical rules.
        let url = Url::parse("https://example.test:8443/translate/a%2Fb/").unwrap();
        let timestamp = datetime!(2024-02-03 04:05:06 UTC);
        let aliyun = aliyun_signed_request(
            "id",
            "fixture-signing-key",
            &url,
            b"{}",
            timestamp,
            "fixture-nonce",
        );
        assert_eq!(
            authorization(aliyun),
            concat!(
                "ACS3-HMAC-SHA256 Credential=id,",
                "SignedHeaders=content-type;host;x-acs-action;x-acs-content-sha256;x-acs-date;x-acs-signature-nonce;x-acs-version,",
                "Signature=7bdfad222b88e8d0b234e385c962e234b053520007f3ebfdba19516a6b7c26ab",
            )
        );
        let volc = volcengine_v4_headers("id", "fixture-signing-key", &url, b"{}", timestamp);
        assert_eq!(
            authorization(volc),
            concat!(
                "HMAC-SHA256 Credential=id/20240203/cn-north-1/translate/request, ",
                "SignedHeaders=content-type;host;x-content-sha256;x-date, ",
                "Signature=ae775bfa6eb52ecb1fdd1518fe4ee60b469de19fc8f3cca7691a84067c0592fe",
            )
        );
    }

    #[test]
    fn baidu_and_youdao_sign_utf8_and_match_surrogate_replacement() {
        assert_eq!(
            baidu_sign("id", "Hello", "盐", "secret"),
            "92f2709063fa0b22031c515937c16dc7"
        );
        // Both ten-unit cuts split surrogate pairs in this 31-unit query.
        assert_eq!(
            youdao_v3_sign(
                "id",
                "123456789🙂中中中中中中中中中🙂987654321",
                "salt",
                "123",
                "secret"
            ),
            "fdeb3628b378ff7dbe5b1365a614fbfc6ad225b3c993865225819cbf6796090e",
        );
    }
}
