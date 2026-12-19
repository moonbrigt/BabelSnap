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
        "local-hymt-7b",
        "local-qwen3-8b",
        "local-gemma2-9b",
        "local-translategemma-12b",
        "local-qwen3-vl-2b",
        "local-qwen3-vl-4b",
        "local-qwen3-vl-8b",
        "local-hunyuanocr-1b",
        "local-translategemma-4b",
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
        "rapidocr-v5-korean",
        "rapidocr-v5-th",
        "rapidocr-v5-arabic",
        "rapidocr-v5-cyrillic",
        "rapidocr-v5-eslav",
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
    assert_eq!(providers.len(), 37);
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
        17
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
fn large_gguf_downloads_pin_revision_size_and_digest() {
    let pool = ModelPoolState::default();
    for (id, size, badge, url, digest) in [
        (
            "local-hymt-7b",
            4624649312,
            "专用高质",
            "https://huggingface.co/tencent/HY-MT1.5-7B-GGUF/resolve/126325496bc8e3575f1d8615b8ca951d8483f206/HY-MT1.5-7B-Q4_K_M.gguf",
            "fc87637e4dd29547811a28170770c2ac17725fb7690b7c4aafa4f463c3e77568",
        ),
        (
            "local-qwen3-8b",
            5027783488,
            "8B 均衡",
            "https://huggingface.co/Qwen/Qwen3-8B-GGUF/resolve/7c41481f57cb95916b40956ab2f0b139b296d974/Qwen3-8B-Q4_K_M.gguf",
            "d98cdcbd03e17ce47681435b5150e34c1417f50b5c0019dd560e4882c5745785",
        ),
        (
            "local-gemma2-9b",
            5761057728,
            "9B 流畅",
            "https://huggingface.co/bartowski/gemma-2-9b-it-GGUF/resolve/d731033f3dc4018261fd39896e50984d398b4ac5/gemma-2-9b-it-Q4_K_M.gguf",
            "13b2a7b4115bbd0900162edcebe476da1ba1fc24e718e8b40d32f6e300f56dfe",
        ),
        (
            "local-translategemma-12b",
            7300794112,
            "12B 旗舰",
            "https://huggingface.co/mradermacher/translategemma-12b-it-GGUF/resolve/41d7c8aa650b26791225ad9d0597e674e680da96/translategemma-12b-it.Q4_K_M.gguf",
            "b7aac4b4be7ab0c49b6556c29c4467e74313df7f1e95d9f9676bb2adf0afa528",
        ),
    ] {
        let asset = pool.asset(id).unwrap();
        assert_eq!(asset.source, ModelSource::LocalManaged);
        assert_eq!(asset.provider_key, "local-gguf");
        assert_eq!(asset.size_bytes, Some(size));
        assert_eq!(asset.badge.as_deref(), Some(badge));
        assert!(asset.description.contains("GB 内存"));
        let download = asset.download.as_ref().unwrap();
        assert_eq!(download.primary_url, url);
        assert_eq!(download.file_name, url.rsplit('/').next().unwrap());
        assert_eq!(download.sha256, digest);
    }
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
    assert_eq!(
        pool.remove_custom_asset("rapidocr-default"),
        Err(CoreError::BuiltInModel)
    );
    let mut custom = pool.asset("openai-compatible").unwrap().clone();
    custom.id = "ollama-local".into();
    custom.is_built_in = false;
    let mut binding = ModuleBinding::default_for(ModuleId::Capture).unwrap();
    binding.translation_model_id = Some(custom.id.clone());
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
        None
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
        [1, 2, 3, 4, 5, 6]
    );
    for feature in LabsCatalog::all() {
        assert_eq!(
            labs.is_enabled(feature.id),
            !matches!(feature.id, ModuleId::Developer | ModuleId::SilentOcr)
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

#[test]
fn only_chat_providers_declare_chat_operations() {
    for descriptor in ProviderRegistry::all() {
        let expected = match descriptor.key {
            "anthropic" => Some("messages"),
            "openai-compatible" | "cloud-vision-ocr" => Some("chat/completions"),
            _ => None,
        };
        assert_eq!(
            descriptor.chat_protocol.map(ChatProtocol::operation),
            expected,
            "{}",
            descriptor.key
        );
        assert_eq!(descriptor.supports_remote_model_fetch, expected.is_some());
    }
}

#[test]
fn only_catalogued_managed_pairs_accept_images() {
    let mut pairs = 0;
    let mut names = BTreeSet::new();
    for mut asset in ModelPoolCatalog::default_assets()
        .into_iter()
        .filter(|a| a.provider_key == "local-gguf")
    {
        if let Some(package) = asset.vision_package() {
            pairs += 1;
            assert_eq!(
                ProviderRegistry::vision_support(&asset),
                Ok(VisionOutput::Text)
            );
            assert!(asset.is_downloadable());
            assert_eq!(
                asset.size_bytes,
                Some(package.model.size + package.projector.size)
            );
            assert_eq!(package.revision.len(), 40);
            for (source, size) in package.sources() {
                assert!(size > 0 && names.insert(source.file_name.clone()));
                assert!(source.primary_url.ends_with(&source.file_name));
                assert!(source.primary_url.contains(package.revision));
                assert_eq!(source.sha256.len(), 64);
                assert!(source.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            }
            asset.is_built_in = false;
        }
        asset.image_input = Some(true);
        assert_eq!(
            ProviderRegistry::vision_support(&asset),
            Err(VisionIssue::TextOnly)
        );
    }
    assert_eq!(pairs, 5);
}
