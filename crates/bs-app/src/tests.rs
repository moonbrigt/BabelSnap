use std::{fs, sync::Arc, time::Duration};

use bs_core::{
    HistoryQuery, HistoryRetention, HistorySourceKind, ModelKind, ModuleId, NewHistoryEntry,
    StartupOptions,
};
use bs_platform::{AutoStart, MemoryBlobProtector, OsAutoStart};
use bs_providers::TranslationRequest;
use bs_storage::{AppDataPaths, SecretStore, SqliteHistoryStore};
use tempfile::TempDir;
use tokio::{
    net::TcpListener,
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinHandle,
    time::timeout,
};
use zeroize::Zeroizing;

use crate::{
    commands::{AppController, BindingChange, Command, Event},
    controller::{AppError, AppService, GeneralChange, now_ms},
    models::ModelDraft,
};

mod delivery;
#[cfg(windows)]
mod desktop_review;
mod feedback_ui;
mod io;
pub(crate) mod mock;
mod vision;
use mock::{accept_request, assert_disconnected, reply};

const MODULE: ModuleId = ModuleId::IoTranslate;
const KEY: &str = "fake-credential-fixture";

/// Tests that inspect the process-wide diagnostics sink need their own session.
pub(crate) fn in_diagnostics_process() -> bool {
    const CHILD: &str = "BS_APP_DIAGNOSTICS_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1")
        .env_remove("BABELSNAP_DIAG_LOG")
        .env_remove("BABELSNAP_SELECTION_LOG")
        .output()
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
    false
}

pub(crate) struct Fixture {
    _temp: TempDir,
    pub(crate) paths: AppDataPaths,
    pub(crate) service: Arc<AppService>,
}

impl Fixture {
    pub(crate) fn new(corrupt_pool: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppDataPaths::resolve(&StartupOptions {
            isolated: true,
            data_root: Some(temp.path().into()),
        })
        .unwrap();
        if corrupt_pool {
            fs::create_dir_all(&paths.settings_dir).unwrap();
            fs::write(paths.settings_dir.join("model-pool.json"), "{ corrupt").unwrap();
        }
        let service = Arc::new(open(&paths));
        Self {
            _temp: temp,
            paths,
            service,
        }
    }

    pub(crate) fn start(
        &self,
    ) -> (
        UnboundedSender<Command>,
        UnboundedReceiver<Event>,
        JoinHandle<()>,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (publisher, events) = mpsc::unbounded_channel();
        let service = self.service.clone();
        let task = tokio::spawn(AppController::run(service, receiver, false, move |event| {
            let _ = publisher.send(event);
        }));
        (sender, events, task)
    }
}

pub(crate) fn open(paths: &AppDataPaths) -> AppService {
    let secrets = SecretStore::new(paths, Arc::new(MemoryBlobProtector::from_key([42; 32])));
    AppService::with_store(paths.clone(), secrets).unwrap()
}

#[tokio::test]
async fn prewarmed_client_remains_idle_and_reuses_a_keep_alive_connection() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let fixture = Fixture::new(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &listener);
    let service = fixture.service.clone();
    let warmed = tokio::task::spawn_blocking(move || service.translation_http().unwrap())
        .await
        .unwrap();
    assert!(fixture.service.current_network().is_none());
    assert!(
        timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );

    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        for _ in 0..2 {
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            stream.read_exact(&mut vec![0; length]).await.unwrap();
            let body = r#"{"choices":[{"message":{"content":"fixture result"}}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    };
    let requests = async {
        for _ in 0..2 {
            let network = fixture.service.network().unwrap();
            assert!(Arc::ptr_eq(&warmed, &network.http));
            let result = network
                .router
                .translate(&TranslationRequest {
                    text: "fixture source".into(),
                    source_language: "auto".into(),
                    target_language: "zh".into(),
                    model_id: None,
                    module_id: Some(MODULE),
                })
                .await
                .unwrap();
            assert_eq!(result.translated_text, "fixture result");
        }
    };
    timeout(Duration::from_secs(3), async {
        tokio::join!(server, requests)
    })
    .await
    .expect("both requests should use the same TCP connection");
}

