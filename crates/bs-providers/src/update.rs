use bs_core::{APP_NAME, UPDATE_RELEASES_API_URL, is_newer_version, sanitize_release_url};
use reqwest::{Method, Url, header};
use serde_json::Value;

use crate::TranslationHttpClient;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate {
        current_version: String,
        latest_version: String,
    },
    UpdateAvailable {
        current_version: String,
        latest_version: String,
        release_url: String,
    },
    NoReleasePublished,
    Unavailable,
}

pub async fn check_latest_release(
    http: &TranslationHttpClient,
    current_version: &str,
) -> UpdateCheckOutcome {
    let Ok(url) = Url::parse(UPDATE_RELEASES_API_URL) else {
        return UpdateCheckOutcome::Unavailable;
    };
    let request = http
        .request(Method::GET, url)
        .header(header::USER_AGENT, format!("{APP_NAME}/{current_version}"))
        .header(header::ACCEPT, "application/vnd.github+json");
    let Ok(response) = http.send(request).await else {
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
    if release
        .get("draft")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return UpdateCheckOutcome::NoReleasePublished;
    }
    let Some(latest_version) = release
        .get("tag_name")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        return UpdateCheckOutcome::Unavailable;
    };
    let html_url = release.get("html_url").and_then(Value::as_str);
    match is_newer_version(current_version, &latest_version) {
        Some(true) => UpdateCheckOutcome::UpdateAvailable {
            current_version: current_version.to_owned(),
            latest_version,
            release_url: sanitize_release_url(html_url),
        },
        Some(false) => UpdateCheckOutcome::UpToDate {
            current_version: current_version.to_owned(),
            latest_version,
        },
        None => UpdateCheckOutcome::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn serve_once(status: &str, body: &str) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_owned();
        let body = body.to_owned();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn detects_newer_release_and_sanitizes_untrusted_urls() {
        let (mock, handle) = serve_once(
            "200 OK",
            r#"{"tag_name":"v2.1.0","html_url":"https://evil.example/bad"}"#,
        );
        let http = TranslationHttpClient::new()
            .unwrap()
            .with_origin_override("https://api.github.com", &mock)
            .unwrap();
        let result = check_latest_release(&http, "2.0.0-alpha.1").await;
        handle.join().unwrap();
        assert_eq!(
            result,
            UpdateCheckOutcome::UpdateAvailable {
                current_version: "2.0.0-alpha.1".into(),
                latest_version: "v2.1.0".into(),
                release_url: bs_core::UPDATE_RELEASES_PAGE_URL.into(),
            }
        );
    }

    #[tokio::test]
    async fn handles_up_to_date_and_404_no_release() {
        let (mock_ok, h1) = serve_once(
            "200 OK",
            r#"{"tag_name":"v2.0.0-alpha.1","html_url":"https://github.com/moonbrigt/BabelSnap/releases/tag/v2.0.0-alpha.1"}"#,
        );
        let http1 = TranslationHttpClient::new()
            .unwrap()
            .with_origin_override("https://api.github.com", &mock_ok)
            .unwrap();
        assert_eq!(
            check_latest_release(&http1, "2.0.0-alpha.1").await,
            UpdateCheckOutcome::UpToDate {
                current_version: "2.0.0-alpha.1".into(),
                latest_version: "v2.0.0-alpha.1".into(),
            }
        );
        h1.join().unwrap();

        let (mock_404, h2) = serve_once("404 Not Found", r#"{"message":"Not Found"}"#);
        let http2 = TranslationHttpClient::new()
            .unwrap()
            .with_origin_override("https://api.github.com", &mock_404)
            .unwrap();
        assert_eq!(
            check_latest_release(&http2, "2.0.0-alpha.1").await,
            UpdateCheckOutcome::NoReleasePublished
        );
        h2.join().unwrap();
    }
}
