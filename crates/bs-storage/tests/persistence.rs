use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use bs_core::*;
use bs_platform::{BlobProtector, MemoryBlobProtector};
use bs_storage::*;
use rusqlite::Connection;
use tempfile::TempDir;

fn sandbox() -> (TempDir, AppDataPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppDataPaths::resolve(&StartupOptions {
        isolated: true,
        data_root: Some(dir.path().join("data")),
    })
    .unwrap();
    (dir, paths)
}

#[test]
fn developer_defaults_off_without_recovering_legacy_labs() {
    let (_dir, paths) = sandbox();
    let fresh = JsonSettingsStore::open(&paths).unwrap();
    assert!(!fresh.labs().unwrap().is_enabled(ModuleId::Developer));
    drop(fresh);

    let path = paths.settings_dir.join("labs.json");
    let legacy = br#"{"enabled_by_feature":{"capture":true,"io-translate":false,"selection-translate":true,"history":true}}"#;
    fs::write(&path, legacy).unwrap();
    let store = JsonSettingsStore::open(&paths).unwrap();
    let state = store.labs().unwrap();
    assert!(!state.is_enabled(ModuleId::Developer));
    assert!(!state.is_enabled(ModuleId::IoTranslate));
    assert!(state.is_enabled(ModuleId::Capture));
    assert_eq!(fs::read(&path).unwrap(), legacy);
    assert!(
        !fs::read_dir(&paths.settings_dir)
            .unwrap()
            .flatten()
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("labs.json.corrupt.")
            })
    );

    store
        .save_labs(&state.with_toggle(ModuleId::Developer, true))
        .unwrap();
    let reopened = JsonSettingsStore::open(&paths).unwrap();
    assert!(reopened.labs().unwrap().is_enabled(ModuleId::Developer));
}

#[test]
fn capture_and_selection_validate_roundtrip_and_archive_corrupt_files() {
    let (_dir, paths) = sandbox();
    let store = JsonSettingsStore::open(&paths).unwrap();
    let capture = CaptureSettings {
        hotkey: "  Shift+F1 ".into(),
        hide_main_window_on_capture: false,
    };
    let selection = SelectionSettings {
        mode: SelectionTriggerMode::DoubleCtrlC,
        hold_modifier: HoldModifier::Shift,
        blacklisted_processes: vec![" CODE.EXE ".into(), "code".into()],
        ..Default::default()
    };
    store.save_capture(&capture).unwrap();
    store.save_selection(&selection).unwrap();
    let reopened = JsonSettingsStore::open(&paths).unwrap();
    assert_eq!(reopened.capture().unwrap(), capture.validate().unwrap());
    assert_eq!(reopened.selection().unwrap(), selection.validate().unwrap());
    assert!(!reopened.general().unwrap().hide_main_window_on_capture);
    let mut general = reopened.general().unwrap();
    general.hide_main_window_on_capture = true;
    reopened.save_general(&general).unwrap();
    // A stale capture editor only changed its hotkey.
    let mut stale = store.capture().unwrap();
    stale.hotkey = "Alt+P".into();
    store.save_capture(&stale).unwrap();
    assert!(
        JsonSettingsStore::open(&paths)
            .unwrap()
            .capture()
            .unwrap()
            .hide_main_window_on_capture
    );
    stale.hotkey = " ".into();
    assert!(store.save_capture(&stale).is_err());
    assert_eq!(store.capture().unwrap().hotkey, "Alt+P");
    for name in ["capture.json", "selection.json"] {
        fs::write(paths.settings_dir.join(name), b"{damaged").unwrap();
    }
    let repaired = JsonSettingsStore::open(&paths).unwrap();
    assert_eq!(repaired.capture().unwrap(), CaptureSettings::default());
    assert!(repaired.selection().unwrap().is_paused);
    let restored: SelectionSettings =
        serde_json::from_slice(&fs::read(paths.settings_dir.join("selection.json")).unwrap())
            .unwrap();
    assert_eq!(restored, repaired.selection().unwrap());
    let restored: CaptureSettings =
        serde_json::from_slice(&fs::read(paths.settings_dir.join("capture.json")).unwrap())
            .unwrap();
    assert_eq!(restored, repaired.capture().unwrap());
    for name in ["capture.json", "selection.json"] {
        let backup = fs::read_dir(&paths.settings_dir)
            .unwrap()
            .flatten()
            .find(|p| {
                p.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{name}.corrupt."))
            })
            .unwrap();
        assert_eq!(fs::read(backup.path()).unwrap(), b"{damaged");
    }
}