#[tokio::test]
async fn streamlined_general_settings_keep_defaults_and_manual_unload() {
    let view = include_str!("../ui/views/general.slint");
    for removed in [
        "hide-on-capture",
        "llama-timeout",
        "ocr-timeout",
        "截图时隐藏主窗口",
    ] {
        assert!(!view.contains(removed), "{removed}");
    }
    assert!(include_str!("../ui/views/capture_settings.slint").contains("checked: root.hide-main"));
    assert!(view.contains("enabled: root.model-loaded"));
    assert!(view.contains("root.unload()"));
    let fixture = Fixture::new(false);
    let settings = fixture.service.settings.general().unwrap();
    assert_eq!(settings.local_model_idle_unload_secs, 60);
    assert_eq!(settings.rapidocr_idle_unload_secs, 120);
    let (bus, mut events, controller) = fixture.start();
    bus.send(Command::UnloadLocalRuntime).unwrap();
    assert!(matches!(
        next(&mut events, |e| matches!(e, Event::LocalRuntimeUnloaded(_))).await,
        Event::LocalRuntimeUnloaded(Ok(()))
    ));
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn corrupt_capture_pool_blocks_before_ocr_until_capture_binding_confirmed() {
    let fixture = Fixture::new(true);
    let service = &fixture.service;
    let result = service
        .translate_capture(
            ModuleId::Capture,
            bs_platform::CapturedFrame {
                width: 0,
                height: 0,
                rgba: Vec::new(),
            }
            .into(),
        )
        .await;
    assert!(matches!(
        result,
        Err(AppError::Storage(
            bs_storage::StorageError::TranslationModelUnconfirmed(ModuleId::Capture)
        ))
    ));
    assert!(service.current_network().is_none());
    let mut capture = service.binding(ModuleId::Capture).unwrap();
    capture.translation_model_id = Some("openai-compatible".into());
    service.select_module_binding(capture, true).unwrap();
    assert!(
        !service
            .snapshot()
            .unwrap()
            .unconfirmed_translation_modules
            .contains(&ModuleId::Capture)
    );
}
#[tokio::test]
async fn reset_overlay_shortcuts_survives_restart_without_reviving_a_global_pin() {
    use crate::shortcuts::{Bindings, Shortcut};
    use bs_capture::overlay_ui::COMMANDS;
    let f = Fixture::new(false);
    let mut original = f.service.settings.capture().unwrap();
    original.hotkey.clear();
    original.quick_pin_hotkey = Some("Alt+Q".into());
    original
        .overlay_shortcuts
        .insert("future-tool".into(), "F10".into());
    f.service.settings.save_capture(&original).unwrap();
    let pin = COMMANDS.iter().position(|cmd| cmd.id == "pin").unwrap();
    let (bus, mut events, task) = f.start();
    bus.send(Command::SetShortcut(Shortcut::Overlay(pin), "F7".into()))
        .unwrap();
    next(&mut events, |event| {
        matches!(event,Event::Snapshot(s)
        if s.capture.overlay_shortcuts.get("pin").is_some_and(|key| key=="F7"))
    })
    .await;
    bus.send(Command::ResetOverlayShortcuts).unwrap();
    next(&mut events, |event| {
        matches!(event,Event::Snapshot(s)
        if s.capture.overlay_shortcuts.get("pin").is_some_and(|key| key=="Ctrl+T"))
    })
    .await;
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
    let state = open(&f.paths).snapshot().unwrap();
    assert_eq!(state.capture.hotkey, "");
    assert_eq!(state.capture.quick_pin_hotkey, original.quick_pin_hotkey);
    assert_eq!(state.capture.overlay_shortcuts["future-tool"], "F10");
    assert_eq!(Bindings::for_snapshot(&state).labels[pin], "Ctrl+T");
}

#[tokio::test]
async fn capture_settings_clear_and_reopen() {
    use crate::capture::CaptureChange;
    use crate::shortcuts::Shortcut;
    let f = Fixture::new(false);
    let (bus, mut events, task) = f.start();
    for key in ["Ctrl+Alt+F11", ""] {
        let index = bs_capture::overlay_ui::COMMANDS
            .iter()
            .position(|cmd| cmd.id == "pin")
            .unwrap();
        bus.send(Command::SetShortcut(Shortcut::Overlay(index), key.into()))
            .unwrap();
        next(&mut events, |event| {
            matches!(event, Event::Snapshot(s)
            if s.capture.overlay_shortcuts.get("pin").map(String::as_str) == Some(key))
        })
        .await;
    }
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
    f.service
        .update_capture(CaptureChange::HideOnCapture(false))
        .unwrap();
    let s = open(&f.paths).snapshot().unwrap();
    assert!(s.capture.quick_pin_hotkey.is_none());
    assert_eq!(
        s.capture.overlay_shortcuts.get("pin").map(String::as_str),
        Some("")
    );
    assert!(!s.general.hide_main_window_on_capture);
}

#[test]
fn start_on_login_rolls_back_os_entry_when_general_json_cannot_be_saved() {
    struct TestStartup(OsAutoStart);
    impl Drop for TestStartup {
        fn drop(&mut self) {
            let _ = self.0.set_enabled(false);
        }
    }

    let fixture = Fixture::new(false);
    let startup = OsAutoStart::new(
        &format!("BabelSnap-AppTest-{}", uuid::Uuid::new_v4()),
        fixture.paths.data_root.join("test app"),
        false,
    );
    let startup = startup.with_directory(fixture.paths.data_root.join("autostart"));
    let startup = TestStartup(startup);
    let mut general = fixture.service.settings.general().unwrap();
    general.start_on_login = true;
    // An existing directory at the file path makes atomic replacement fail on either OS.
    fs::create_dir_all(fixture.paths.settings_dir.join("general.json")).unwrap();
    assert!(matches!(
        fixture.service.save_start_on_login(&startup.0, &general),
        Err(AppError::Storage(_))
    ));
    assert!(!startup.0.is_enabled().unwrap());
    assert!(!fixture.service.settings.general().unwrap().start_on_login);
}

fn draft(id: &str, provider: &str, endpoint: &str, key: &str) -> ModelDraft {
    ModelDraft {
        id: id.into(),
        provider: provider.into(),
        kind: ModelKind::Translation,
        name: "Fixture model".into(),
        endpoint: endpoint.into(),
        model_or_region: "test-model".into(),
        image_input: Some(false),
        first: Zeroizing::new(key.into()),
        second: Zeroizing::default(),
    }
}

fn request(text: &str) -> TranslationRequest {
    TranslationRequest {
        text: text.into(),
        source_language: "auto".into(),
        target_language: "en".into(),
        model_id: None,
        module_id: Some(MODULE),
    }
}

#[tokio::test]
async fn connection_test_dispatches_translation_and_ocr_through_the_workbench() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    fixture
        .service
        .save_model(draft(
            "openai-compatible",
            "openai-compatible",
            &endpoint,
            KEY,
        ))
        .unwrap();
    let mut vision = draft("cloud-vision-ocr", "cloud-vision-ocr", &endpoint, KEY);
    vision.kind = ModelKind::Ocr;
    fixture.service.save_model(vision).unwrap();
    let (bus, mut events, controller) = fixture.start();

    bus.send(Command::Test(1, "openai-compatible".into()))
        .unwrap();
    let mut request = accept_request(&server, "messages").await;
    reply(&mut request, "translated text").await;
    let Event::Test(_, result) =
        next(&mut events, |event| matches!(event, Event::Test(1, _))).await
    else {
        unreachable!()
    };
    assert_eq!(
        result.unwrap().sample_output.as_deref(),
        Some("translated text")
    );

    bus.send(Command::Test(2, "cloud-vision-ocr".into()))
        .unwrap();
    let mut request = accept_request(&server, "data:image/png;base64,").await;
    reply(&mut request, "Hello").await;
    let Event::Test(_, result) =
        next(&mut events, |event| matches!(event, Event::Test(2, _))).await
    else {
        unreachable!()
    };
    assert_eq!(result.unwrap().sample_output.as_deref(), Some("Hello"));
    assert_eq!(fixture.service.rapid_ocr.status().idle_unload_secs, 120);
    let mut persisted = fixture.service.settings.general().unwrap();
    persisted.rapidocr_idle_unload_secs = 0;
    fixture.service.settings.save_general(&persisted).unwrap();
    assert_eq!(open(&fixture.paths).rapid_ocr.status().idle_unload_secs, 0);
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

// Budget for queued writes, SQLite initialization and export on busy runners.
// Tests assert delivery and ordering independently of this deadlock guard.
#[track_caller]
pub(crate) fn next(
    events: &mut UnboundedReceiver<Event>,
    predicate: impl Fn(&Event) -> bool,
) -> impl Future<Output = Event> {
    let caller = std::panic::Location::caller();
    async move {
        timeout(Duration::from_secs(15), async {
            loop {
                let event = events.recv().await.expect("controller stopped");
                if predicate(&event) {
                    return event;
                }
                if let Event::Error(error) = event {
                    panic!("unexpected controller error: {error}");
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing controller event requested at {caller}"))
    }
}

#[test]
fn shared_rapid_files_are_rechecked_between_snapshots() {
    use bs_core::catalog::{RAPID_BASE_FILES, RAPID_DIRECTORY, rapid_package};

    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let check = || {
        let snapshot = service.snapshot().unwrap();
        for asset in snapshot.pool.assets() {
            if let Some(manifest) = rapid_package(&asset.id) {
                assert_eq!(
                    snapshot.model_files.rapid_missing[&asset.id],
                    service
                        .rapid_ocr
                        .missing_files(manifest)
                        .collect::<Vec<_>>()
                );
            }
        }
    };
    check();
    let dir = fixture.paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&dir).unwrap();
    let shared = RAPID_BASE_FILES[1];
    let file = fs::File::create(dir.join(shared.file_name)).unwrap();
    file.set_len(shared.size).unwrap();
    check();
    file.set_len(shared.size - 1).unwrap();
    check();
}

#[cfg(windows)]
#[test]
fn installing_rapid_preserves_every_module_choice() {
    use bs_core::catalog::{RAPID_BASE_FILES, RAPID_DEFAULT, RAPID_DIRECTORY, WINDOWS_NATIVE_OCR};
    for cloud in [false, true] {
        let f = Fixture::new(false);
        let service = &f.service;
        let mut binding = service.binding(ModuleId::IoTranslate).unwrap();
        if cloud {
            binding.ocr_model_id = Some("baidu-ocr".into());
            service
                .settings
                .update_pool(|pool| pool.bind_module(binding.clone()))
                .unwrap();
        }
        let directory = f.paths.models_dir.join(RAPID_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        for file in RAPID_BASE_FILES {
            assert!(!service.rapid_package_ready(RAPID_DEFAULT));
            assert!(!service.restore_installed_rapid().unwrap());
            fs::File::create(directory.join(file.file_name))
                .unwrap()
                .set_len(file.size)
                .unwrap();
        }
        if cloud {
            // Upgrade an installation that predates automatic binding.
            drop(open(&f.paths));
        } else {
            assert!(service.restore_installed_rapid().unwrap());
        }
        assert!(!service.restore_installed_rapid().unwrap());
        assert!(service.rapid_package_ready(RAPID_DEFAULT));
        assert!(!service.rapid_package_ready(WINDOWS_NATIVE_OCR));
        assert!(!service.rapid_package_ready(bs_core::catalog::RAPID_V6_MEDIUM));
        let reopened = open(&f.paths);
        assert_eq!(
            &reopened
                .snapshot()
                .unwrap()
                .pool
                .resolve_module_ocr(ModuleId::Capture)
                .unwrap()
                .asset
                .id,
            WINDOWS_NATIVE_OCR
        );
        assert_eq!(
            &reopened
                .snapshot()
                .unwrap()
                .pool
                .resolve_module_ocr(ModuleId::IoTranslate)
                .unwrap()
                .asset
                .id,
            if cloud {
                "baidu-ocr"
            } else {
                WINDOWS_NATIVE_OCR
            }
        );
        let mut manual = reopened.binding(ModuleId::Capture).unwrap();
        manual.ocr_model_id = Some(WINDOWS_NATIVE_OCR.into());
        reopened
            .settings
            .update_pool(|pool| pool.bind_module(manual))
            .unwrap();
        assert_eq!(
            open(&f.paths)
                .binding(ModuleId::Capture)
                .unwrap()
                .ocr_model_id
                .as_deref(),
            Some(WINDOWS_NATIVE_OCR)
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_ocr_pool_tracks_install_selection_and_external_deletion() {
    use bs_core::catalog::{
        RAPID_BASE_FILES, RAPID_DEFAULT, RAPID_DIRECTORY, RAPID_MULTILANG, WINDOWS_NATIVE_OCR,
        WINDOWS_NATIVE_OCR_NAME,
    };

    let f = Fixture::new(false);
    let service = &f.service;
    let modules = [ModuleId::Capture, ModuleId::IoTranslate];
    let rows = |snapshot: &crate::controller::AppSnapshot, module| {
        use slint::Model;
        crate::view_model::pool_groups(snapshot, ModelKind::Ocr, Some(module), false)
            .iter()
            .flat_map(|group| group.rows.iter().collect::<Vec<_>>())
            .collect::<Vec<_>>()
    };
    let check = |snapshot: &crate::controller::AppSnapshot, module, active, rapid_ready| {
        let rows = rows(snapshot, module);
        let current: Vec<_> = rows.iter().filter(|row| row.current).collect();
        let resolved = snapshot.pool.resolve_module_ocr(module).unwrap();
        assert_eq!(
            current.len(),
            usize::from(snapshot.model_ready(resolved.asset))
        );
        if let Some(current) = current.first() {
            assert_eq!(current.id, active);
            assert_eq!(current.status, "就绪");
        }
        let rapid = rows.iter().find(|row| row.id == RAPID_DEFAULT).unwrap();
        assert_eq!(rapid.status, if rapid_ready { "就绪" } else { "未安装" });
        assert_eq!(rapid.selectable, rapid_ready);
        assert!(rapid.downloadable);
        let binding = crate::view_model::binding(snapshot, Some(module), false);
        let name = &snapshot.pool.asset(active).unwrap().name;
        assert!(!resolved.follows_default);
        assert_eq!(binding.ocr, name.as_str());
    };

    let fresh = service.snapshot().unwrap();
    for module in modules {
        let mut binding = service.binding(module).unwrap();
        assert_eq!(binding.ocr_model_id.as_deref(), Some(WINDOWS_NATIVE_OCR));
        check(&fresh, module, WINDOWS_NATIVE_OCR, false);
        binding.ocr_model_id = Some(RAPID_DEFAULT.into());
        assert!(matches!(
            service.select_module_binding(binding, false),
            Err(AppError::Message("ocr-not-ready"))
        ));
    }

    let network = service.network().unwrap();
    let image = bs_ocr::probe_png();
    let native = network
        .ocr
        .recognize(ModuleId::Capture, image)
        .await
        .unwrap();
    assert_eq!(native.engine_id, WINDOWS_NATIVE_OCR);
    assert_eq!(native.engine_name, WINDOWS_NATIVE_OCR_NAME);

    let base = f.paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&base).unwrap();
    for file in RAPID_BASE_FILES {
        fs::File::create(base.join(file.file_name))
            .unwrap()
            .set_len(file.size)
            .unwrap();
    }

    let installed = service.snapshot().unwrap();
    for module in modules {
        check(&installed, module, WINDOWS_NATIVE_OCR, true);
        let mut binding = service.binding(module).unwrap();
        binding.ocr_model_id = Some(RAPID_DEFAULT.into());
        service.select_module_binding(binding, false).unwrap();
    }
    let selected = service.snapshot().unwrap();
    for module in modules {
        check(&selected, module, RAPID_DEFAULT, true);
    }

    let extension_file = f.paths.data_root.join("extension.onnx");
    fs::write(&extension_file, b"model fixture").unwrap();
    let imported = service.downloads.import_local_ocr(&extension_file).unwrap();
    let mut binding = service.binding(ModuleId::IoTranslate).unwrap();
    binding.ocr_model_id = Some(imported.id.clone());
    service.select_module_binding(binding, false).unwrap();
    let selected = service.snapshot().unwrap();
    let extension = rows(&selected, ModuleId::IoTranslate)
        .into_iter()
        .find(|row| row.id == imported.id)
        .unwrap();
    assert!(extension.ready && extension.current);

    let (bus, mut events, task) = f.start();
    next(&mut events, |event| matches!(event, Event::Snapshot(_))).await;
    fs::remove_file(base.join(bs_core::catalog::RAPID_DETECTOR)).unwrap();
    let Event::Snapshot(deleted) = next(
        &mut events,
        |event| matches!(event, Event::Snapshot(s) if !s.model_files.rapid_missing[RAPID_DEFAULT].is_empty()),
    )
    .await
    else {
        unreachable!()
    };
    let reopened = open(&f.paths);
    let persisted = reopened.snapshot().unwrap();
    for (module, saved_id) in modules
        .into_iter()
        .zip([RAPID_DEFAULT, imported.id.as_str()])
    {
        check(&deleted, module, WINDOWS_NATIVE_OCR, false);
        check(&persisted, module, WINDOWS_NATIVE_OCR, false);
        assert_eq!(
            reopened.binding(module).unwrap().ocr_model_id.as_deref(),
            Some(saved_id)
        );
        let recognized = network.ocr.recognize(module, image).await.unwrap();
        assert_eq!(recognized.engine_id, WINDOWS_NATIVE_OCR);
        assert_eq!(recognized.lines, native.lines);
    }

    for id in [RAPID_MULTILANG, imported.id.as_str()] {
        let extension = deleted.pool.asset(id).unwrap();
        assert!(!deleted.model_ready(extension));
    }
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[test]
fn model_pool_never_marks_unready_rows_in_use() {
    use slint::Model;

    let f = Fixture::new(false);
    let mut snapshot = f.service.snapshot().unwrap();
    let assets = snapshot.pool.assets().to_vec();
    for asset in assets
        .iter()
        .filter(|asset| !snapshot.model_ready(asset))
        .cloned()
        .collect::<Vec<_>>()
    {
        let mut binding = snapshot.pool.bindings()[&MODULE].clone();
        match asset.kind {
            ModelKind::Translation => binding.translation_model_id = Some(asset.id.clone()),
            ModelKind::Ocr => binding.ocr_model_id = Some(asset.id.clone()),
        }
        snapshot.pool = snapshot.pool.bind_module(binding).unwrap();
        let groups = crate::view_model::pool_groups(&snapshot, asset.kind, Some(MODULE), true);
        let row = groups
            .iter()
            .find_map(|group| group.rows.iter().find(|row| row.id == asset.id));
        let row = row.unwrap();
        assert!(
            !row.ready && !row.selectable && !row.current,
            "{}",
            asset.id
        );
    }
}

#[test]
fn feature_registry_has_one_route_per_module_and_searchable_localized_names() {
    use crate::view_model as vm;
    use bs_core::{FeatureCategory, LabsCatalog};
    use slint::Model;
    let fixture = Fixture::new(false);
    let snapshot = fixture.service.snapshot().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    let all = LabsCatalog::all();
    for (index, feature) in all.iter().enumerate() {
        assert!(seen.insert(feature.id));
        assert_eq!(feature.sort_order as usize, index + 1);
        assert_eq!(vm::module(vm::page(feature.id)), Some(feature.id));
        assert_eq!(
            feature.shows_in_sidebar(),
            feature.id != ModuleId::SilentOcr
        );
        for english in [false, true] {
            for name in [feature.title_zh, feature.title_en] {
                assert!(!name.trim().is_empty());
                let (_, results) = vm::labs(&snapshot, english, name, 0);
                assert!(results.iter().any(|row| row.page == vm::page(feature.id)));
            }
        }
    }
    for category in FeatureCategory::ALL {
        assert!(all.iter().any(|feature| feature.category == category));
    }
    for code in vm::LANGUAGE_CODES.into_iter().skip(1) {
        let index = vm::target_index(code);
        assert!(vm::valid_languages(0, index));
        assert_eq!(vm::language(index + 1), code);
    }
    assert!(!vm::valid_languages(0, i32::MAX));
    assert!(!vm::valid_languages(0, -1));
}

#[tokio::test]
async fn labs_filter_by_function_in_both_languages() {
    use slint::Model;

    use crate::{UiPage, view_model};

    let view = include_str!("../ui/views/labs.slint");
    for old_label in ["核心", "工具", "Core", "Tools"] {
        assert!(!view.contains(old_label));
    }
    let fixture = Fixture::new(false);
    let snapshot = fixture.service.snapshot().unwrap();
    for (english, translation, history, diagnostics) in [
        (false, "翻译", "历史记录", "诊断"),
        (true, "Translation", "History", "Diagnostics"),
    ] {
        for (category, search, expected) in [
            (
                0,
                "",
                &[
                    UiPage::Capture,
                    UiPage::Io,
                    UiPage::Selection,
                    UiPage::History,
                    UiPage::Developer,
                    UiPage::SilentOcr,
                ][..],
            ),
            (1, "", &[UiPage::Io, UiPage::Selection][..]),
            (4, "", &[UiPage::Capture, UiPage::SilentOcr][..]),
            (4, "截图", &[UiPage::Capture, UiPage::SilentOcr][..]),
            (4, "capture", &[UiPage::Capture, UiPage::SilentOcr][..]),
            (2, "", &[UiPage::History][..]),
            (3, "", &[UiPage::Developer][..]),
            (3, "diagnostics", &[UiPage::Developer][..]),
            (3, "诊断", &[UiPage::Developer][..]),
            (1, " TRANSLATION ", &[UiPage::Io, UiPage::Selection][..]),
            (2, "历史记录", &[UiPage::History][..]),
            (1, "工具", &[][..]),
        ] {
            let (navigation, rows) = view_model::labs(&snapshot, english, search, category);
            let cards = rows.iter().collect::<Vec<_>>();
            assert!(navigation.iter().map(|item| item.page).eq([
                UiPage::Capture,
                UiPage::Io,
                UiPage::Selection,
                UiPage::History
            ]));
            assert!(
                cards
                    .iter()
                    .map(|card| card.page)
                    .eq(expected.iter().copied())
            );
            for card in cards {
                let label = match card.page {
                    UiPage::History => history,
                    UiPage::Developer => diagnostics,
                    UiPage::Capture | UiPage::SilentOcr => {
                        if english {
                            "Capture"
                        } else {
                            "截图"
                        }
                    }
                    _ => translation,
                };
                assert_eq!(card.category, label);
            }
        }
    }
}

#[tokio::test]
async fn labs_toggle_persists_and_updates_sidebar_and_cards() {
    use slint::Model;

    let fixture = Fixture::new(false);
    let (bus, mut events, task) = fixture.start();
    for (index, enabled) in [true, false, true].into_iter().enumerate() {
        if index > 0 {
            bus.send(Command::Lab(MODULE, enabled)).unwrap();
        }
        let Event::Snapshot(snapshot) = next(
            &mut events,
            |event| matches!(event, Event::Snapshot(s) if s.labs.is_enabled(MODULE) == enabled),
        )
        .await
        else {
            unreachable!();
        };
        let (navigation, cards) = crate::view_model::labs(&snapshot, false, "", 0);
        let page = crate::UiPage::Io;
        assert_eq!(navigation.iter().any(|item| item.page == page), enabled);
        assert_eq!(cards.row_count(), 6);
        let card = cards.row_data(1).unwrap();
        assert_eq!(card.page, page);
        assert_eq!(card.enabled, enabled);
        if index > 0 {
            assert_eq!(
                open(&fixture.paths)
                    .snapshot()
                    .unwrap()
                    .labs
                    .is_enabled(MODULE),
                enabled
            );
        }
    }
    assert!(fixture.paths.settings_dir.join("labs.json").is_file());
    assert!(
        open(&fixture.paths)
            .snapshot()
            .unwrap()
            .labs
            .is_enabled(MODULE)
    );
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn removing_local_silent_ocr_profile_requires_confirmation_before_cloud_requests() {
    use bs_core::{
        CoreError,
        catalog::{RAPID_BASE_FILES, RAPID_DIRECTORY},
    };
    use bs_providers::ProviderError;
    use bs_storage::StorageError;
    use slint::Model;

    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let module = ModuleId::SilentOcr;
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cloud = "cloud-vision-ocr";
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let mut draft = draft(cloud, cloud, &endpoint, KEY);
    draft.kind = ModelKind::Ocr;
    service.save_model(draft).unwrap();
    for module in [ModuleId::Capture, ModuleId::IoTranslate] {
        let mut binding = service.binding(module).unwrap();
        binding.ocr_model_id = Some(cloud.into());
        service.select_module_binding(binding, false).unwrap();
    }

    let base = fixture.paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&base).unwrap();
    for model_file in RAPID_BASE_FILES {
        fs::File::create(base.join(model_file.file_name))
            .unwrap()
            .set_len(model_file.size)
            .unwrap();
    }
    let file = fixture.paths.data_root.join("extension.onnx");
    fs::write(&file, b"test OCR model").unwrap();
    let local = service.downloads.import_local_ocr(&file).unwrap();
    let mut binding = service.binding(module).unwrap();
    binding.ocr_model_id = Some(local.id.clone());
    service.select_module_binding(binding, false).unwrap();
    let before = service.snapshot().unwrap();
    let row = crate::view_model::pool_groups(&before, ModelKind::Ocr, None, false)
        .iter()
        .find_map(|group| group.rows.iter().find(|row| row.id == local.id))
        .unwrap();
    assert_eq!(row.removal_modules, "静默截图 OCR");
    let cloud_asset = before.pool.asset(cloud).unwrap();
    assert_eq!(
        before
            .pool
            .modules_using_asset(cloud_asset)
            .collect::<Vec<_>>(),
        [ModuleId::Capture, ModuleId::IoTranslate]
    );

    let (bus, mut events, task) = fixture.start();
    bus.send(Command::RemoveModel(local.id)).unwrap();
    next(&mut events, |event| {
        matches!(event, Event::Notice("model-removed"))
    })
    .await;

    let reopened = open(&fixture.paths);
    let after = reopened.snapshot().unwrap();
    assert_eq!(
        crate::view_model::ocr_binding_label(&after, module, false),
        "待确认"
    );
    assert_eq!(
        after
            .pool
            .resolve_module_ocr(ModuleId::Capture)
            .unwrap()
            .asset
            .id,
        cloud
    );
    assert_eq!(
        after
            .pool
            .resolve_module_ocr(ModuleId::IoTranslate)
            .unwrap()
            .asset
            .id,
        cloud
    );
    let network = reopened.network().unwrap();
    let attempt = timeout(
        Duration::from_secs(2),
        network.ocr.recognize(module, bs_ocr::probe_png()),
    )
    .await;
    assert!(matches!(
        attempt,
        Ok(Err(ProviderError::Storage(StorageError::Domain(
            CoreError::InvalidBinding
        ))))
    ));
    assert!(
        timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );

    bus.send(Command::Bind(
        module,
        BindingChange::Model(ModelKind::Ocr, Some(cloud.into())),
    ))
    .unwrap();
    next(
        &mut events,
        |event| matches!(event, Event::Snapshot(s) if s.pool.resolve_module_ocr(module).is_some()),
    )
    .await;
    let reopened = open(&fixture.paths);
    let network = reopened.network().unwrap();
    let (recognized, ()) =
        tokio::join!(network.ocr.recognize(module, bs_ocr::probe_png()), async {
            let mut stream = accept_request(&server, "data:image/png;base64,").await;
            reply(&mut stream, "confirmed OCR").await;
        });
    assert_eq!(recognized.unwrap().full_text, "confirmed OCR");
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn silent_ocr_launches_independently_and_uses_only_an_inline_labs_card() {
    use crate::{UiPage, capture::Mode, developer::environment_rows, view_model};
    use slint::Model;

    let fixture = Fixture::new(false);
    let (bus, mut events, task) = fixture.start();
    bus.send(Command::Lab(ModuleId::Capture, false)).unwrap();
    for enabled in [true, false] {
        bus.send(Command::Lab(ModuleId::SilentOcr, enabled))
            .unwrap();
        let Event::Snapshot(snapshot) = next(&mut events, |event| {
            matches!(event,
            Event::Snapshot(s) if !s.labs.is_enabled(ModuleId::Capture)
                && s.labs.is_enabled(ModuleId::SilentOcr) == enabled)
        })
        .await
        else {
            unreachable!();
        };
        let (nav, cards) = view_model::labs(&snapshot, false, "静默", 0);
        assert!(!nav.iter().any(|entry| entry.page == UiPage::SilentOcr));
        let card = cards.row_data(0).unwrap();
        assert_eq!(card.page, UiPage::SilentOcr);
        assert_eq!(card.enabled, enabled);
        let engine = snapshot
            .ocr_engine(ModuleId::SilentOcr)
            .unwrap()
            .binding
            .asset;
        let row = environment_rows(&snapshot, false).find(|row| row.label == "静默截图 OCR");
        assert_eq!(row.is_some(), enabled);
        if let Some(row) = row {
            assert_eq!(row.value.as_str(), format!("OCR {}", engine.id));
        }
        bus.send(Command::LaunchCapture(Mode::SilentOcr, Default::default()))
            .unwrap();
        if enabled {
            next(&mut events, |event| {
                matches!(event, Event::TriggerCapture(Mode::SilentOcr, _))
            })
            .await;
        }
    }
    // A subsequent snapshot is the barrier for the disabled trigger.
    bus.send(Command::Lab(ModuleId::Capture, true)).unwrap();
    next(&mut events, |event| {
        assert!(!matches!(event, Event::TriggerCapture(Mode::SilentOcr, _)));
        matches!(event, Event::Snapshot(s) if s.labs.is_enabled(ModuleId::Capture))
    })
    .await;
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn independent_bindings_publish_resolved_diagnostics_and_route_translation() {
    use crate::developer::environment_rows;

    let fixture = Fixture::new(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let mut custom = draft("", "openai-compatible", &endpoint, KEY);
    custom.name = "private-display-name".into();
    custom.model_or_region = "private-upstream-model".into();
    fixture.service.save_model(custom).unwrap();
    let id = fixture
        .service
        .settings
        .pool()
        .unwrap()
        .assets()
        .iter()
        .find(|asset| asset.name == "private-display-name")
        .unwrap()
        .id
        .clone();
    let mut vision = draft("cloud-vision-ocr", "cloud-vision-ocr", &endpoint, KEY);
    vision.kind = ModelKind::Ocr;
    fixture.service.save_model(vision).unwrap();
    fixture.service.set_lab(ModuleId::SilentOcr, true).unwrap();
    let (bus, mut events, task) = fixture.start();
    next(&mut events, |event| matches!(event, Event::Snapshot(_))).await;

    for module in bs_core::ModuleBinding::MODULES {
        bus.send(Command::Bind(
            module,
            BindingChange::Model(ModelKind::Translation, Some(id.clone())),
        ))
        .unwrap();
    }
    let Event::Snapshot(snapshot) = next(&mut events, |event| {
        matches!(event, Event::Snapshot(s) if bs_core::ModuleBinding::MODULES.iter().all(|&m|
            s.pool.resolve_module_translation(m).is_some_and(|b| !b.follows_default && b.asset.id == id)))
    }).await else { unreachable!() };
    let summary = environment_rows(&snapshot, true)
        .map(|row| row.value.to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        summary
            .iter()
            .filter(|row| row.starts_with("openai-compatible"))
            .count(),
        3
    );
    let summary = summary.join("\n");
    for private in [
        &endpoint,
        KEY,
        "private-display-name",
        "private-upstream-model",
        &id,
    ] {
        assert!(!summary.contains(private));
    }
    bus.send(Command::Translate(1, request("Uses the selected model")))
        .unwrap();
    reply(
        &mut accept_request(&listener, "Uses the selected model").await,
        "Resolved",
    )
    .await;
    assert!(
        matches!(next(&mut events, |event| matches!(event, Event::Translation(1, _))).await,
        Event::Translation(1, Ok(outcome)) if outcome.entry.translated_text == "Resolved")
    );

    let modules = [
        ModuleId::Capture,
        ModuleId::IoTranslate,
        ModuleId::SilentOcr,
    ];
    for module in modules {
        bus.send(Command::Bind(
            module,
            BindingChange::Model(ModelKind::Ocr, Some("cloud-vision-ocr".into())),
        ))
        .unwrap();
    }
    let Event::Snapshot(snapshot) = next(&mut events, |event| {
        matches!(event, Event::Snapshot(s) if modules.iter().all(|&m|
            s.pool.resolve_module_ocr(m).is_some_and(|b| !b.follows_default && b.asset.id == "cloud-vision-ocr")))
    }).await else { unreachable!() };
    assert_eq!(
        environment_rows(&snapshot, true)
            .filter(|row| row.value.ends_with("OCR cloud-vision-ocr"))
            .count(),
        3
    );

    bus.send(Command::Bind(
        ModuleId::SelectionTranslate,
        BindingChange::Model(ModelKind::Translation, Some("volcengine-free".into())),
    ))
    .unwrap();
    next(&mut events, |event| matches!(event, Event::Snapshot(_))).await;
    let modules = [ModuleId::Capture, ModuleId::IoTranslate];
    for module in modules {
        bus.send(Command::Bind(
            module,
            BindingChange::Model(ModelKind::Translation, Some("bing-free".into())),
        ))
        .unwrap();
    }
    let Event::Snapshot(snapshot) = next(&mut events, |event| {
        matches!(event, Event::Snapshot(s) if modules.iter().all(|&m|
            s.pool.resolve_module_translation(m).is_some_and(|b| !b.follows_default && b.asset.id == "bing-free")))
    }).await else { unreachable!() };
    let rows: Vec<_> = environment_rows(&snapshot, true).collect();
    assert_eq!(
        rows.iter()
            .filter(|row| row.value.starts_with("bing-free"))
            .count(),
        2
    );
    assert!(rows.iter().any(|row| row.value == "volcengine-free"));
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn corrupt_pool_blocks_text_until_the_user_confirms_the_binding() {
    let fixture = Fixture::new(true);
    let (bus, mut events, task) = fixture.start();
    next(
        &mut events,
        |event| matches!(event, Event::Snapshot(s) if s.unconfirmed_translation_modules.len() == 3),
    )
    .await;
    bus.send(Command::Bind(
        ModuleId::Capture,
        BindingChange::Languages("auto".into(), "fr".into()),
    ))
    .unwrap();
    next(&mut events, |event| {
        matches!(event, Event::Snapshot(s)
        if s.pool.bindings()[&ModuleId::Capture].target_language == "fr"
            && s.unconfirmed_translation_modules.len() == 3)
    })
    .await;
    bus.send(Command::Translate(1, request("Private text")))
        .unwrap();
    let blocked = next(&mut events, |event| {
        matches!(event, Event::Translation(1, _))
    })
    .await;
    assert!(matches!(
        blocked,
        Event::Translation(
            _,
            Err(AppError::Storage(
                bs_storage::StorageError::TranslationModelUnconfirmed(MODULE)
            ))
        )
    ));
    assert!(fixture.service.current_network().is_none());
    bus.send(Command::Bind(
        MODULE,
        BindingChange::Languages("auto".into(), "zh-Hant".into()),
    ))
    .unwrap();
    next(&mut events, |event| matches!(event, Event::Snapshot(s) if s.unconfirmed_translation_modules.contains(&MODULE))).await;
    bus.send(Command::Bind(
        MODULE,
        BindingChange::Model(ModelKind::Translation, Some("volcengine-free".into())),
    ))
    .unwrap();
    next(&mut events, |event| matches!(event, Event::Snapshot(s) if s.unconfirmed_translation_modules.len() == 2 && !s.unconfirmed_translation_modules.contains(&MODULE))).await;
    assert!(
        open(&fixture.paths)
            .settings
            .pool_for_translation(MODULE)
            .is_ok()
    );
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[test]
fn provider_registry_drives_configuration_and_removes_custom_credentials() {
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    assert!(
        service
            .save_model(draft(
                "volcengine-free",
                "volcengine-free",
                "https://example.org",
                KEY
            ))
            .is_err()
    );
    service
        .save_model(draft("openai-compatible", "openai-compatible", "", KEY))
        .unwrap();
    let original = service.snapshot().unwrap();
    let asset = original.pool.asset("openai-compatible").unwrap();
    assert_eq!(asset.endpoint.as_deref(), Some("https://api.openai.com/v1"));
    assert_eq!(service.secrets.resolve_for(asset).unwrap()["apiKey"], KEY);
    assert!(
        service
            .save_model(draft(
                "openai-compatible",
                "openai-compatible",
                "https://example.org/v1",
                ""
            ))
            .is_err()
    );
    assert_eq!(
        service
            .snapshot()
            .unwrap()
            .pool
            .asset("openai-compatible")
            .unwrap(),
        asset
    );
    assert!(service.remove_custom_model("openai-compatible").is_err());

    service
        .save_model(draft(
            "",
            "openai-compatible",
            "https://example.org/v1/",
            KEY,
        ))
        .unwrap();
    let snapshot = service.snapshot().unwrap();
    let custom = snapshot
        .pool
        .assets()
        .iter()
        .find(|asset| !asset.is_built_in)
        .unwrap();
    assert_eq!(custom.endpoint.as_deref(), Some("https://example.org/v1"));
    assert!(snapshot.configured.contains(&custom.id));
    service.remove_custom_model(&custom.id).unwrap();
    assert!(service.snapshot().unwrap().pool.asset(&custom.id).is_err());
    assert!(service.secrets.resolve_for(custom).unwrap().is_empty());
    let config = fs::read_to_string(fixture.paths.settings_dir.join("model-pool.json")).unwrap();
    assert!(!config.contains(KEY));
}

pub(crate) fn history_entry() -> NewHistoryEntry {
    NewHistoryEntry {
        source_kind: HistorySourceKind::IoText,
        source_app: None,
        source_language: "en".into(),
        target_language: "zh-Hans".into(),
        source_text: "fixture alpha".into(),
        translated_text: "译文".into(),
        translation_model: "Model".into(),
        ocr_engine_name: None,
        latency_ms: 9,
        result_file_path: None,
    }
}

#[tokio::test]
async fn history_search_filters_export_and_retention_work_end_to_end() {
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let content = history_entry();
    let first = service.record_translation(&content).unwrap().unwrap();
    let mut capture = content.clone();
    capture.source_kind = HistorySourceKind::Capture;
    service.record_translation(&capture).unwrap();

    let bus_store = SqliteHistoryStore::new(&fixture.paths);
    bus_store
        .record(&content, HistoryRetention::Forever, now_ms() - 200_000_000)
        .unwrap();
    service
        .update_general(GeneralChange::Retention(HistoryRetention::Hours24))
        .await
        .unwrap();
    assert_eq!(bus_store.search(&HistoryQuery::default()).unwrap().len(), 2);
    let query = HistoryQuery {
        search: Some("alp".into()),
        source_kind: Some(HistorySourceKind::IoText),
        ..HistoryQuery::default()
    };
    let (bus, mut events, task) = fixture.start();
    bus.send(Command::History(1, query)).unwrap();
    next(&mut events, |event| matches!(event, Event::History(1, Ok(rows)) if rows.len() == 1 && rows[0].id == first)).await;
    bus.send(Command::SaveText(crate::commands::TranslationOutcome {
        entry: content.clone(),
        history_id: Some(first.clone()),
        trace: Default::default(),
    }))
    .unwrap();
    let event = next(&mut events, |event| matches!(event, Event::Exported(_))).await;
    let Event::Exported(path) = event else {
        unreachable!()
    };
    assert_eq!(path.extension().unwrap(), "md");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains(&content.translated_text)
    );
    let exported = service
        .search_history(&HistoryQuery::default())
        .unwrap()
        .into_iter()
        .find(|entry| entry.id == first)
        .unwrap();
    assert_eq!(exported.content.result_file_path.as_ref(), Some(&path));

    bus.send(Command::DeleteHistory(first)).unwrap();
    next(
        &mut events,
        |event| matches!(event, Event::History(1, Ok(rows)) if rows.is_empty()),
    )
    .await;
    bus.send(Command::ClearHistory).unwrap();
    next(&mut events, |event| {
        matches!(event, Event::Notice("history-cleared"))
    })
    .await;
    assert!(
        service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
    assert!(path.is_file());
    service
        .update_general(GeneralChange::Retention(HistoryRetention::Off))
        .await
        .unwrap();
    assert_eq!(service.record_translation(&content).unwrap(), None);
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn replacement_translation_aborts_the_old_connection_and_records_only_the_winner() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &server);
    let (bus, mut events, task) = fixture.start();

    bus.send(Command::Translate(1, request("slow request")))
        .unwrap();
    let mut slow = accept_request(&server, "slow request").await;
    bus.send(Command::Translate(2, request("fast request")))
        .unwrap();
    let mut fast = accept_request(&server, "fast request").await;
    reply(&mut fast, "winning text").await;
    let result = next(&mut events, |event| matches!(event, Event::Translation(..))).await;
    assert!(
        matches!(result, Event::Translation(2, Ok(result)) if result.entry.translated_text == "winning text" && result.history_id.is_some())
    );
    assert_disconnected(&mut slow).await;
    bus.send(Command::History(3, HistoryQuery::default()))
        .unwrap();
    let Event::History(3, Ok(history)) =
        next(&mut events, |e| matches!(e, Event::History(3, _))).await
    else {
        panic!("query failed")
    };
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content.source_text, "fast request");
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn cancelling_a_slow_model_test_closes_the_connection_and_allows_another_test() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &server);
    let (bus, mut events, task) = fixture.start();
    bus.send(Command::Test(1, "openai-compatible".into()))
        .unwrap();
    let mut slow = accept_request(&server, "Hello").await;
    bus.send(Command::CancelTest).unwrap();
    assert_disconnected(&mut slow).await;
    bus.send(Command::Test(2, "openai-compatible".into()))
        .unwrap();
    let mut fast = accept_request(&server, "Hello").await;
    reply(&mut fast, "fixture output").await;
    let result = next(&mut events, |event| matches!(event, Event::Test(..))).await;
    assert!(matches!(result, Event::Test(2, Ok(result)) if result.ok));
    assert!(
        fixture
            .service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
}

pub(crate) fn configure_mock(fixture: &Fixture, server: &TcpListener) {
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    fixture
        .service
        .save_model(draft(
            "openai-compatible",
            "openai-compatible",
            &endpoint,
            KEY,
        ))
        .unwrap();
    let mut binding = fixture.service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    fixture
        .service
        .select_module_binding(binding, true)
        .unwrap();
}
