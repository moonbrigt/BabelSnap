use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use bs_providers::signing::{
    aliyun_signed_request, baidu_sign, tencent_tc3_headers, volcengine_v4_headers, youdao_v3_sign,
};
use reqwest::Url;
use serde_json::json;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    APP_ID, KEY, KEY_FIELDS, MOCK_HOST, Mock, PAIR, Reply, SECRET, body, fields, router,
    support::{TestEnvironment, translation},
};

#[tokio::test]
async fn self_hosted_adapters_send_optional_credentials() {
    let mock = Mock::start(|request| {
        assert_eq!(request.method, "POST");
        let body = body(&request);
        match request.path.as_str() {
            "/deeplx/translate" => {
                assert_eq!(
                    body,
                    json!({"text":"Hello","source_lang":"AUTO","target_lang":"ZH"})
                );
                assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
                Reply::json(json!({"code":200,"data":"譯文","source_lang":"EN"}))
            }
            "/libre/translate" => {
                assert_eq!(
                    body,
                    json!({"q":"Hello","source":"auto","target":"zh","format":"text","api_key":KEY})
                );
                Reply::json(json!({"translatedText":"譯文","detectedLanguage":{"language":"EN"}}))
            }
            "/mtran/translate" => {
                assert_eq!(body, json!({"from":"auto","to":"zh-Hant","text":"Hello"}));
                assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
                Reply::json(json!({"result":"譯文","from":"EN"}))
            }
            _ => panic!("unexpected local endpoint"),
        }
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&[]));
    for (provider, path, target) in [
        ("deeplx", "deeplx", "zh-Hant"),
        ("libretranslate", "libre", "zh-Hans"),
        ("mtranserver", "mtran", "zh-TW"),
    ] {
        env.configure(
            provider,
            |asset| asset.endpoint = Some(format!("{}/{path}", mock.url)),
            KEY_FIELDS,
        );
        let result = router
            .translate(&translation(provider, "Hello", "auto", target))
            .await
            .unwrap();
        assert_eq!(result.translated_text, "譯文");
        assert_eq!(result.detected_source_language, "EN");
    }
}

#[tokio::test]
async fn chat_deepl_niutrans_and_azure_use_v1_payloads() {
    let mock = Mock::start(|request| {
        assert_eq!(request.method, "POST");
        let body = body(&request);
        let prompt = "Translate the user's text from the detected language to zh-Hans. Return only the translation and preserve formatting.";
        match request.path.as_str() {
            "/v1/chat/completions" => {
                assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
                assert_eq!(body, json!({"model":"fixture-model","stream":false,
                    "messages":[{"role":"system","content":prompt},{"role":"user","content":"Hello"}]}));
                Reply::json(json!({"choices":[{"message":{"content":"你好"},"finish_reason":"stop"}]}))
            }
            "/v1/messages" => {
                assert_eq!(request.headers["x-api-key"], KEY);
                assert_eq!(request.headers["anthropic-version"], "2023-06-01");
                assert_eq!(body, json!({"model":"fixture-model","max_tokens":4096,"system":prompt,
                    "messages":[{"role":"user","content":"Hello"}]}));
                Reply::json(json!({"stop_reason":"end_turn","content":[{"type":"thinking","text":"ignore"},
                    {"type":"text","text":"你"},{"type":"text","text":"好"}]}))
            }
            "/v2/translate" => {
                assert_eq!(request.headers["authorization"], format!("DeepL-Auth-Key {KEY}"));
                assert_eq!(body, json!({"text":["Hello"],"target_lang":"ZH-HANS"}));
                Reply::json(json!({"translations":[{"text":"你好","detected_source_language":"en"}]}))
            }
            "/NiuTransServer/translation" => {
                assert_eq!(body, json!({"from":"auto","to":"zh","apikey":KEY,"src_text":"Hello"}));
                Reply::json(json!({"tgt_text":"你好","from":"en"}))
            }
            "/translate?api-version=3.0&to=zh-Hans" => {
                assert_eq!(request.headers["ocp-apim-subscription-key"], KEY);
                assert_eq!(request.headers["ocp-apim-subscription-region"], "eastasia");
                assert_eq!(body, json!([{"Text":"Hello"}]));
                Reply::json(json!([{"translations":[{"text":"你好"}],"detectedLanguage":{"language":"en"}}]))
            }
            _ => panic!("unexpected cloud endpoint"),
        }
    }).await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&[MOCK_HOST]));
    for provider in [
        "openai-compatible",
        "anthropic",
        "deepl",
        "niutrans",
        "azure-translator",
    ] {
        env.configure(
            provider,
            |asset| {
                asset.endpoint = Some(MOCK_HOST.into());
                asset.remote_model_name = Some(
                    if provider == "azure-translator" {
                        "eastasia"
                    } else {
                        "fixture-model"
                    }
                    .into(),
                );
            },
            KEY_FIELDS,
        );
        assert_eq!(
            router
                .translate(&translation(provider, "Hello", "auto", "zh-Hans"))
                .await
                .unwrap()
                .translated_text,
            "你好"
        );
    }
}