#[test]
fn legacy_capture_export_quality_is_ignored_without_recovery() {
    for (field, quality) in [
        (
            "scroll_quality",
            serde_json::json!({"preset": "balanced", "custom_scale_percent": 100}),
        ),
        (
            "scroll_export_quality",
            serde_json::json!({"preset": "balanced"}),
        ),
        (
            "scroll_export_quality",
            serde_json::json!({"preset": "custom", "percent": 80}),
        ),
    ] {
        let (_dir, paths) = sandbox();
        fs::create_dir_all(&paths.settings_dir).unwrap();
        let path = paths.settings_dir.join("capture.json");
        let mut legacy = serde_json::json!({
            "hotkey": "Shift+F1",
            "hide_main_window_on_capture": false
        });
        legacy[field] = quality;
        let bytes = serde_json::to_vec(&legacy).unwrap();
        fs::write(&path, &bytes).unwrap();

        let store = JsonSettingsStore::open(&paths).unwrap();
        let capture = store.capture().unwrap();
        assert_eq!(capture.hotkey, "Shift+F1");
        assert!(!capture.hide_main_window_on_capture);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!fs::read_dir(&paths.settings_dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("capture.json.corrupt.")
        }));

        store.save_capture(&capture).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved.get(field).is_none());
        let reopened = JsonSettingsStore::open(&paths).unwrap();
        assert_eq!(reopened.capture().unwrap(), capture);
    }
}

#[test]
fn settings_atomically_save_reload_and_merge_the_catalog() {
    let (_dir, paths) = sandbox();
    let settings = JsonSettingsStore::open(&paths).unwrap();
    let mut general = settings.general().unwrap();
    general.close_to_tray = false;
    settings.save_general(&general).unwrap();
    general.history_retention = HistoryRetention::Days30;
    settings.save_general(&general).unwrap();
    let labs = settings
        .labs()
        .unwrap()
        .with_toggle(ModuleId::SelectionTranslate, false);
    settings.save_labs(&labs).unwrap();

    let mut built_in = settings
        .pool()
        .unwrap()
        .asset("openai-compatible")
        .unwrap()
        .clone();
    built_in.description = "old built-in description".into();
    built_in.endpoint = Some("https://user.example.test/custom".into());
    built_in.remote_model_name = Some("user-model".into());
    let mut custom = built_in.clone();
    custom.id = "my-endpoint".into();
    custom.is_built_in = false;
    custom.local_file_path = Some(PathBuf::from("custom-model.gguf"));
    settings
        .update_pool(|pool| pool.upsert_asset(built_in)?.upsert_asset(custom.clone()))
        .unwrap();
    let mut binding = ModuleBinding::default_for(ModuleId::IoTranslate).unwrap();
    binding.translation_model_id = custom.id.clone();
    binding.ocr_model_id = Some("rapidocr-multilang".into());
    settings.bind_module(binding.clone(), false).unwrap();
    let path = paths.settings_dir.join("model-pool.json");
    let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let added = [
        bs_core::catalog::RAPID_V6_MEDIUM,
        bs_core::catalog::RAPID_V5_SERVER,
    ];
    legacy["assets"]
        .as_array_mut()
        .unwrap()
        .retain(|a| !added.contains(&a["id"].as_str().unwrap()));
    atomic_write(&path, &serde_json::to_vec(&legacy).unwrap()).unwrap();

    let reloaded = JsonSettingsStore::open(&paths).unwrap();
    assert_eq!(reloaded.general().unwrap(), general);
    assert_eq!(reloaded.labs().unwrap(), labs);
    let pool = reloaded
        .pool_for_translation(ModuleId::IoTranslate)
        .unwrap();
    assert_eq!(pool.bindings()[&ModuleId::IoTranslate], binding);
    for id in added {
        assert_eq!(
            pool.asset(id).unwrap().install_state,
            bs_core::ModelInstallState::NotInstalled
        );
    }
    assert_eq!(pool.asset(&custom.id).unwrap(), &custom);
    let merged = pool.asset("openai-compatible").unwrap();
    assert!(merged.description.contains("需填个人密钥"));
    assert_eq!(merged.endpoint, custom.endpoint);
    assert_eq!(merged.remote_model_name, custom.remote_model_name);
}

