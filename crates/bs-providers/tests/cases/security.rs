use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bs_core::{ModuleBinding, ModuleId};
use bs_providers::{
    ModelDiscoveryService, ProviderError, TranslationHttpClient, http::MAX_RESPONSE_BYTES,
};
use reqwest::{Method, Url};
use serde_json::json;
use tokio::{io::AsyncWriteExt, net::TcpListener};

use crate::{
    KEY, KEY_FIELDS, MOCK_HOST, Mock, Reply, body, router,
    support::{TestEnvironment, read_request, translation},
};

#[tokio::test]
async fn router_blocks_recovered_modules_even_with_explicit_model_but_allows_probe() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let mock = Mock::start(move |request| {
        mock_calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(body(&request)["text"], "Hello");
        Reply::json(json!({"translation":"你好"}))
    })
    .await;
    let env = TestEnvironment::new(true);
    let router = router(&env, mock.client(&["https://translate.volcengine.com"]));
    let mut request = translation("volcengine-free", "explicit model", "auto", "zh-Hans");
    for module in ModuleBinding::MODULES {
        request.module_id = Some(module);
        assert!(
            matches!(router.translate(&request).await, Err(ProviderError::ConfirmationRequired(actual)) if actual == module)
        );
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let probe = router.test_connection("volcengine-free").await;
    assert_eq!(probe.sample_output.as_deref(), Some("你好"));
    assert!(probe.ok);
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    let mut binding = ModuleBinding::default_for(ModuleId::IoTranslate).unwrap();
    binding.translation_model_id = Some("volcengine-free".into());
    env.store.bind_module(binding, true).unwrap();
    let mut request = translation("ignored", "Hello", "auto", "zh-Hans");
    request.model_id = None;
    assert_eq!(
        router.translate(&request).await.unwrap().translated_text,
        "你好"
    );
}

#[tokio::test]
async fn router_rejects_secret_echoes_in_text_and_detection_and_preserves_chunk_whitespace() {
    let mock = Mock::start(|request| {
        let body = body(&request);
        if request.path == "/translate" {
            let text = body["q"].as_str().unwrap();
            return Reply::json(
                json!({"translatedText":"English","detectedLanguage":{"language":text}}),
            );
        }
        let text = body["messages"][1]["content"].as_str().unwrap();
        let translated = match text {
            "echo" => KEY,
            "Hello" => {
                return Reply::text(
                    429,
                    json!({"error":{"code":"insufficient_quota","message":KEY}}).to_string(),
                );
            }
            _ => " chunk ",
        };
        Reply::json(json!({"choices":[{"message":{"content":translated}}]}))
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&[MOCK_HOST]));
    for model in ["openai-compatible", "libretranslate"] {
        env.configure(
            model,
            |asset| {
                asset.endpoint = Some(MOCK_HOST.into());
                asset.remote_model_name = Some("mock".into());
            },
            KEY_FIELDS,
        );
    }
    for (model, text) in [("openai-compatible", "echo"), ("libretranslate", KEY)] {
        let error = router
            .translate(&translation(model, text, "auto", "en"))
            .await
            .unwrap_err();
        assert!(matches!(error, ProviderError::Upstream(502, _)));
        assert!(!error.to_string().contains(KEY));
    }
    let probe = router.test_connection("openai-compatible").await;
    assert!(!probe.ok);
    assert!(
        probe
            .error_message
            .is_some_and(|error| error.contains("额度") && !error.contains(KEY))
    );

    // Exercise both a forced split and a CRLF exactly at the next chunk's limit.
    let input = format!("  {}。{}\r\n\t尾  ", "中".repeat(4497), "文".repeat(8998));
    let result = router
        .translate(&translation("openai-compatible", &input, "zh-Hans", "en"))
        .await
        .unwrap();
    assert_eq!(result.translated_text, "  chunk chunk chunk\r\n\tchunk  ");
}

