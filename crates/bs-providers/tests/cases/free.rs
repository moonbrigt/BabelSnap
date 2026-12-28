use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use bs_providers::{ProviderError, http::DESKTOP_USER_AGENT};
use serde_json::json;

use crate::{
    Mock, Reply, SECRET, body, fields, router,
    support::{TestEnvironment, translation},
};

#[tokio::test]
async fn volcengine_free_keeps_trailing_slash_and_sanitizes_vendor_failures() {
    let mock = Mock::start(|request| {
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("POST", "/crx/translate/v1/")
        );
        assert_eq!(request.headers["user-agent"], DESKTOP_USER_AGENT);
        let body = body(&request);
        assert_eq!(body["source_language"], "detect");
        assert_eq!(body["target_language"], "zh-Hant");
        let status = match body["text"].as_str().unwrap() {
            "quota" => -429,
            "size" => 413,
            "vendor" => 99,
            _ => 0,
        };
        Reply::json(json!({"translation":"譯文","detected_language":"en",
            "base_resp":{"status_code":status,"status_message":SECRET}}))
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&["https://translate.volcengine.com"]));
    let translate = async |text| {
        router
            .translate(&translation("volcengine-free", text, "auto", "zh-Hant"))
            .await
    };
    let result = translate("Hello").await.unwrap();
    assert_eq!(result.translated_text, "譯文");
    assert_eq!(result.detected_source_language, "en");
    assert!(matches!(
        translate("quota").await,
        Err(ProviderError::RateLimited(_))
    ));
    assert!(matches!(
        translate("size").await,
        Err(ProviderError::PayloadTooLarge(_))
    ));
    let error = translate("vendor").await.unwrap_err();
    assert!(matches!(error, ProviderError::Upstream(502, _)));
    assert!(!error.to_string().contains(SECRET));
}

#[tokio::test]
async fn youdao_free_language_pairs_and_html_entities() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let mock = Mock::start(move |request| {
        mock_calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.path, "/translate");
        assert_eq!(request.method, "POST");
        assert!(request.headers["user-agent"].contains("Android"));
        assert_eq!(request.headers["referer"], "https://m.youdao.com/translate");
        let form = fields(request.body);
        assert_eq!(form["type"], form["inputtext"]);
        Reply::text(200, "<ul id='translateResult'><li><b>A</b>&amp;&lt;&gt;&quot;&#39;</li><li>&#20013;&#x6587;</li></ul>")
    }).await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&["https://m.youdao.com"]));
    let cases = [
        ("auto", "zh", "AUTO2ZH_CN"),
        ("auto", "en", "ZH_CN2EN"),
        ("zh-CN", "en", "ZH_CN2EN"),
        ("zh-Hans", "ja", "ZH_CN2JA"),
        ("zh-TW", "ko", "ZH_CN2KR"),
        ("zh", "fr", "ZH_CN2FR"),
        ("zh", "ru", "ZH_CN2RU"),
        ("zh", "es", "ZH_CN2SP"),
        ("en", "zh", "EN2ZH_CN"),
        ("ja", "zh", "JA2ZH_CN"),
        ("ko", "zh", "KR2ZH_CN"),
        ("fr", "zh", "FR2ZH_CN"),
        ("ru", "zh", "RU2ZH_CN"),
        ("es", "zh", "SP2ZH_CN"),
        ("auto", "ja", "ZH_CN2JA"),
        ("auto", "ko", "ZH_CN2KR"),
        ("auto", "fr", "ZH_CN2FR"),
        ("auto", "ru", "ZH_CN2RU"),
        ("auto", "es", "ZH_CN2SP"),
    ];
    for (source, target, pair) in cases {
        let result = router
            .translate(&translation("youdao-free", pair, source, target))
            .await
            .unwrap();
        assert_eq!(result.translated_text, "A&<>\"'\n中文");
    }
    assert!(matches!(
        router
            .translate(&translation("youdao-free", "test", "ja", "en"))
            .await,
        Err(ProviderError::Validation(_))
    ));
    assert!(matches!(
        router
            .translate(&translation("youdao-free", "Hello", "en", "zh-Hant"))
            .await,
        Err(ProviderError::Validation(_))
    ));
    assert_eq!(calls.load(Ordering::Relaxed), cases.len());
}