#[test]
fn corrupt_pool_recovery_requires_module_confirmation_across_restart() {
    let (_dir, paths) = sandbox();
    let path = paths.settings_dir.join("model-pool.json");
    atomic_write(&path, b"{invalid JSON").unwrap();
    let settings = JsonSettingsStore::open(&paths).unwrap();
    assert_eq!(
        settings.unconfirmed_translation_modules().unwrap(),
        ModuleBinding::MODULES.into_iter().collect()
    );
    let archives: Vec<_> = fs::read_dir(&paths.settings_dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("model-pool.json.corrupt.")
        })
        .collect();
    assert_eq!(archives.len(), 1);
    assert_eq!(fs::read(archives[0].path()).unwrap(), b"{invalid JSON");
    drop(settings);

    let settings = JsonSettingsStore::open(&paths).unwrap();
    for module in ModuleBinding::MODULES {
        assert!(matches!(settings.pool_for_translation(module),
            Err(StorageError::TranslationModelUnconfirmed(actual)) if actual == module));
    }
    let module = ModuleId::Capture;
    let binding = ModuleBinding::default_for(module).unwrap();
    settings.bind_module(binding.clone(), false).unwrap();
    assert!(settings.pool_for_translation(module).is_err());
    settings.bind_module(binding, true).unwrap();
    let settings = JsonSettingsStore::open(&paths).unwrap();
    assert!(settings.pool_for_translation(module).is_ok());
    assert!(
        settings
            .pool_for_translation(ModuleId::IoTranslate)
            .is_err()
    );
    assert!(
        settings
            .pool_for_translation(ModuleId::SelectionTranslate)
            .is_err()
    );
}

#[test]
fn corrupt_general_retention_is_salvaged_or_disabled() {
    let (_dir, paths) = sandbox();
    let path = paths.settings_dir.join("general.json");
    atomic_write(
        &path,
        br#"{"historyRetention":"Days7","local_model_idle_unload_secs":3}"#,
    )
    .unwrap();
    assert_eq!(
        JsonSettingsStore::open(&paths)
            .unwrap()
            .general()
            .unwrap()
            .history_retention,
        HistoryRetention::Days7
    );
    atomic_write(&path, b"{broken").unwrap();
    let settings = JsonSettingsStore::open(&paths).unwrap();
    assert_eq!(
        settings.general().unwrap().history_retention,
        HistoryRetention::Off
    );
    drop(settings);
    assert_eq!(
        JsonSettingsStore::open(&paths)
            .unwrap()
            .general()
            .unwrap()
            .history_retention,
        HistoryRetention::Off
    );
    assert_eq!(
        fs::read_dir(&paths.settings_dir)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("general.json.corrupt."))
            .count(),
        2
    );
}

#[test]
fn pool_mutation_keeps_a_recovery_guard_written_by_another_instance() {
    let (_dir, paths) = sandbox();
    let earlier = JsonSettingsStore::open(&paths).unwrap();
    let pool_file = paths.settings_dir.join("model-pool.json");
    atomic_write(&pool_file, b"{}").unwrap();
    // Simulate interruption just after archiving the damaged pool.
    assert!(backup_corrupt_file(&pool_file).unwrap().is_some());
    let reopened = JsonSettingsStore::open(&paths).unwrap();
    assert!(reopened.pool_for_translation(ModuleId::Capture).is_err());
    earlier
        .bind_module(
            ModuleBinding::default_for(ModuleId::Capture).unwrap(),
            false,
        )
        .unwrap();
    assert!(earlier.pool_for_translation(ModuleId::Capture).is_err());
    assert_eq!(
        JsonSettingsStore::open(&paths)
            .unwrap()
            .unconfirmed_translation_modules()
            .unwrap()
            .len(),
        3
    );
}

fn cloud_asset() -> ModelAsset {
    ModelPoolState::default()
        .asset("openai-compatible")
        .unwrap()
        .clone()
}

fn bag() -> BTreeMap<String, String> {
    BTreeMap::from([("apiKey".into(), "synthetic-test-key-123".into())])
}

