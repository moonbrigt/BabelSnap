use crate::{
    Mock, Reply, body, fields, router,
    support::{TestEnvironment, translation},
};
use bs_core::{ModelKind, ProviderRegistry, registry::TRANSLATION_LANGUAGES};
use serde_json::json;

#[test]
fn every_translation_adapter_has_explicit_script_mapping_evidence() {
    let mut count = 0;
    for entry in ProviderRegistry::all()
        .iter()
        .filter(|d| d.kind == ModelKind::Translation)
    {
        let (simplified, traditional) = match entry.key {
            "google-free" | "mymemory-free" => ("zh-CN", "zh-TW"),
            "bing-free" => ("zh-hans", "zh-hant"),
            "volcengine-free" | "volcengine" | "libretranslate" => ("zh", "zh-Hant"),
            "yandex-free" => ("zh", "zh"),
            "deeplx" => ("ZH", "ZH"),
            "deepl" => ("ZH-HANS", "ZH-HANT"),
            "aliyun" => ("zh", "zh-tw"),
            "baidu" | "niutrans" => ("zh", "cht"),
            "tencent-tmt" => ("zh", "zh-TW"),
            "youdao" => ("zh-CHS", "zh-CHT"),
            // Youdao Free subsequently validates the pair in its form adapter.
            "youdao-free" | "openai-compatible" | "anthropic" | "local-gguf" | "mtranserver"
            | "azure-translator" => ("zh-Hans", "zh-Hant"),
            key => panic!("document the script mapping before registering {key}"),
        };
        assert_eq!(entry.wire_language("zh-Hans"), simplified);
        assert_eq!(entry.wire_language("zh-Hant"), traditional);
        count += 1;
    }
    assert_eq!(count, 20);
}

#[tokio::test]
async fn source_and_target_survive_auto_manual_and_shared_wire_codes() {
    let mock = Mock::start(|request| {
        let (source, target, input) = match request.path.as_str() {
            "/mtran/translate" | "/deeplx/translate" | "/crx/translate/v1/" => {
                let data = body(&request);
                let (src, dst) = match request.path.as_str() {
                    "/mtran/translate" => ("from", "to"),
                    "/deeplx/translate" => ("source_lang", "target_lang"),
                    _ => ("source_language", "target_language"),
                };
                (
                    data[src].as_str().unwrap().to_owned(),
                    data[dst].as_str().unwrap().to_owned(),
                    data["text"].as_str().unwrap().to_owned(),
                )
            }
            path => {
                assert!(path.starts_with("/api/v1/tr.json/translate?"));
                let direction = &fields(path.split_once('?').unwrap().1)["lang"];
                let (src, dst) = direction.split_once('-').unwrap_or(("auto", direction));
                (
                    src.to_string(),
                    dst.to_string(),
                    fields(&request.body)["text"].clone(),
                )
            }
        };
        // Synthetic output reports the actual protocol pair seen on loopback.
        let marker = format!("{source}/{target}/{input}");
        match request.path.as_str() {
            "/mtran/translate" => Reply::json(json!({"result":marker})),
            "/deeplx/translate" => Reply::json(json!({"code":200,"data":marker})),
            "/crx/translate/v1/" => {
                Reply::json(json!({"translation":marker,"base_resp":{"status_code":0}}))
            }
            _ => Reply::json(json!({"code":200,"text":[marker]})),
        }
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(
        &env,
        mock.client(&[
            "https://translate.volcengine.com",
            "https://translate.yandex.net",
        ]),
    );
    for (key, prefix) in [("mtranserver", "mtran"), ("deeplx", "deeplx")] {
        env.configure(
            key,
            |asset| asset.endpoint = Some(format!("{}/{prefix}", mock.url)),
            &[],
        );
    }
    for key in ["mtranserver", "deeplx", "volcengine-free", "yandex-free"] {
        let descriptor = ProviderRegistry::get(key).unwrap();
        for &target in &TRANSLATION_LANGUAGES[1..] {
            for source in ["auto", if target == "en" { "ja" } else { "en" }] {
                let input = "L01";
                let result = router
                    .translate(&translation(key, input, source, target))
                    .await
                    .unwrap();
                assert_eq!(result.target_language, target);
                assert_eq!(result.detected_source_language, source);
                assert_eq!(
                    result.translated_text,
                    format!(
                        "{}/{}/{input}",
                        descriptor.wire_language(source),
                        descriptor.wire_language(target)
                    )
                );
            }
        }
    }
}

#[tokio::test]
async fn echo_keeps_delimiters_whitespace_tokens_and_code_across_budgets() {
    let mock = Mock::start(|request| {
        if request.method == "POST" {
            let data = body(&request);
            let text = data["text"].as_str().unwrap();
            assert!(text.encode_utf16().count() <= 1500);
            return Reply::json(json!({"translation": text, "base_resp":{"status_code":0}}));
        }
        let (path, query) = request.path.split_once('?').unwrap();
        let text = fields(query)["q"].clone();
        if path == "/get" {
            assert!(text.len() <= 450);
            Reply::json(json!({"responseStatus":200, "responseData":{"translatedText":text}}))
        } else {
            assert_eq!(path, "/translate_a/t");
            assert!(text.encode_utf16().count() <= 1500);
            assert!(
                query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("q="))
                    .unwrap()
                    .len()
                    <= 7000
            );
            Reply::json(json!([[text, "zh-CN"]]))
        }
    })
    .await;
    let env = TestEnvironment::new(false);
    let router = router(
        &env,
        mock.client(&[
            "https://api.mymemory.translated.net",
            "https://translate.volcengine.com",
            "https://clients5.google.com",
            "https://translate.google.com",
            "https://translate.googleapis.com",
        ]),
    );
    for model in ["mymemory-free", "volcengine-free", "google-free"] {
        for (sample, text, target) in [
            ("S01", format!("{}。后续", "前".repeat(1499)), "en"),
            ("S02", format!("{}！下一条", "😀".repeat(749)), "ko"),
            (
                "S03",
                "  \r\n\r\n\tlet n = 12.5; {{name}} 42 MB https://example.org/p?a=1&b=2\r\n  "
                    .repeat(32),
                "de",
            ),
            ("S04", format!("\t{}？次！\n\n  ", "混".repeat(1750)), "ja"),
            (
                "S05",
                format!("\r\n{}\r\n{}", " ".repeat(1550), "😀".repeat(900)),
                "fr",
            ),
        ] {
            let result = router
                .translate(&translation(model, &text, "auto", target))
                .await
                .unwrap();
            assert!(
                result.translated_text == text,
                "{model}/{sample}: expected {} bytes, got {}",
                text.len(),
                result.translated_text.len()
            );
            assert_eq!(result.target_language, target);
        }
    }
}