#[tokio::test]
async fn mymemory_enforces_utf8_budget_and_recognizes_http_200_errors() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let mock = Mock::start(move |request| {
        mock_calls.fetch_add(1, Ordering::Relaxed);
        let (path, query) = request.path.split_once('?').unwrap();
        assert_eq!((request.method.as_str(), path), ("GET", "/get"));
        let query = fields(query);
        assert_eq!(query["langpair"], "autodetect|zh-TW");
        let text = &query["q"];
        assert!(text.len() <= 450);
        match text.as_str() {
            "quota" => Reply::json(json!({"quotaFinished":true})),
            "status" => Reply::json(json!({"responseStatus":"429"})),
            "warning" => Reply::json(json!({"responseData":{"translatedText":format!("MYMEMORY WARNING: {SECRET}")}})),
            "length" => Reply::json(json!({"responseData":{"translatedText":"QUERY LENGTH LIMIT"}})),
            "forbidden" => Reply::text(403, json!({"responseStatus":403,"responseDetails":SECRET}).to_string()),
            _ => Reply::json(json!({"responseStatus":200,"responseData":{"translatedText":text,"detectedLanguage":"autodetect"}})),
        }
    }).await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&["https://api.mymemory.translated.net"]));
    let input = "中字".repeat(200);
    let translate = async |text: &str| {
        router
            .translate(&translation("mymemory-free", text, "auto", "zh-Hant"))
            .await
    };
    let result = translate(&input).await.unwrap();
    assert_eq!(result.translated_text, input);
    assert_eq!(result.detected_source_language, "auto");
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    for text in ["quota", "status", "warning"] {
        let error = translate(text).await.unwrap_err();
        assert!(matches!(error, ProviderError::RateLimited(_)));
        assert!(!error.to_string().contains(SECRET));
    }
    assert!(matches!(
        translate("length").await,
        Err(ProviderError::PayloadTooLarge(_))
    ));
    let error = translate("forbidden").await.unwrap_err();
    assert!(matches!(error, ProviderError::Unauthorized(_)));
    assert!(!error.to_string().contains(SECRET));
}

#[tokio::test]
async fn bing_free_follows_market_redirect_and_refreshes_session_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let mock = Mock::start(move |request| {
        assert_eq!(request.headers["user-agent"], DESKTOP_USER_AGENT);
        let index = mock_calls.fetch_add(1, Ordering::Relaxed);
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/translator") => Reply::redirect("Location: https://cn.bing.com/translator?market=zh-cn\r\n"),
            ("GET", "/translator?market=zh-cn") => Reply::text(200, format!(
                "IG:\"abc\" data-iid=\"wrong\" <div id=\"rich_tta\" data-iid=\"correct.1\"> params_AbusePreventionHelper = [12345,\"token{index}\",60000]"
            )),
            ("POST", "/ttranslatev3?isVertical=1&IG=abc&IID=correct.1&SFX=1") => {
                let form = fields(request.body);
                assert_eq!(form["fromLang"], "auto-detect");
                assert_eq!(form["to"], "zh-Hant");
                assert_eq!(form["key"], "12345");
                assert_eq!(form["token"], if index < 4 { "token1" } else { "token5" });
                if index == 3 { Reply::text(401, SECRET) }
                else { Reply::json(json!([{"translations":[{"text":"譯文"}],"detectedLanguage":{"language":"en"}}])) }
            }
            _ => panic!("unexpected Bing request"),
        }
    }).await;
    let env = TestEnvironment::new(false);
    let router = router(
        &env,
        mock.client(&["https://www.bing.com", "https://cn.bing.com"]),
    );
    for _ in 0..3 {
        let result = router
            .translate(&translation("bing-free", "Hello", "auto", "zh-TW"))
            .await
            .unwrap();
        assert_eq!(result.translated_text, "譯文");
        assert_eq!(result.detected_source_language, "en");
    }
    // Two page loads, two market redirects, and four translation attempts.
    assert_eq!(calls.load(Ordering::Relaxed), 8);
}

