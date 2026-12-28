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
fn startup_can_observe_recovery_after_restoring_developer_mode() {
    use bs_platform::diagnostics;
    let (_dir, paths) = sandbox();
    let store = JsonSettingsStore::open(&paths).unwrap();
    store
        .save_labs(&store.labs().unwrap().with_toggle(ModuleId::Developer, true))
        .unwrap();
    let _session = diagnostics::start(&paths.data_root).unwrap();
    fs::write(
        paths.settings_dir.join("general.json"),
        b"{private-config-fixture",
    )
    .unwrap();
    JsonSettingsStore::open_with_labs(&paths, |labs| {
        diagnostics::set_developer(&paths.data_root, labs.is_enabled(ModuleId::Developer)).unwrap();
    })
    .unwrap();
    let log = diagnostics::archive().unwrap().logs;
    assert!(log.contains("stage=SettingsRecovery"));
    assert!(!log.contains("private-config-fixture"));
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
fn screenshot_shortcuts_migrate_legacy_settings_and_keep_explicitly_cleared_values() {
    for version in ["0.1.0", "0.1.1", "0.1.2"] {
        let (_dir, paths) = sandbox();
        let store = JsonSettingsStore::open(&paths).unwrap();
        let mut general = serde_json::to_value(store.general().unwrap()).unwrap();
        let object = general.as_object_mut().unwrap();
        object.remove("silent_ocr_hotkey");
        object.remove("silent_ocr_engine_id");
        if version == "0.1.2" {
            object.insert("auto_check_updates".into(), false.into());
        } else {
            object.remove("auto_check_updates");
            object.remove("ignored_update_version");
        }
        fs::write(
            paths.settings_dir.join("general.json"),
            serde_json::to_vec(&general).unwrap(),
        )
        .unwrap();
        fs::write(
            paths.settings_dir.join("capture.json"),
            br#"{"hotkey":"Alt+A","hide_main_window_on_capture":false}"#,
        )
        .unwrap();
        fs::write(
            paths.settings_dir.join("labs.json"),
            br#"{"enabled_by_feature":{"capture":false,"selection-translate":true}}"#,
        )
        .unwrap();
        let reopened = JsonSettingsStore::open(&paths).unwrap();
        assert!(
            !reopened.labs().unwrap().is_enabled(ModuleId::SilentOcr),
            "{version}"
        );
        assert!(
            !reopened.labs().unwrap().is_enabled(ModuleId::Capture),
            "{version}"
        );
        assert_eq!(reopened.capture().unwrap().hotkey, "Alt+A", "{version}");
        assert_eq!(
            reopened.capture().unwrap().quick_pin_hotkey,
            None,
            "{version}"
        );
        let mut general = reopened.general().unwrap();
        assert_eq!(general.auto_check_updates, version != "0.1.2");
        assert_eq!(
            general.silent_ocr_hotkey.as_deref(),
            Some("Ctrl+Alt+O"),
            "{version}"
        );
        assert_eq!(general.silent_ocr_engine_id, None, "{version}");
        general.silent_ocr_hotkey = None;
        reopened.save_general(&general).unwrap();
        assert_eq!(
            JsonSettingsStore::open(&paths)
                .unwrap()
                .general()
                .unwrap()
                .silent_ocr_hotkey,
            None
        );
        assert!(
            !fs::read_dir(&paths.settings_dir)
                .unwrap()
                .flatten()
                .any(|entry| { entry.file_name().to_string_lossy().contains(".corrupt.") })
        );
    }
}

#[test]
fn overlay_binding_changes_preserve_the_legacy_value_and_a_cleared_global() {
    for legacy in ["Ctrl+Alt+P", "", "  "] {
        let (_dir, paths) = sandbox();
        fs::create_dir_all(&paths.settings_dir).unwrap();
        let path = paths.settings_dir.join("capture.json");
        let json = serde_json::json!({
            "hotkey": "",
            "quick_pin_hotkey": legacy,
            "hide_main_window_on_capture": false,
            "overlay_shortcuts": { "future-tool": "F10" }
        });
        fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let store = JsonSettingsStore::open(&paths).unwrap();
        let mut settings = store.capture().unwrap();
        settings
            .overlay_shortcuts
            .insert("pin".into(), String::new());
        store.save_capture(&settings).unwrap();
        let restored = JsonSettingsStore::open(&paths).unwrap().capture().unwrap();
        assert_eq!(restored.hotkey, "");
        assert_eq!(
            restored.quick_pin_hotkey.as_deref(),
            (!legacy.trim().is_empty()).then_some(legacy)
        );
        assert_eq!(restored.overlay_shortcuts["future-tool"], "F10");
        assert_eq!(restored.overlay_shortcuts["pin"], "");
        assert!(!restored.hide_main_window_on_capture);
    }
}

#[test]
fn opening_settings_resolves_the_latest_hide_flag_without_creating_missing_files() {
    for (general, capture, expected) in [
        (None, None, true),
        (None, Some(0), false),
        (Some(0), Some(0), true),
        (Some(2), Some(3), false),
        (Some(3), Some(2), true),
        (Some(1), None, true),
    ] {
        let (_dir, paths) = sandbox();
        fs::create_dir_all(&paths.settings_dir).unwrap();
        let general_path = paths.settings_dir.join("general.json");
        let capture_path = paths.settings_dir.join("capture.json");
        if let Some(revision) = general {
            let mut data = serde_json::to_value(GeneralSettings::for_results_directory(
                paths.results_dir.clone(),
            ))
            .unwrap();
            data["hide_window_revision"] = revision.into();
            fs::write(&general_path, data.to_string()).unwrap();
        }
        if let Some(revision) = capture {
            let mut data = serde_json::to_value(CaptureSettings::default()).unwrap();
            data["hide_window_revision"] = revision.into();
            data["hide_main_window_on_capture"] = false.into();
            fs::write(&capture_path, data.to_string()).unwrap();
        }
        let store = JsonSettingsStore::open(&paths).unwrap();
        assert_eq!(
            store.general().unwrap().hide_main_window_on_capture,
            expected
        );
        assert_eq!(
            store.capture().unwrap().hide_main_window_on_capture,
            expected
        );
        assert_eq!(general_path.exists(), general.is_some());
        assert_eq!(capture_path.exists(), capture.is_some());
        assert!(!paths.settings_dir.join("selection.json").exists());
    }
}

#[test]
fn recovered_general_ties_with_legacy_capture_but_yields_to_a_newer_revision() {
    for (revision, expected) in [(0, true), (1, false)] {
        let (_dir, paths) = sandbox();
        fs::create_dir_all(&paths.settings_dir).unwrap();
        fs::write(paths.settings_dir.join("general.json"), "{").unwrap();
        let mut data = serde_json::to_value(CaptureSettings::default()).unwrap();
        data["hide_window_revision"] = revision.into();
        data["hide_main_window_on_capture"] = false.into();
        fs::write(paths.settings_dir.join("capture.json"), data.to_string()).unwrap();
        for _ in 0..2 {
            let store = JsonSettingsStore::open(&paths).unwrap();
            assert_eq!(
                store.general().unwrap().hide_main_window_on_capture,
                expected
            );
            assert_eq!(
                store.capture().unwrap().hide_main_window_on_capture,
                expected
            );
        }
    }
}

#[test]
fn interrupted_capture_and_selection_recovery_use_the_published_general_flag_and_pause() {
    let (_dir, paths) = sandbox();
    fs::create_dir_all(&paths.settings_dir).unwrap();
    let mut data = serde_json::to_value(GeneralSettings::for_results_directory(
        paths.results_dir.clone(),
    ))
    .unwrap();
    data["hide_main_window_on_capture"] = false.into();
    fs::write(paths.settings_dir.join("general.json"), data.to_string()).unwrap();
    for name in ["capture.json", "selection.json"] {
        fs::write(paths.settings_dir.join(format!("{name}.corrupt.10")), "{").unwrap();
    }
    for _ in 0..2 {
        let store = JsonSettingsStore::open(&paths).unwrap();
        assert!(!store.capture().unwrap().hide_main_window_on_capture);
        assert!(store.selection().unwrap().is_paused);
        for name in ["capture.json", "selection.json"] {
            assert!(paths.settings_dir.join(name).is_file());
            assert!(
                paths
                    .settings_dir
                    .join(format!("{name}.corrupt.10"))
                    .is_file()
            );
        }
    }
}

#[test]
fn capture_and_selection_validate_roundtrip_and_archive_corrupt_files() {
    let (_dir, paths) = sandbox();
    let store = JsonSettingsStore::open(&paths).unwrap();
    let capture = CaptureSettings {
        quick_pin_hotkey: None,
        overlay_shortcuts: Default::default(),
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
    binding.translation_model_id = Some(custom.id.clone());
    binding.ocr_model_id = Some("rapidocr-multilang".into());
    settings.bind_module(binding.clone(), false).unwrap();
    let path = paths.settings_dir.join("model-pool.json");
    let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let added = [
        bs_core::catalog::RAPID_V6_MEDIUM,
        bs_core::catalog::RAPID_V5_SERVER,
        bs_core::catalog::QWEN3_VL_2B,
        bs_core::catalog::QWEN3_VL_4B,
        bs_core::catalog::QWEN3_VL_8B,
        bs_core::catalog::HUNYUAN_OCR,
        bs_core::catalog::TRANSLATEGEMMA_4B,
        bs_core::catalog::RAPID_V5_KOREAN,
        bs_core::catalog::RAPID_V5_TH,
        bs_core::catalog::RAPID_V5_ARABIC,
        bs_core::catalog::RAPID_V5_CYRILLIC,
        bs_core::catalog::RAPID_V5_ESLAV,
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
fn legacy_pool_bindings_remain_explicit_and_silent_ocr_migrates_once() {
    for version in ["0.1.0", "0.1.1", "0.1.2"] {
        let (_dir, paths) = sandbox();
        let store = JsonSettingsStore::open(&paths).unwrap();
        let mut general = store.general().unwrap();
        general.silent_ocr_engine_id = Some("rapidocr-default".into());
        if version == "0.1.2" {
            store.save_general(&general).unwrap();
        }
        let path = paths.settings_dir.join("model-pool.json");
        let legacy = br#"{
            "assets": [],
            "bindings": {
                "capture": {"module_id":"capture", "translation_model_id":"bing-free",
                            "ocr_model_id":"rapidocr-multilang", "source_language":"auto", "target_language":"en"},
                "io-translate": {"module_id":"io-translate", "translation_model_id":"volcengine-free",
                                 "ocr_model_id":"baidu-ocr", "source_language":"en", "target_language":"ja"},
                "selection-translate": {"module_id":"selection-translate", "translation_model_id":"bing-free",
                                        "ocr_model_id":null, "source_language":"auto", "target_language":"zh-Hans"}
            }
        }"#;
        atomic_write(&path, legacy).unwrap();
        let store = JsonSettingsStore::open(&paths).unwrap();
        let pool = store.pool().unwrap();
        assert_eq!(fs::read(&path).unwrap(), legacy, "{version}");
        assert_eq!(
            pool.defaults().binding(ModelKind::Translation),
            "volcengine-free"
        );
        assert_eq!(
            pool.defaults().binding(ModelKind::Ocr),
            ModelDefaults::default().binding(ModelKind::Ocr)
        );
        assert!(pool.unconfirmed_translation_modules().is_empty());
        let silent_id = pool
            .resolve_module_ocr(ModuleId::SilentOcr)
            .unwrap()
            .asset
            .id
            .clone();
        assert!(
            !pool
                .resolve_module_ocr(ModuleId::SilentOcr)
                .unwrap()
                .follows_default
        );
        assert_eq!(
            pool.bindings()[&ModuleId::SilentOcr].allow_native_fallback,
            version != "0.1.2"
        );
        if version == "0.1.2" {
            assert_eq!(
                pool.resolve_module_ocr(ModuleId::SilentOcr)
                    .unwrap()
                    .asset
                    .id,
                "rapidocr-default"
            );
        }
        store
            .update_pool(|pool| {
                pool.with_default(ModelKind::Translation, "deepl")?
                    .with_default(ModelKind::Ocr, "baidu-ocr")
            })
            .unwrap();
        store
            .bind_module(
                ModuleBinding::default_for(ModuleId::SilentOcr).unwrap(),
                false,
            )
            .unwrap();
        let pool = JsonSettingsStore::open(&paths).unwrap().pool().unwrap();
        for (module, translation, target) in [
            (ModuleId::Capture, "bing-free", "en"),
            (ModuleId::IoTranslate, "volcengine-free", "ja"),
            (ModuleId::SelectionTranslate, "bing-free", "zh-Hans"),
        ] {
            let resolved = pool.resolve_module_translation(module).unwrap();
            assert_eq!(resolved.asset.id, translation);
            assert!(!resolved.follows_default);
            assert_eq!(pool.bindings()[&module].target_language, target);
        }
        assert_eq!(
            pool.resolve_module_ocr(ModuleId::Capture).unwrap().asset.id,
            "rapidocr-multilang"
        );
        assert!(
            !pool
                .resolve_module_ocr(ModuleId::IoTranslate)
                .unwrap()
                .follows_default
        );
        let silent = pool.resolve_module_ocr(ModuleId::SilentOcr).unwrap();
        assert!(!silent.follows_default);
        assert_eq!(silent.asset.id, silent_id);
    }
}

#[test]
fn a_lost_legacy_default_is_not_an_instruction_to_use_the_factory_service() {
    for (field, id, kind) in [
        (
            "default_translation_binding",
            "translation_model_id",
            ModelKind::Translation,
        ),
        ("default_ocr_binding", "ocr_model_id", ModelKind::Ocr),
    ] {
        let (_dir, paths) = sandbox();
        let path = paths.settings_dir.join("model-pool.json");
        let store = JsonSettingsStore::open(&paths).unwrap();
        store.update_pool(|p| Ok(p.clone())).unwrap();
        let mut json: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let obj = json.as_object_mut().unwrap();
        obj.remove("independent_bindings");
        obj.remove(field).unwrap();
        json["bindings"]["capture"][id] = serde_json::Value::Null;
        atomic_write(&path, &serde_json::to_vec(&json).unwrap()).unwrap();
        for _ in 0..2 {
            let pool = JsonSettingsStore::open(&paths).unwrap().pool().unwrap();
            assert_eq!(
                pool.resolve_module_translation(ModuleId::Capture).is_none(),
                kind == ModelKind::Translation
            );
            assert_eq!(
                pool.resolve_module_ocr(ModuleId::Capture).is_none(),
                kind == ModelKind::Ocr
            );
            assert!(
                pool.resolve_module_translation(ModuleId::IoTranslate)
                    .is_some()
            );
            assert!(pool.resolve_module_ocr(ModuleId::IoTranslate).is_some());
        }
    }
}

#[test]
fn missing_model_binding_fields_lock_only_the_affected_routes() {
    use serde_json::{Value, json};

    for (key, module, kind) in [
        ("capture", ModuleId::Capture, ModelKind::Translation),
        ("io-translate", ModuleId::IoTranslate, ModelKind::Ocr),
        ("silent-ocr", ModuleId::SilentOcr, ModelKind::Ocr),
    ] {
        let (_dir, paths) = sandbox();
        let path = paths.settings_dir.join("model-pool.json");
        let initial = JsonSettingsStore::open(&paths).unwrap();
        initial
            .update_pool(|pool| pool.with_default(ModelKind::Ocr, "baidu-ocr"))
            .unwrap();
        let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let field = match kind {
            ModelKind::Translation => "translation_model_id",
            ModelKind::Ocr => "ocr_model_id",
        };
        assert!(saved["bindings"][key][field].is_string());
        saved
            .as_object_mut()
            .unwrap()
            .remove("independent_bindings");
        saved["bindings"][key][field] = Value::Null;
        atomic_write(&path, &serde_json::to_vec(&saved).unwrap()).unwrap();

        let resolve = |pool: &ModelPoolState| {
            let result = match kind {
                ModelKind::Translation => pool.resolve_module_translation(module),
                ModelKind::Ocr => pool.resolve_module_ocr(module),
            };
            result.map(|binding| (binding.asset.id.clone(), binding.follows_default))
        };
        let default = if kind == ModelKind::Translation {
            "volcengine-free"
        } else {
            "baidu-ocr"
        };
        assert_eq!(
            resolve(&JsonSettingsStore::open(&paths).unwrap().pool().unwrap()),
            Some((default.into(), false))
        );

        let explicit = if kind == ModelKind::Translation {
            "bing-free"
        } else {
            "rapidocr-default"
        };
        saved["bindings"][key][field] = json!(explicit);
        atomic_write(&path, &serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(
            resolve(&JsonSettingsStore::open(&paths).unwrap().pool().unwrap()),
            Some((explicit.into(), false))
        );

        saved["bindings"][key]
            .as_object_mut()
            .unwrap()
            .remove(field);
        let damaged = serde_json::to_vec(&saved).unwrap();
        atomic_write(&path, &damaged).unwrap();
        if module == ModuleId::SilentOcr {
            // Resume the repair after a crash between moving the corrupt file and saving.
            backup_corrupt_file(&path).unwrap().unwrap();
        }
        for _ in 0..2 {
            let store = JsonSettingsStore::open(&paths).unwrap();
            let pool = store.pool().unwrap();
            assert_eq!(resolve(&pool), None);
            let guard = match kind {
                ModelKind::Translation => pool.unconfirmed_translation_modules(),
                ModelKind::Ocr => pool.unconfirmed_ocr_modules(),
            };
            assert_eq!(guard.iter().copied().collect::<Vec<_>>(), [module]);
            assert_eq!(
                pool.resolve_module_translation(ModuleId::SelectionTranslate)
                    .unwrap()
                    .asset
                    .id,
                "volcengine-free"
            );
        }
        let archived = fs::read_dir(&paths.settings_dir)
            .unwrap()
            .find_map(|entry| {
                let entry = entry.unwrap();
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("model-pool.json.corrupt.")
                    .then(|| fs::read(entry.path()).unwrap())
            });
        assert_eq!(archived, Some(damaged));
    }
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
    settings
        .update_pool(|pool| {
            pool.with_default(ModelKind::Translation, "bing-free")?
                .with_default(ModelKind::Ocr, "baidu-ocr")
        })
        .unwrap();
    let settings = JsonSettingsStore::open(&paths).unwrap();
    for module in ModuleBinding::MODULES {
        assert!(matches!(settings.pool_for_translation(module),
            Err(StorageError::TranslationModelUnconfirmed(actual)) if actual == module));
        let pool = settings.pool().unwrap();
        assert!(pool.resolve_module_translation(module).is_none());
        if let Some(ocr) = pool.resolve_module_ocr(module) {
            assert_eq!(
                ocr.asset.id,
                ModelDefaults::default().binding(ModelKind::Ocr)
            );
            assert!(ocr.asset.endpoint.is_none());
        }
    }
    let module = ModuleId::Capture;
    let mut binding = ModuleBinding::default_for(module).unwrap();
    settings.bind_module(binding.clone(), false).unwrap();
    assert!(settings.pool_for_translation(module).is_err());
    assert!(settings.bind_module(binding.clone(), true).is_err());
    assert!(settings.pool_for_translation(module).is_err());
    binding.translation_model_id = Some("bing-free".into());
    settings.bind_module(binding, true).unwrap();
    let settings = JsonSettingsStore::open(&paths).unwrap();
    assert!(settings.pool_for_translation(module).is_ok());
    let resolved = settings.pool().unwrap();
    assert_eq!(
        resolved
            .resolve_module_translation(module)
            .unwrap()
            .asset
            .id,
        "bing-free"
    );
    assert_eq!(
        resolved.resolve_module_ocr(module).unwrap().asset.id,
        ModelDefaults::default().binding(ModelKind::Ocr)
    );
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
    assert!(
        earlier
            .bind_module(
                ModuleBinding::default_for(ModuleId::Capture).unwrap(),
                false,
            )
            .is_err()
    );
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
fn consecutive_history_writes_commit_together_and_preserve_reserved_ids() {
    let (_dir, paths) = sandbox();
    let history = SqliteHistoryStore::new(&paths);
    let first = history_entry(HistorySourceKind::IoText, "first");
    let second = history_entry(HistorySourceKind::Selection, "second");
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    history
        .record_batch([(a, &first, 1)], HistoryRetention::Off)
        .unwrap();
    assert!(!paths.history_db.exists());
    history.initialize().unwrap();
    assert!(
        history
            .record_batch([(a, &first, 1), (a, &second, 2)], HistoryRetention::Forever)
            .is_err()
    );
    assert!(history.search(&HistoryQuery::default()).unwrap().is_empty());
    history
        .record_batch([(a, &first, 1), (b, &second, 2)], HistoryRetention::Forever)
        .unwrap();
    let rows = history.search(&HistoryQuery::default()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, b.to_string());
    assert_eq!(rows[1].id, a.to_string());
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

#[test]
fn missing_pool_after_local_selection_never_reactivates_a_stale_online_archive() {
    let (_dir, paths) = sandbox();
    let path = paths.settings_dir.join("model-pool.json");
    let settings = JsonSettingsStore::open(&paths).unwrap();
    settings.update_pool(|p| Ok(p.clone())).unwrap();
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    data["bindings"]["selection-translate"]
        .as_object_mut()
        .unwrap()
        .remove("translation_model_id");
    atomic_write(&path, &serde_json::to_vec(&data).unwrap()).unwrap();
    let repaired = JsonSettingsStore::open(&paths).unwrap();
    let mut binding = repaired.pool().unwrap().bindings()[&ModuleId::IoTranslate].clone();
    binding.translation_model_id = Some(bs_core::catalog::HY_MT.into());
    repaired.bind_module(binding, true).unwrap();
    fs::remove_file(&path).unwrap();
    for _ in 0..2 {
        let store = JsonSettingsStore::open(&paths).unwrap();
        for id in ModuleBinding::MODULES {
            assert!(store.pool_for_translation(id).is_err());
        }
    }
    fs::remove_file(&path).unwrap();
    repaired.update_pool(|p| Ok(p.clone())).unwrap();
    assert!(
        repaired
            .pool_for_translation(ModuleId::IoTranslate)
            .is_err()
    );
}

#[test]
fn invalid_legacy_silent_ocr_id_does_not_inherit_a_cloud_endpoint() {
    for invalid in ["missing-ocr", "bing-free"] {
        let (_dir, paths) = sandbox();
        let store = JsonSettingsStore::open(&paths).unwrap();
        let mut general = store.general().unwrap();
        general.silent_ocr_engine_id = Some(invalid.into());
        store.save_general(&general).unwrap();
        store
            .update_pool(|p| p.with_default(ModelKind::Ocr, "baidu-ocr"))
            .unwrap();
        let path = paths.settings_dir.join("model-pool.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        data.as_object_mut().unwrap().remove("independent_bindings");
        data["bindings"]
            .as_object_mut()
            .unwrap()
            .remove("silent-ocr");
        atomic_write(&path, &serde_json::to_vec(&data).unwrap()).unwrap();
        for _ in 0..2 {
            let store = JsonSettingsStore::open(&paths).unwrap();
            assert!(
                store
                    .pool()
                    .unwrap()
                    .resolve_module_ocr(ModuleId::SilentOcr)
                    .is_none()
            );
            store.update_pool(|p| Ok(p.clone())).unwrap();
        }
    }
}