#[tokio::test]
async fn discovery_merges_loopback_names_and_uses_protocol_specific_headers() {
    let mock = Mock::start(|request| {
        assert_eq!(request.method, "GET");
        match request.path.as_str() {
            "/api/tags" => {
                assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
                Reply::json(json!({"models":[{"name":"ollama"},{"name":"z"},{"name":KEY},{"name":"bad\u{0000}name"}]}))
            }
            "/v1/models" if request.headers.contains_key("anthropic-version") => {
                assert_eq!(request.headers["anthropic-version"], "2023-06-01");
                assert_eq!(request.headers["x-api-key"], KEY);
                assert!(!request.headers.contains_key("authorization"));
                Reply::json(json!({"data":[{"id":"zeta"},{"id":"claude-vision"},{"id":"alpha"},{"id":KEY}]}))
            }
            "/v1/models" => {
                assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
                Reply::json(json!({"data":[{"id":"lm"},{"id":"z"}]}))
            }
            _ => panic!("unexpected discovery request"),
        }
    }).await;
    let discovery = ModelDiscoveryService::new(mock.client(&[MOCK_HOST]));
    let result = discovery
        .discover_local(&format!("{}/v1", mock.url), Some(KEY))
        .await;
    assert!(result.ok);
    assert_eq!(result.models, ["lm", "ollama", "z"]);
    let result = discovery
        .fetch_remote_models(MOCK_HOST, Some(KEY), true, true)
        .await;
    assert!(result.ok);
    assert_eq!(result.models, ["claude-vision", "alpha", "zeta"]);
    assert_eq!(
        result.endpoint.as_deref(),
        Some("https://provider.test/v1/")
    );
    for invalid in [
        format!("{MOCK_HOST}/{KEY}"),
        format!("{MOCK_HOST}/%66ixture-api-key"),
        format!("{MOCK_HOST}/bad\u{0085}endpoint"),
        "https://user:fixture-api-key@provider.test/v1".into(),
        format!("{MOCK_HOST}/?key={KEY}"),
    ] {
        let result = discovery
            .fetch_remote_models(&invalid, Some(KEY), false, false)
            .await;
        assert!(!result.ok);
        assert!(result.error.is_some_and(|error| !error.contains(KEY)));
    }
    assert!(!discovery.discover_local(MOCK_HOST, Some(KEY)).await.ok);
}

#[tokio::test]
async fn transport_rejects_redirects_and_streams_with_a_hard_response_limit() {
    let mock = Mock::start(|request| match request.path.as_str() {
        "/translator" => Reply::redirect("Location: https://elsewhere.invalid/translator\r\n"),
        "/first" => Reply::redirect("Location: /forbidden\r\n"),
        path => panic!("unexpected transport request {path}"),
    })
    .await;
    let http = mock.client(&["https://www.bing.com"]);
    let request = http
        .request(
            Method::GET,
            Url::parse(&format!("{}/first", mock.url)).unwrap(),
        )
        .bearer_auth(KEY);
    assert!(matches!(
        http.send_text(request).await,
        Err(ProviderError::Upstream(302, _))
    ));
    assert!(matches!(
        http.bing_translator_page().await,
        Err(ProviderError::Upstream(502, _))
    ));

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = Url::parse(&format!("http://{}/body", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..=(MAX_RESPONSE_BYTES / chunk.len()) {
            socket.write_all(b"10000\r\n").await.unwrap();
            if socket.write_all(&chunk).await.is_err() {
                return;
            }
            if socket.write_all(b"\r\n").await.is_err() {
                return;
            }
        }
    });
    let error = http
        .send_json(http.request(Method::GET, url))
        .await
        .unwrap_err();
    assert!(matches!(error, ProviderError::Upstream(502, _)));
    assert!(error.to_string().contains("4 MB"));
    server.abort();
}

#[tokio::test]
async fn transport_deadline_includes_streamed_body() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = Url::parse(&format!("http://{}/slow", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
    });
    let http = TranslationHttpClient::with_timeout(Duration::from_millis(100)).unwrap();
    assert!(matches!(
        http.send_json(http.request(Method::GET, url)).await,
        Err(ProviderError::Timeout(_))
    ));
    server.abort();
}