#[tokio::test]
async fn yandex_free_guid_language_and_vendor_status() {
    let mock = Mock::start(|request| {
        let (path, query) = request.path.split_once('?').unwrap();
        assert_eq!(
            (request.method.as_str(), path),
            ("POST", "/api/v1/tr.json/translate")
        );
        let query = fields(query);
        let id = query["id"].strip_suffix("-0-0").unwrap();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(query["srv"], "android");
        assert_eq!(query["lang"], "zh");
        if fields(request.body)["text"] == "limit" {
            Reply::json(json!({"code":404,"message":SECRET}))
        } else {
            Reply::json(json!({"code":200,"lang":"en-zh","text":["译","文"]}))
        }
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&["https://translate.yandex.net"]));
    let result = router
        .translate(&translation("yandex-free", "text", "auto", "zh-Hant"))
        .await
        .unwrap();
    assert_eq!(result.translated_text, "译文");
    assert_eq!(result.detected_source_language, "en");
    assert!(matches!(
        router
            .translate(&translation("yandex-free", "limit", "auto", "zh-Hant"))
            .await,
        Err(ProviderError::RateLimited(_))
    ));
}

#[tokio::test]
async fn google_free_diagnostics_keep_response_timing_and_only_report_real_failures() {
    use bs_platform::diagnostics;
    use reqwest::Method;

    // Other provider tests deliberately exercise malformed responses in parallel.
    const CHILD: &str = "BS_GOOGLE_DIAGNOSTICS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return;
    }
    let env = TestEnvironment::new(false);
    let _session = diagnostics::start(&env.paths.data_root).unwrap();
    diagnostics::set_developer(&env.paths.data_root, true).unwrap();
    let mock = Mock::start(|request| match request.path.as_str() {
        "/healthy" => Reply::text(200, "ok"),
        "/error" => Reply::text(503, SECRET),
        "/redirect" => Reply::redirect("Location: /healthy\r\n"),
        path if path.ends_with("/releases/latest") => Reply::text(404, SECRET),
        "/malformed" => Reply::text(200, "{"),
        "/translator" => Reply::text(
            200,
            r#"IG:"abc" data-iid="alt.1" params_AbusePreventionHelper = [12345,"fixture",60000]"#,
        ),
        "/ttranslatev3?isVertical=1&IG=abc&IID=alt.1&SFX=1" => {
            Reply::json(json!([{"translations":[{"text":"two"}]}]))
        }
        path if path.starts_with("/translate_a/t?") => Reply::json(json!([["one", "en"]])),
        _ => panic!("unexpected request"),
    })
    .await;
    let http = mock.client(&[
        "https://clients5.google.com",
        "https://www.bing.com",
        "https://api.github.com",
    ]);
    let request =
        |path: &str| http.request(Method::GET, format!("{}{path}", mock.url).parse().unwrap());
    http.send_text(request("/healthy")).await.unwrap();
    assert!(
        !diagnostics::archive()
            .unwrap()
            .logs
            .contains("stage=Network")
    );

    let result = router(&env, http.clone())
        .translate(&translation("google-free", "first", "auto", "zh-Hans"))
        .await
        .unwrap();
    assert_eq!(result.translated_text, "one");
    let report = diagnostics::archive().unwrap();
    assert!(!report.logs.contains("stage=NetworkDecode"));
    assert!(!report.logs.contains("invalid_response"));
    assert!(report.errors.is_empty());
    let id = report
        .logs
        .lines()
        .find(|line| line.starts_with("translate "))
        .unwrap()
        .split_ascii_whitespace()
        .find(|field| field.starts_with("id="))
        .unwrap();
    let mut response = report.logs.lines().filter(|line| {
        line.contains("stage=NetworkResponse ")
            && line.split_ascii_whitespace().any(|field| field == id)
    });
    assert!(response.any(|line| line.starts_with("timing ") && line.contains("elapsed_us=")));
    assert!(response.any(|line| line.starts_with("diagnostic ") && line.contains("http=200 ")));

    // A valid Bing page can omit rich_tta and contain just the alternative IID.
    let bing = router(&env, http.clone())
        .translate(&translation("bing-free", "second", "auto", "zh-Hans"))
        .await
        .unwrap();
    assert_eq!(bing.translated_text, "two");
    let release = bs_providers::with_trace(
        diagnostics::Trace::start(),
        bs_providers::check_latest_release(&http, "0.1.0"),
    )
    .await;
    assert_eq!(
        release,
        bs_providers::UpdateCheckOutcome::NoReleasePublished
    );
    assert!(diagnostics::archive().unwrap().logs.contains("http=404 "));
    assert!(diagnostics::archive().unwrap().errors.is_empty());

    assert!(http.send_text(request("/redirect")).await.is_err());
    assert!(http.send_text(request("/error")).await.is_err());
    assert!(http.send_json(request("/malformed")).await.is_err());
    let errors = diagnostics::archive().unwrap().errors;
    assert!(errors.contains("http=302 "));
    assert!(errors.contains("http=503 "));
    assert_eq!(errors.matches("stage=NetworkDecode ").count(), 1);
    assert!(!errors.contains(SECRET));
}

