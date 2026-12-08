use std::collections::{BTreeMap, BTreeSet};

use bs_core::*;

#[test]
fn labs_descriptions_use_neutral_copy_in_both_languages() {
    for feature in LabsCatalog::all() {
        for description in [feature.description_zh, feature.description_en] {
            let text = description.to_lowercase();
            for forbidden in [
                "微信",
                "wechat",
                "谷歌式",
                "google-style",
                "google style",
                "hex 风格",
                "hex-style",
            ] {
                assert!(!text.contains(forbidden), "{description}");
            }
        }
    }
}

#[test]
fn registry_and_archived_catalog_agree() {
    let models = ModelPoolCatalog::default_assets();
    let expected_ids = [
        "google-free",
        "bing-free",
        "volcengine-free",
        "youdao-free",
        "yandex-free",
        "mymemory-free",
        "deeplx",
        "libretranslate",
        "mtranserver",
        "local-qwen25-1.5b",
        "local-hymt-1.8b",
        "local-qwen25-3b",
        "openai-compatible",
        "deepl",
        "aliyun",
        "baidu",
        "volcengine",
        "youdao",
        "tencent-tmt",
        "niutrans",
        "azure-translator",
        "anthropic",
        "rapidocr-default",
        "rapidocr-v6-medium",
        "rapidocr-v5-server",
        "windows-native-ocr",
        "rapidocr-multilang",
        "cloud-vision-ocr",
        "baidu-ocr",
        "tencent-ocr",
        "aliyun-ocr",
        "youdao-ocr",
        "google-vision-ocr",
        "ocr-space",
    ];
    assert_eq!(
        models
            .iter()
            .map(|asset| asset.id.as_str())
            .collect::<Vec<_>>(),
        expected_ids
    );
    let providers = ProviderRegistry::all();
    assert_eq!(providers.len(), 32);
    assert_eq!(
        providers
            .iter()
            .filter(|p| p.kind == ModelKind::Translation)
            .count(),
        20
    );
    assert_eq!(
        providers
            .iter()
            .filter(|p| p.kind == ModelKind::Ocr)
            .count(),
        12
    );
    let keys: BTreeSet<_> = providers.iter().map(|provider| provider.key).collect();
    assert_eq!(keys.len(), providers.len());
    assert_eq!(
        models
            .iter()
            .map(|asset| asset.provider_key.as_str())
            .collect::<BTreeSet<_>>(),
        keys
    );
    for model in &models {
        assert!(model.is_built_in);
        assert_eq!(
            ProviderRegistry::get(&model.provider_key).unwrap().kind,
            model.kind
        );
        if let Some(download) = &model.download {
            assert_eq!(download.sha256.len(), 64);
            assert!(download.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert!(download.primary_url.ends_with(&download.file_name));
            assert!(
                download
                    .mirror_url
                    .as_ref()
                    .unwrap()
                    .ends_with(&download.file_name)
            );
            if model.provider_key == "local-gguf" {
                assert_eq!(
                    download
                        .primary_url
                        .replace("huggingface.co", "hf-mirror.com"),
                    *download.mirror_url.as_ref().unwrap()
                );
            }
        }
    }
    let pool = ModelPoolState::default();
    assert!(
        pool.asset("mymemory-free")
            .unwrap()
            .description
            .contains("5,000")
    );
    assert!(
        !pool
            .asset("tencent-tmt")
            .unwrap()
            .description
            .contains("免费")
    );
}

#[test]
fn credential_requirements_follow_provider_and_model_source() {
    let pool = ModelPoolState::default();
    let cloud = pool.asset("openai-compatible").unwrap();
    assert_eq!(ProviderRegistry::required_keys(cloud), ["apiKey"]);
    assert_eq!(
        ProviderRegistry::required_keys(pool.asset("tencent-tmt").unwrap()),
        ["appId", "apiSecret"]
    );
    let mut ollama = cloud.clone();
    ollama.source = ModelSource::LocalExternal;
    ollama.requires_api_key = false;
    assert!(ProviderRegistry::required_keys(&ollama).is_empty());
    for id in ["deeplx", "libretranslate", "mtranserver", "volcengine-free"] {
        assert!(
            ProviderRegistry::required_keys(pool.asset(id).unwrap()).is_empty(),
            "{id}"
        );
    }
    assert!(ProviderRegistry::is_configurable(&ollama));
    assert!(!ProviderRegistry::is_configurable(
        pool.asset("local-hymt-1.8b").unwrap()
    ));
    assert!(ProviderRegistry::allows_custom_instance(
        ModelKind::Translation,
        "openai-compatible"
    ));
    assert!(!ProviderRegistry::allows_custom_instance(
        ModelKind::Ocr,
        "openai-compatible"
    ));
    assert!(!ProviderRegistry::allows_custom_instance(
        ModelKind::Translation,
        "bing-free"
    ));
    assert_eq!(
        ProviderRegistry::get("anthropic").unwrap().default_endpoint,
        Some("https://api.anthropic.com/v1")
    );
}

#[test]
fn model_bindings_validate_and_removed_custom_models_revert_to_defaults() {
    let pool = ModelPoolState::default();
    assert_eq!(pool.bindings().len(), 3);
    for binding in pool.bindings().values() {
        assert_eq!(binding.translation_model_id, "volcengine-free");
        assert_eq!(
            binding.ocr_model_id.is_none(),
            binding.module_id == ModuleId::SelectionTranslate
        );
    }
    assert_eq!(
        pool.remove_custom_asset("rapidocr-default"),
        Err(CoreError::BuiltInModel)
    );
    let mut custom = pool.asset("openai-compatible").unwrap().clone();
    custom.id = "ollama-local".into();
    custom.is_built_in = false;
    let mut binding = ModuleBinding::default_for(ModuleId::Capture).unwrap();
    binding.translation_model_id = custom.id.clone();
    binding.target_language = "en".into();
    assert_eq!(
        pool.bind_module(binding.clone()),
        Err(CoreError::InvalidBinding)
    );
    let updated = pool
        .upsert_asset(custom)
        .unwrap()
        .bind_module(binding)
        .unwrap();
    let restored = updated.remove_custom_asset("ollama-local").unwrap();
    assert_eq!(
        restored.bindings()[&ModuleId::Capture].translation_model_id,
        "volcengine-free"
    );
    assert_eq!(
        restored.bindings()[&ModuleId::Capture].target_language,
        "en"
    );
    let mut invalid = ModuleBinding::default_for(ModuleId::SelectionTranslate).unwrap();
    invalid.ocr_model_id = Some("rapidocr-default".into());
    assert_eq!(pool.bind_module(invalid), Err(CoreError::InvalidBinding));
}

#[test]
fn general_settings_and_labs_use_platform_independent_defaults() {
    let mut settings = GeneralSettings::for_results_directory(if cfg!(windows) {
        std::path::PathBuf::from("C:/results")
    } else {
        std::path::PathBuf::from("/results")
    });
    assert_eq!(settings.validate().unwrap(), settings);
    assert_eq!(settings.ui_language, UiLanguage::ZhHans);
    assert_eq!(settings.history_retention, HistoryRetention::Hours24);
    assert_eq!(
        (
            settings.local_model_idle_unload_secs,
            settings.rapidocr_idle_unload_secs
        ),
        (60, 120)
    );
    settings.local_model_idle_unload_secs = 0;
    settings.rapidocr_idle_unload_secs = 3600;
    assert!(settings.validate().is_ok());
    settings.rapidocr_idle_unload_secs = 29;
    assert_eq!(settings.validate(), Err(CoreError::InvalidUnloadTimeout));
    assert_eq!(
        GeneralSettings::default().validate(),
        Err(CoreError::InvalidResultsDirectory)
    );
    let labs = LabsState::default();
    assert_eq!(
        LabsCatalog::all()
            .iter()
            .map(|feature| feature.sort_order)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    for feature in LabsCatalog::all() {
        assert_eq!(
            labs.is_enabled(feature.id),
            feature.id != ModuleId::Developer
        );
        assert!(!labs.with_toggle(feature.id, false).is_enabled(feature.id));
    }
    let partial: LabsState =
        serde_json::from_str(r#"{"enabled_by_feature":{"history":false}}"#).unwrap();
    assert!(!partial.is_enabled(ModuleId::History));
    assert!(partial.is_enabled(ModuleId::Capture));
    assert!(!partial.is_enabled(ModuleId::Developer));
}

#[test]
fn endpoint_rejects_injection_and_normalizes_allowed_origins() {
    for endpoint in [
        "https://a.test/v1?",
        "https://a.test/v1#",
        "https://a.test/v1;x",
        "https://a.test/v1%3bparam",
        "https://user@a.test/v1",
        "https://@a.test",
        "https://user:pass@a.test",
        "https://a.test\n",
        "https://a.\ttest",
        "https:///a.test",
        "https://a.test\\v1",
        "http://a.test",
        "http://127.1",
        "http://127.0.0.2",
        "http://[::ffff:127.0.0.1]",
        "file:///etc",
    ] {
        assert_eq!(
            validate_endpoint_url(endpoint, false),
            Err(CoreError::InvalidEndpoint),
            "{endpoint:?}"
        );
    }
    assert_eq!(
        validate_endpoint_url("https://EXAMPLE.test:443/v1", false).unwrap(),
        "https://example.test/v1/"
    );
    assert_eq!(
        validate_endpoint_url("https://example.test/%E4%B8%AD", false).unwrap(),
        "https://example.test/%E4%B8%AD/"
    );
    for endpoint in [
        "http://localhost:11434",
        "http://127.0.0.1:1234/v1",
        "http://[::1]:8989",
    ] {
        assert_eq!(
            validate_endpoint_url(endpoint, true).unwrap(),
            format!("{endpoint}/")
        );
    }
    assert_eq!(
        validate_endpoint_url("https://example.test", true),
        Err(CoreError::InvalidEndpoint)
    );
}

#[test]
fn credential_echo_guard_checks_text_and_extra() {
    let bag = BTreeMap::from([
        ("appId".into(), "1234567".into()),
        ("apiKey".into(), "xy".into()),
        ("apiSecret".into(), "".into()),
    ]);
    assert!(!contains_secret(&bag, "app 1234567", None));
    assert!(contains_secret(&bag, "response xy", None));
    assert!(contains_secret(&bag, "response", Some("input xy")));
    let bag = BTreeMap::from([("appId".into(), "12345678".into())]);
    assert!(contains_secret(&bag, "response", Some("input 12345678")));
}

#[test]
fn chunk_boundaries_are_selected_by_priority() {
    for (text, limit, first_chunk) in [
        ("aa\r\n\r\nbb\ncc dd", 10, "aa\r\n\r\n"),
        ("aa\nbb. cc dd", 9, "aa\n"),
        ("aa。bb cc dd", 7, "aa。"),
        ("aa.bb cc dd", 8, "aa.bb "),
        ("aa! bb cc dd", 8, "aa!"),
    ] {
        let chunks = split_for_translation(text, limit, ChunkBudgetKind::Characters).unwrap();
        assert_eq!(chunks[0].text, first_chunk);
        assert!(!chunks[0].forced);
        assert_eq!(
            chunks
                .into_iter()
                .map(|chunk| chunk.text)
                .collect::<String>(),
            text
        );
    }
    let chunks = split_for_translation("a😀\r\nb", 2, ChunkBudgetKind::Characters).unwrap();
    assert_eq!(
        chunks.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
        ["a", "😀", "\r\n", "b"]
    );
    assert!(chunks[0].forced);
    assert!(split_for_translation("\r\n", 1, ChunkBudgetKind::Utf8Bytes).is_err());
    assert!(split_for_translation("😀", 3, ChunkBudgetKind::Utf8Bytes).is_err());
}

#[test]
fn provider_budgets_cover_utf8_and_percent_encoding() {
    let mymemory = ProviderRegistry::get("mymemory-free").unwrap();
    let text = "中".repeat(151);
    let chunks = split_for_translation(&text, mymemory.chunk_limit, mymemory.chunk_budget).unwrap();
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| chunk.text.len())
            .collect::<Vec<_>>(),
        [450, 3]
    );
    let google = ProviderRegistry::get("google-free").unwrap();
    let text = "中".repeat(1500);
    let chunks = split_for_translation(&text, google.chunk_limit, google.chunk_budget).unwrap();
    assert_eq!(chunks[0].text.chars().count(), 777);
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| chunk.text.as_str())
            .collect::<String>(),
        text
    );
    let ascii = "a".repeat(1501);
    let chunks = split_for_translation(&ascii, google.chunk_limit, google.chunk_budget).unwrap();
    assert_eq!(chunks[0].text.len(), 1500);
}