#[test]
fn secrets_are_endpoint_bound_and_endpoint_edits_invalidate_old_values() {
    let (_dir, paths) = sandbox();
    let protector = Arc::new(MemoryBlobProtector::new().unwrap());
    let store = SecretStore::new(&paths, protector.clone());
    let old = cloud_asset();
    let id = old.id.as_str();
    store
        .commit_configuration(id, None, Some(&old), &bag(), || Ok(()))
        .unwrap();
    let bytes = fs::read(paths.data_root.join("secrets.bin")).unwrap();
    assert!(
        !bytes
            .windows(b"synthetic-test-key-123".len())
            .any(|part| part == b"synthetic-test-key-123")
    );
    let reopened = SecretStore::new(&paths, protector);
    assert_eq!(&*reopened.resolve_for(&old).unwrap(), &bag());

    let mut normalized = old.clone();
    normalized.endpoint = Some("https://API.OPENAI.COM:443/v1/".into());
    reopened
        .commit_configuration(
            id,
            Some(&old),
            Some(&normalized),
            &BTreeMap::from([("apiKey".into(), "   ".into())]),
            || Ok(()),
        )
        .unwrap();
    assert_eq!(&*reopened.resolve_for(&normalized).unwrap(), &bag());

    let mut changed = old.clone();
    changed.endpoint = Some("https://another.example.test/v1".into());
    assert!(reopened.resolve_for(&changed).unwrap().is_empty());
    assert!(
        reopened
            .configured_models(Some(std::slice::from_ref(&changed)))
            .unwrap()
            .is_empty()
    );
    reopened
        .commit_configuration(
            id,
            Some(&normalized),
            Some(&changed),
            &BTreeMap::new(),
            || Ok(()),
        )
        .unwrap();
    assert!(reopened.resolve_for(&old).unwrap().is_empty());
    assert!(reopened.resolve_for(&changed).unwrap().is_empty());

    reopened
        .commit_configuration(id, Some(&changed), Some(&changed), &bag(), || Ok(()))
        .unwrap();
    assert_eq!(&*reopened.resolve_for(&changed).unwrap(), &bag());
    reopened
        .commit_configuration(id, Some(&changed), None, &BTreeMap::new(), || Ok(()))
        .unwrap();
    assert!(reopened.configured_models(None).unwrap().is_empty());
}