#[tokio::test]
async fn google_free_falls_back_across_all_shapes_and_splits_encoded_queries() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let mock = Mock::start(move |request| {
        mock_calls.fetch_add(1, Ordering::Relaxed);
        let (path, raw) = request.path.split_once('?').unwrap();
        assert_eq!(request.method, "GET");
        assert!(
            raw.split('&')
                .find_map(|field| field.strip_prefix("q="))
                .unwrap()
                .len()
                <= 7000
        );
        let query = fields(raw);
        assert_eq!(query["sl"], "auto");
        assert_eq!(query["tl"], "zh-CN");
        let input = &query["q"];
        match query["client"].as_str() {
            "dict-chrome-ex" => {
                assert_eq!(path, "/translate_a/t");
                if input == "first" {
                    Reply::json(json!([["one", "en"]]))
                } else {
                    Reply::text(503, SECRET)
                }
            }
            "at" => {
                assert_eq!(path, "/translate_a/single");
                if input == "second" {
                    Reply::json(json!([[["two"]], null, "en"]))
                } else {
                    Reply::text(403, SECRET)
                }
            }
            "gtx" => {
                Reply::json(json!({"sentences":[{"trans":input},{"translit":"ignore"}],"src":"en"}))
            }
            _ => panic!("unexpected Google client"),
        }
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(
        &env,
        mock.client(&[
            "https://clients5.google.com",
            "https://translate.google.com",
            "https://translate.googleapis.com",
        ]),
    );
    for (input, expected) in [("first", "one"), ("second", "two")] {
        let result = router
            .translate(&translation("google-free", input, "auto", "zh-Hans"))
            .await
            .unwrap();
        assert_eq!(result.translated_text, expected);
        assert_eq!(result.detected_source_language, "en");
    }
    let text = "中".repeat(1500);
    let result = router
        .translate(&translation("google-free", &text, "auto", "zh-Hans"))
        .await
        .unwrap();
    assert_eq!(result.translated_text, text);
    assert_eq!(calls.load(Ordering::Relaxed), 9);
}