#[tokio::test]
async fn baidu_and_youdao_sign_forms_and_baidu_respects_utf8_budget() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let mock = Mock::start(move |request| {
        assert_eq!(request.method, "POST");
        let form = fields(request.body);
        assert_eq!(form["salt"].len(), 32);
        match request.path.as_str() {
            "/api/trans/vip/translate" => {
                mock_calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(form["from"], "jp");
                assert_eq!(form["to"], "cht");
                assert!(form["q"].len() <= 6000);
                assert_eq!(form["appid"], APP_ID);
                assert_eq!(
                    form["sign"],
                    baidu_sign(APP_ID, &form["q"], &form["salt"], SECRET)
                );
                Reply::json(json!({"from":"jp","trans_result":[{"dst":form["q"]}]}))
            }
            "/api" => {
                assert_eq!(form["appKey"], APP_ID);
                assert_eq!(form["from"], "zh-CHS");
                assert_eq!(form["to"], "zh-CHT");
                assert_eq!(form["signType"], "v3");
                assert_eq!(form["strict"], "true");
                assert!(form["curtime"].parse::<i64>().unwrap() > 0);
                assert_eq!(
                    form["sign"],
                    youdao_v3_sign(APP_ID, &form["q"], &form["salt"], &form["curtime"], SECRET)
                );
                Reply::json(json!({"errorCode":"0","translation":["譯","文"],"l":"zh-CHS2zh-CHT"}))
            }
            _ => panic!("unexpected signed form"),
        }
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&[MOCK_HOST]));
    for provider in ["baidu", "youdao"] {
        env.configure(
            provider,
            |asset| asset.endpoint = Some(MOCK_HOST.into()),
            PAIR,
        );
    }
    let input = "文".repeat(2001);
    assert_eq!(
        router
            .translate(&translation("baidu", &input, "ja", "zh-Hant"))
            .await
            .unwrap()
            .translated_text,
        input
    );
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    let result = router
        .translate(&translation(
            "youdao",
            &"中文".repeat(20),
            "zh-Hans",
            "zh-Hant",
        ))
        .await
        .unwrap();
    assert_eq!(result.translated_text, "譯\n文");
    assert_eq!(result.detected_source_language, "zh-CHS");
}

#[tokio::test]
async fn aliyun_volcengine_and_tencent_sign_the_wire_payload() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let mock = Mock::start(move |request| {
        assert_eq!(request.method, "POST");
        assert_eq!(request.headers["host"], "provider.test");
        let (headers, reply) = match request.path.as_str() {
            "/aliyun/" => {
                assert_eq!(request.headers["content-type"], "application/x-www-form-urlencoded");
                assert_eq!(request.body, b"FormatType=text&Scene=general&SourceLanguage=auto&SourceText=a%20b%2F%2B&TargetLanguage=zh-tw");
                let date = OffsetDateTime::parse(&request.headers["x-acs-date"], &Rfc3339).unwrap();
                (aliyun_signed_request(APP_ID, SECRET, &Url::parse(&format!("{MOCK_HOST}/aliyun/")).unwrap(),
                    &request.body, date, &request.headers["x-acs-signature-nonce"]),
                    json!({"Code":200,"Data":{"Translated":"譯文","DetectedLanguage":"en"}}))
            }
            "/volcengine/?Action=TranslateText&Version=2020-06-01" => {
                assert_eq!(request.headers["content-type"], "application/json");
                assert_eq!(body(&request), json!({"TargetLanguage":"zh-Hant","TextList":["Hello"]}));
                let date = &request.headers["x-date"];
                let iso = format!("{}-{}-{}T{}:{}:{}Z", &date[..4], &date[4..6], &date[6..8], &date[9..11], &date[11..13], &date[13..15]);
                (volcengine_v4_headers(APP_ID, SECRET, &Url::parse(&format!("{MOCK_HOST}/volcengine/")).unwrap(),
                    &request.body, OffsetDateTime::parse(&iso, &Rfc3339).unwrap()),
                    json!({"TranslationList":[{"Translation":"譯文","DetectedSourceLanguage":"en"}]}))
            }
            "/tencent/" => {
                mock_calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(request.headers["content-type"], "application/json; charset=utf-8");
                assert_eq!(request.headers["x-tc-region"], "ap-beijing");
                let body = body(&request);
                assert_eq!(body["Source"], "auto");
                assert_eq!(body["Target"], "zh-TW");
                assert_eq!(body["ProjectId"], 0);
                assert!(body["SourceText"].as_str().unwrap().len() <= 2000);
                let date = OffsetDateTime::from_unix_timestamp(request.headers["x-tc-timestamp"].parse().unwrap()).unwrap();
                (tencent_tc3_headers(APP_ID, SECRET, &Url::parse(&format!("{MOCK_HOST}/tencent/")).unwrap(),
                    "ap-beijing", &request.body, date),
                    json!({"Response":{"TargetText":body["SourceText"],"Source":"en"}}))
            }
            _ => panic!("unexpected signed endpoint"),
        };
        for (name, value) in headers {
            assert_eq!(request.headers[name], value);
        }
        Reply::json(reply)
    }).await;
    let env = TestEnvironment::new(false);
    let router = router(&env, mock.client(&[MOCK_HOST]));
    for (provider, path) in [
        ("aliyun", "aliyun"),
        ("volcengine", "volcengine"),
        ("tencent-tmt", "tencent"),
    ] {
        env.configure(
            provider,
            |asset| asset.endpoint = Some(format!("{MOCK_HOST}/{path}")),
            PAIR,
        );
    }
    let input = "文".repeat(701);
    for (provider, text, expected) in [
        ("aliyun", "a b/+", "譯文"),
        ("volcengine", "Hello", "譯文"),
        ("tencent-tmt", input.as_str(), input.as_str()),
    ] {
        let result = router
            .translate(&translation(provider, text, "auto", "zh-Hant"))
            .await
            .unwrap();
        assert_eq!(result.translated_text, expected);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}