#[test]
fn decrypt_failures_leave_secrets_and_pool_untouched() {
    let (_dir, paths) = sandbox();
    let path = paths.data_root.join("secrets.bin");
    let protector = Arc::new(MemoryBlobProtector::new().unwrap());
    let store = SecretStore::new(&paths, protector.clone());
    let asset = cloud_asset();
    let invalid_plaintext = protector.protect(b"invalid credential JSON").unwrap();
    for bytes in [b"damaged ciphertext".as_slice(), &invalid_plaintext] {
        atomic_write(&path, bytes).unwrap();
        assert!(store.configured_models(None).unwrap().is_empty());
        assert!(matches!(
            store.resolve_for(&asset),
            Err(StorageError::SecretsDecryptFailed)
        ));
        let error = store.commit_configuration(&asset.id, None, Some(&asset), &bag(), || {
            panic!("pool callback must not run")
        });
        assert!(matches!(error, Err(StorageError::SecretsDecryptFailed)));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn secrets_roll_back_if_pool_write_fails_and_reject_echoed_credentials() {
    let (_dir, paths) = sandbox();
    let path = paths.data_root.join("secrets.bin");
    let store = SecretStore::new(&paths, Arc::new(MemoryBlobProtector::new().unwrap()));
    let mut asset = cloud_asset();
    let id = asset.id.clone();
    let failure = || Err(StorageError::InvalidExportPath);
    let result = store.commit_configuration(&id, None, Some(&asset), &bag(), failure);
    assert!(matches!(result, Err(StorageError::InvalidExportPath)));
    assert!(!path.exists());
    store
        .commit_configuration(&id, None, Some(&asset), &bag(), || Ok(()))
        .unwrap();
    let original = fs::read(&path).unwrap();
    let result = store.commit_configuration(&id, Some(&asset), None, &BTreeMap::new(), failure);
    assert!(matches!(result, Err(StorageError::InvalidExportPath)));
    assert_eq!(fs::read(&path).unwrap(), original);

    let previous = asset.clone();
    asset.endpoint = Some("https://example.test/synthetic%2Dtest%2Dkey%2D123".into());
    let result = store.commit_configuration(&id, Some(&previous), Some(&asset), &bag(), || {
        panic!("credential leak")
    });
    assert!(matches!(result, Err(StorageError::InvalidCredential)));
    assert_eq!(fs::read(&path).unwrap(), original);
    let result =
        store.commit_configuration(&id, Some(&previous), Some(&asset), &BTreeMap::new(), || {
            panic!("old credential leak")
        });
    assert!(matches!(result, Err(StorageError::InvalidCredential)));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn independent_secret_writers_preserve_both_entries() {
    let (_dir, paths) = sandbox();
    let protector = Arc::new(MemoryBlobProtector::new().unwrap());
    let asset = cloud_asset();
    let mut other = asset.clone();
    other.id = "other-model".into();
    std::thread::scope(|scope| {
        for asset in [&asset, &other] {
            let writer = SecretStore::new(&paths, protector.clone());
            scope.spawn(move || {
                writer
                    .commit_configuration(&asset.id, None, Some(asset), &bag(), || Ok(()))
                    .unwrap()
            });
        }
    });
    let store = SecretStore::new(&paths, protector);
    assert_eq!(
        store
            .configured_models(Some(&[asset, other]))
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn legacy_credentials_are_pinned_on_rollback() {
    let (_dir, paths) = sandbox();
    let protector = Arc::new(MemoryBlobProtector::new().unwrap());
    let blob = protector.protect(br#"{"openai-compatible":{"bound_endpoint":null,"secrets":{"apiKey":"synthetic-test-key-123"}}}"#).unwrap();
    atomic_write(&paths.data_root.join("secrets.bin"), &blob).unwrap();
    let store = SecretStore::new(&paths, protector);
    let asset = cloud_asset();
    assert_eq!(&*store.resolve_for(&asset).unwrap(), &bag());
    let mut changed = asset.clone();
    changed.endpoint = Some("https://another.example.test".into());
    let result = store.commit_configuration(
        &asset.id,
        Some(&asset),
        Some(&changed),
        &BTreeMap::new(),
        || Err(StorageError::InvalidExportPath),
    );
    assert!(matches!(result, Err(StorageError::InvalidExportPath)));
    assert_eq!(&*store.resolve_for(&asset).unwrap(), &bag());
    assert!(store.resolve_for(&changed).unwrap().is_empty());
}

fn history_entry(source_kind: HistorySourceKind, text: &str) -> NewHistoryEntry {
    NewHistoryEntry {
        source_kind,
        source_app: Some("Code Editor".into()),
        source_language: "auto".into(),
        target_language: "zh-Hans".into(),
        source_text: text.into(),
        translated_text: "一段中文例句".into(),
        translation_model: "Test Model".into(),
        ocr_engine_name: None,
        latency_ms: 30,
        result_file_path: None,
    }
}

#[test]
fn sqlite_history_uses_wal_search_filters_and_retention() {
    let (_dir, paths) = sandbox();
    let history = SqliteHistoryStore::new(&paths);
    let first = history_entry(HistorySourceKind::IoText, "C++ foo:bar a-b unclosed %");
    assert_eq!(
        history.record(&first, HistoryRetention::Off, 0).unwrap(),
        None
    );
    assert!(!paths.history_db.exists());
    history.initialize().unwrap();
    let connection = Connection::open(&paths.history_db).unwrap();
    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, "wal");
    let first_id = history
        .record(&first, HistoryRetention::Hours24, 0)
        .unwrap()
        .unwrap();
    let now = 86_400_001;
    let second = history_entry(HistorySourceKind::Selection, "another result");
    let second_id = history
        .record(&second, HistoryRetention::Forever, now)
        .unwrap()
        .unwrap();
    for term in [
        "C++",
        "foo:bar",
        "\"unclosed",
        "a-b",
        "段中文",
        "Code Edit",
        "%",
    ] {
        let query = HistoryQuery {
            search: Some(term.into()),
            source_kind: Some(HistorySourceKind::IoText),
            ..HistoryQuery::default()
        };
        let results = history.search(&query).unwrap();
        assert_eq!(results.len(), 1, "{term:?}");
        assert_eq!(results[0].id, first_id);
        assert_eq!(results[0].content, first);
    }
    let results = history
        .search(&HistoryQuery {
            offset: 1,
            limit: 1,
            ..HistoryQuery::default()
        })
        .unwrap();
    assert_eq!(results[0].id, first_id);
    assert_eq!(
        history.purge_expired(HistoryRetention::Off, now).unwrap(),
        0
    );
    assert_eq!(
        history
            .purge_expired(HistoryRetention::Hours24, now)
            .unwrap(),
        1
    );
    let query = HistoryQuery {
        search: Some("C++".into()),
        ..HistoryQuery::default()
    };
    assert!(history.search(&query).unwrap().is_empty());
    assert!(history.delete(&second_id).unwrap());
    assert!(!history.delete(&second_id).unwrap());
    history
        .record(&second, HistoryRetention::Hours24, now)
        .unwrap();
    assert_eq!(history.clear_all().unwrap(), 1);
    assert!(history.search(&HistoryQuery::default()).unwrap().is_empty());
}

#[test]
fn sqlite_rebuilds_an_inconsistent_fts_index() {
    let (_dir, paths) = sandbox();
    let history = SqliteHistoryStore::new(&paths);
    history.initialize().unwrap();
    let connection = Connection::open(&paths.history_db).unwrap();
    connection
        .execute_batch("DROP TRIGGER history_insert;")
        .unwrap();
    let entry = history_entry(HistorySourceKind::IoText, "unindexed text");
    let id = history
        .record(&entry, HistoryRetention::Forever, 0)
        .unwrap()
        .unwrap();
    let query = HistoryQuery {
        search: Some("unindexed".into()),
        ..HistoryQuery::default()
    };
    assert!(history.search(&query).unwrap().is_empty());
    history.initialize().unwrap();
    assert_eq!(history.search(&query).unwrap()[0].id, id);
    connection
        .execute(
            "UPDATE translation_history SET source_text = 'replacement' WHERE id = ?",
            [&id],
        )
        .unwrap();
    assert!(history.search(&query).unwrap().is_empty());
    let query = HistoryQuery {
        search: Some("replacement".into()),
        ..HistoryQuery::default()
    };
    assert_eq!(history.search(&query).unwrap()[0].id, id);
    connection
        .execute_batch("DROP TABLE translation_history_fts_idx;")
        .unwrap();
    history.initialize().unwrap();
    assert_eq!(history.search(&query).unwrap()[0].id, id);
}

#[test]
fn export_writes_utf8_and_never_overwrites_colliding_results() {
    let (_dir, paths) = sandbox();
    let preview = MarkdownExport {
        created_at_utc_ms: 0,
        source_language: "en".into(),
        target_language: "zh-Hans".into(),
        model_name: "Example".into(),
        source_text: "../source\\ text".into(),
        translated_text: "中文译文".into(),
    };
    let first = ResultExportService::save_markdown(&paths.results_dir, &preview).unwrap();
    let second = ResultExportService::save_markdown(&paths.results_dir, &preview).unwrap();
    assert_ne!(first, second);
    assert_eq!(first.parent(), Some(paths.results_dir.as_path()));
    assert_eq!(first.extension().unwrap(), "md");
    let markdown = fs::read_to_string(first).unwrap();
    for text in [
        "1970-01-01T00:00:00+00:00",
        "en → zh-Hans",
        "Example",
        "../source\\ text",
        "中文译文",
    ] {
        assert!(markdown.contains(text));
    }
    let first =
        ResultExportService::save_binary(&paths.results_dir, "示例", ".png", b"first").unwrap();
    let second =
        ResultExportService::save_binary(&paths.results_dir, "示例", "png", b"second").unwrap();
    assert_eq!(fs::read(first).unwrap(), b"first");
    assert_eq!(fs::read(second).unwrap(), b"second");

    for (stem, extension) in [
        ("../outside", "png"),
        ("..", "png"),
        ("a\\b", "png"),
        ("a\0b", "png"),
        ("a", "../png"),
        ("a", "x\\png"),
        ("a", "x\0png"),
        ("C:drive", "png"),
        ("a", "."),
    ] {
        assert!(matches!(
            ResultExportService::save_binary(&paths.results_dir, stem, extension, b"invalid"),
            Err(StorageError::InvalidExportPath)
        ));
    }
}
