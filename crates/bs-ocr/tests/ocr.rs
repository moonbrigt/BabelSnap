use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bs_core::{
    ModelKind, ModelPoolCatalog, ModuleId, OcrLine, OcrQuad, ProviderRegistry, StartupOptions,
    catalog::{RAPID_BASE_FILES, RAPID_CLASSIFIER, RAPID_DEFAULT, RAPID_DIRECTORY},
    validate_image_payload,
};
use bs_ocr::{
    OcrPoolRouter, RapidOcrBackend, RapidOcrFiles, RapidOcrSession, RapidOcrSlot,
    TranslationOcrTarget, probe_png,
};
use bs_platform::MemoryBlobProtector;
use bs_providers::{ModelDownloadService, ProviderError, TranslationHttpClient};
use bs_storage::{AppDataPaths, JsonSettingsStore, SecretStore};

fn paths(root: &Path) -> AppDataPaths {
    AppDataPaths::resolve(&StartupOptions {
        isolated: true,
        data_root: Some(root.into()),
    })
    .unwrap()
}

fn router(paths: &AppDataPaths, rapid: RapidOcrSlot) -> OcrPoolRouter {
    OcrPoolRouter::new(
        Arc::new(JsonSettingsStore::open(paths).unwrap()),
        Arc::new(SecretStore::new(
            paths,
            Arc::new(MemoryBlobProtector::new().unwrap()),
        )),
        Arc::new(TranslationHttpClient::new().unwrap()),
        rapid,
    )
}

fn bind_rapid_ocr(paths: &AppDataPaths, module: ModuleId) {
    let store = JsonSettingsStore::open(paths).unwrap();
    let mut binding = store.pool().unwrap().bindings()[&module].clone();
    binding.ocr_model_id = Some(RAPID_DEFAULT.into());
    store.bind_module(binding, false).unwrap();
}

#[test]
fn ocr_catalog_registry_and_router_are_aligned() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let router = router(
        &paths,
        RapidOcrSlot::new(&paths.models_dir, Duration::from_secs(120)),
    );
    let registry: BTreeSet<_> = ProviderRegistry::all()
        .iter()
        .filter(|entry| entry.kind == ModelKind::Ocr)
        .map(|entry| entry.key)
        .collect();
    let catalog = ModelPoolCatalog::default_assets();
    let catalog: Vec<_> = catalog
        .iter()
        .filter(|entry| entry.kind == ModelKind::Ocr)
        .map(|entry| entry.provider_key.as_str())
        .collect();
    assert_eq!(catalog.len(), 17);
    assert_eq!(registry.len(), 17);
    assert_eq!(registry, catalog.into_iter().collect());
    assert_eq!(registry, router.registered_providers());
    let probe = validate_image_payload(probe_png()).unwrap();
    assert_eq!(
        (probe.mime_type, probe.width, probe.height),
        ("image/png", 220, 64)
    );
}

#[derive(Default)]
struct Backend {
    loads: AtomicUsize,
    calls: Arc<AtomicUsize>,
    files: std::sync::Mutex<Option<RapidOcrFiles>>,
    drops: Arc<AtomicUsize>,
}

struct Session {
    calls: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

impl RapidOcrSession for Session {
    fn recognize(&mut self, image: &[u8]) -> Result<Vec<OcrLine>, ProviderError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            validate_image_payload(image).unwrap().mime_type,
            "image/png"
        );
        Ok(vec![OcrLine {
            text: "Hello".into(),
            bounds: OcrQuad::from_rect(20.0, 10.0, 165.0, 42.0),
            confidence: Some(0.95),
        }])
    }
}

impl RapidOcrBackend for Backend {
    fn load(&self, files: &RapidOcrFiles) -> Result<Box<dyn RapidOcrSession>, ProviderError> {
        *self.files.lock().unwrap() = Some(files.clone());
        assert!(files.recognizer.is_file());
        self.loads.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(Session {
            calls: self.calls.clone(),
            drops: self.drops.clone(),
        }))
    }
}

#[tokio::test]
async fn translation_ocr_rejects_an_endpoint_change_or_an_unconfirmed_module_before_dispatch() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let store = Arc::new(JsonSettingsStore::open(&paths).unwrap());
    let engine = OcrPoolRouter::new(
        store.clone(),
        Arc::new(SecretStore::new(
            &paths,
            Arc::new(MemoryBlobProtector::new().unwrap()),
        )),
        Arc::new(TranslationHttpClient::new().unwrap()),
        RapidOcrSlot::new(&paths.models_dir, Duration::ZERO),
    );
    let module = ModuleId::IoTranslate;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let set_endpoint = |path: &str| {
        store
            .update_pool(|pool| {
                let mut asset = pool.asset("cloud-vision-ocr")?.clone();
                asset.id = "test-vision".into();
                asset.source = bs_core::ModelSource::LocalExternal;
                asset.endpoint = Some(format!("http://{}/{path}", listener.local_addr().unwrap()));
                asset.remote_model_name = Some("fixture".into());
                asset.is_built_in = false;
                asset.is_mandatory = false;
                asset.requires_api_key = false;
                let mut binding = pool.bindings()[&module].clone();
                binding.ocr_model_id = Some(asset.id.clone());
                pool.upsert_asset(asset)?.bind_module(binding)
            })
            .unwrap();
    };
    let snapshot = || TranslationOcrTarget::capture(&store.pool().unwrap(), module);
    let local = snapshot().unwrap();
    set_endpoint("first");
    let first = snapshot().unwrap();
    set_endpoint("second");
    let current = snapshot().unwrap();
    current.verify(&store).unwrap();
    assert!(matches!(
        first.verify(&store),
        Err(ProviderError::Validation(_))
    ));
    for target in [&local, &first] {
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            engine.recognize_for_translation(target, probe_png()),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(ProviderError::Validation(ref text)) if text.contains("OCR")));
    }
    store
        .update_pool(|pool| pool.clone().with_unconfirmed_ocr([module].into()))
        .unwrap();
    assert!(snapshot().is_none());
    assert!(matches!(
        engine
            .recognize_for_translation(&current, probe_png())
            .await,
        Err(ProviderError::Validation(_))
    ));
    store
        .update_pool(|pool| pool.clone().with_unconfirmed([module].into()))
        .unwrap();
    assert!(matches!(
        engine
            .recognize_for_translation(&current, probe_png())
            .await,
        Err(ProviderError::ConfirmationRequired(ModuleId::IoTranslate))
    ));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn pinned_ocr_reuses_only_the_same_live_frame_and_loaded_session() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let base = paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&base).unwrap();
    for file in &RAPID_BASE_FILES {
        fs::File::create(base.join(file.file_name))
            .unwrap()
            .set_len(file.size)
            .unwrap();
    }
    let backend = Arc::new(Backend::default());
    let slot = RapidOcrSlot::with_backend(&paths.models_dir, Duration::ZERO, backend.clone());
    for module in [ModuleId::Capture, ModuleId::IoTranslate] {
        bind_rapid_ocr(&paths, module);
    }
    let router = router(&paths, slot.clone());
    let pixels = image::load_from_memory(probe_png()).unwrap().into_rgba8();
    let mut frame = Arc::new(bs_ocr::CapturedFrame {
        width: pixels.width(),
        height: pixels.height(),
        rgba: pixels.into_raw(),
    });
    let infer = async |frame: &Arc<bs_ocr::CapturedFrame>, module| {
        let result = router.recognize_frame(module, frame.clone()).await.unwrap();
        assert_eq!(result.full_text, "Hello");
        backend.calls.load(Ordering::Relaxed)
    };
    assert_eq!(infer(&frame, ModuleId::Capture).await, 1);
    assert_eq!(infer(&frame, ModuleId::Capture).await, 1);
    assert_eq!(infer(&frame, ModuleId::IoTranslate).await, 2);
    let weak = Arc::downgrade(&frame);
    Arc::make_mut(&mut frame).rgba[0] ^= 1;
    assert!(weak.upgrade().is_none());
    assert_eq!(infer(&frame, ModuleId::Capture).await, 3);
    assert_eq!(
        infer(&Arc::new((*frame).clone()), ModuleId::Capture).await,
        4
    );
    assert_eq!(infer(&frame, ModuleId::Capture).await, 5);
    slot.unload().await;
    assert_eq!(infer(&frame, ModuleId::Capture).await, 6);
    router.unload_local().await;
    assert_eq!(infer(&frame, ModuleId::Capture).await, 7);
    let weak = Arc::downgrade(&frame);
    drop(frame);
    assert!(weak.upgrade().is_none());

    // A stable, confirmed translation still uses the selected local model.
    let pool = JsonSettingsStore::open(&paths).unwrap().pool().unwrap();
    let target = TranslationOcrTarget::capture(&pool, ModuleId::IoTranslate).unwrap();
    let output = router
        .recognize_for_translation(&target, probe_png())
        .await
        .unwrap();
    assert_eq!(output.engine_id, RAPID_DEFAULT);
    assert_eq!(output.full_text, "Hello");
}

#[tokio::test]
async fn rapid_slot_reuses_sessions_and_releases_them_on_idle_and_explicit_unload() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let base = paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&base).unwrap();
    for file in &RAPID_BASE_FILES {
        fs::File::create(base.join(file.file_name))
            .unwrap()
            .set_len(file.size)
            .unwrap();
    }
    let registry = ModelPoolCatalog::default_assets();
    let default = registry
        .iter()
        .find(|asset| asset.id == "rapidocr-default")
        .unwrap();
    let backend = Arc::new(Backend::default());
    let slot = RapidOcrSlot::with_backend(&paths.models_dir, Duration::ZERO, backend.clone());
    bind_rapid_ocr(&paths, ModuleId::IoTranslate);
    let router = router(&paths, slot.clone());
    let mut status = slot.subscribe();
    for _ in 0..2 {
        let result = router
            .recognize(bs_core::ModuleId::IoTranslate, probe_png())
            .await
            .unwrap();
        assert_eq!(result.full_text, "Hello");
        assert_eq!(result.engine_id, default.id);
    }
    assert_eq!(backend.loads.load(Ordering::Relaxed), 1);
    assert!(slot.status().loaded);
    slot.invalidate_extension().await;
    assert!(slot.status().loaded);
    router.set_idle_timeout(Duration::from_millis(40));
    tokio::time::timeout(
        Duration::from_secs(2),
        status.wait_for(|status| !status.loaded),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(backend.drops.load(Ordering::Relaxed), 1);

    let store = Arc::new(JsonSettingsStore::open(&paths).unwrap());
    let downloads = ModelDownloadService::new(&paths, store);
    let extension = tmp.path().join("extension.onnx");
    fs::write(&extension, b"fixture").unwrap();
    let model = downloads.import_local_ocr(&extension).unwrap();
    router.set_idle_timeout(Duration::ZERO);
    slot.recognize(&model, probe_png().to_vec()).await.unwrap();
    assert_eq!(slot.status().model_id.as_deref(), Some(model.id.as_str()));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(slot.status().loaded);
    slot.invalidate_extension().await;
    assert_eq!(backend.drops.load(Ordering::Relaxed), 2);
    slot.recognize(default, probe_png().to_vec()).await.unwrap();
    router.unload_local().await;
    assert!(!slot.status().loaded);
    assert_eq!(backend.drops.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn switching_tiers_loads_the_corresponding_four_files() {
    use bs_core::catalog::{RAPID_V5_SERVER, RAPID_V6_MEDIUM, rapid_package};
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let base = paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&base).unwrap();
    let backend = Arc::new(Backend::default());
    let slot = RapidOcrSlot::with_backend(&paths.models_dir, Duration::ZERO, backend.clone());
    let router = router(&paths, slot.clone());
    for id in [
        RAPID_DEFAULT,
        RAPID_V6_MEDIUM,
        RAPID_V5_SERVER,
        bs_core::catalog::RAPID_V5_KOREAN,
        bs_core::catalog::RAPID_V5_TH,
        bs_core::catalog::RAPID_V5_ARABIC,
        bs_core::catalog::RAPID_V5_CYRILLIC,
        bs_core::catalog::RAPID_V5_ESLAV,
        RAPID_DEFAULT,
    ] {
        let files = rapid_package(id).unwrap();
        let expected = files.map(|file| {
            let path = base.join(file.file_name);
            fs::File::create(&path).unwrap().set_len(file.size).unwrap();
            path
        });
        assert_eq!(
            router
                .recognize_with_model(id, "auto", probe_png())
                .await
                .unwrap()
                .engine_id,
            id
        );
        let loaded = backend.files.lock().unwrap().clone().unwrap();
        assert_eq!(
            [
                loaded.detector,
                loaded.classifier,
                loaded.recognizer,
                loaded.dictionary
            ],
            expected
        );
    }
    slot.unload().await;
    assert_eq!(backend.loads.load(Ordering::Relaxed), 9);
    assert_eq!(backend.drops.load(Ordering::Relaxed), 9);
}

#[tokio::test]
async fn incomplete_base_package_keeps_module_ocr_local() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let base = paths.models_dir.join(RAPID_DIRECTORY);
    fs::create_dir_all(&base).unwrap();
    for file in RAPID_BASE_FILES
        .iter()
        .filter(|file| file.file_name != RAPID_CLASSIFIER)
    {
        fs::File::create(base.join(file.file_name))
            .unwrap()
            .set_len(file.size)
            .unwrap();
    }
    fs::write(base.join(RAPID_CLASSIFIER), b"truncated").unwrap();
    let backend = Arc::new(Backend::default());
    let slot = RapidOcrSlot::with_backend(&paths.models_dir, Duration::ZERO, backend.clone());
    assert_eq!(
        slot.missing_base_files().collect::<Vec<_>>(),
        [RAPID_CLASSIFIER]
    );
    for module in [ModuleId::Capture, ModuleId::IoTranslate] {
        bind_rapid_ocr(&paths, module);
    }
    let router = router(&paths, slot);
    let result = router
        .recognize_with_model(RAPID_DEFAULT, "auto", probe_png())
        .await;
    assert!(
        matches!(result, Err(ProviderError::NotInstalled(message)) if message.contains(RAPID_CLASSIFIER))
    );
    for module in [ModuleId::IoTranslate, ModuleId::Capture] {
        let result = router.recognize(module, probe_png()).await;
        #[cfg(any(windows, target_os = "macos"))]
        {
            use bs_platform::{NativeOcr, PlatformBundle};
            match PlatformBundle.recognize_image(probe_png(), "auto") {
                Ok(lines) => {
                    let result = result.unwrap();
                    assert_eq!(
                        result.engine_id,
                        if cfg!(target_os = "macos") {
                            "macos-vision-ocr"
                        } else {
                            "windows-native-ocr"
                        }
                    );
                    assert_eq!(result.lines, lines);
                }
                Err(error) => assert!(matches!(
                    (error, result),
                    (
                        bs_platform::PlatformError::Unavailable(_)
                            | bs_platform::PlatformError::Unsupported(_),
                        Err(ProviderError::NotInstalled(_))
                    )
                )),
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        assert!(
            matches!(result, Err(ProviderError::NotInstalled(message)) if message.contains(RAPID_CLASSIFIER))
        );
    }
    assert_eq!(backend.loads.load(Ordering::Relaxed), 0);
}

#[cfg(windows)]
#[tokio::test]
async fn native_ocr_hresult_belongs_to_the_router_operation() {
    use bs_core::catalog::WINDOWS_NATIVE_OCR;
    use bs_platform::diagnostics::{self, Stage, Trace};

    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let _session = diagnostics::start(tmp.path()).unwrap();
    diagnostics::set_developer(tmp.path(), true).unwrap();
    let rapid = RapidOcrSlot::with_backend(
        &paths.models_dir,
        Duration::ZERO,
        Arc::new(Backend::default()),
    );
    let router = router(&paths, rapid);
    let trace = Trace::start();
    trace.step(Stage::WindowRequest);
    // An invalid language tag forces WinRT to fail without requiring an OCR pack.
    let result = bs_providers::with_trace(
        trace,
        router.recognize_with_model(WINDOWS_NATIVE_OCR, "invalid language!", probe_png()),
    )
    .await;
    assert!(matches!(result, Err(ProviderError::NotInstalled(_))));
    let logs = diagnostics::archive().unwrap().logs;
    let id = logs
        .lines()
        .find(|line| line.contains("stage=WindowRequest "))
        .unwrap()
        .split_ascii_whitespace()
        .find(|field| field.starts_with("id="))
        .unwrap();
    let mut records = logs
        .lines()
        .filter(|line| line.split_ascii_whitespace().any(|field| field == id));
    assert!(records.any(|line| line.contains("stage=NativeOcr ")
        && line.contains("hresult=0x")
        && line.contains("level=ERROR ")));
    assert!(records.any(|line| line.starts_with("ocr ") && line.contains("outcome=not_installed")));
    assert!(!logs.contains("invalid language!"));
}

#[cfg(windows)]
#[test]
fn winrt_enum_and_probe_png() {
    use bs_platform::{NativeOcr, WindowsNativeOcr};
    let languages = WindowsNativeOcr.available_languages().unwrap();
    eprintln!("WinRT OCR languages: {languages:?}");
    if let Some(language) = languages
        .iter()
        .find(|language| language.starts_with("en"))
        .or_else(|| languages.iter().find(|language| language.starts_with("zh")))
    {
        let lines = WindowsNativeOcr
            .recognize_image(probe_png(), language)
            .unwrap();
        assert!(
            lines
                .iter()
                .any(|line| line.text.to_lowercase().contains("hello")),
            "{language}: {lines:?}"
        );
        assert!(lines.iter().all(|line| {
            let (x, y, w, h) = line.bounds.bounding_rect();
            x >= 0.0 && y >= 0.0 && w > 0.0 && h > 0.0 && x + w <= 220.0 && y + h <= 64.0
        }));
        eprintln!("WinRT {language} recognized Hello with pixel coordinates");
    }
}

#[tokio::test]
#[ignore = "requires the PP-OCRv6 base model files and native ONNX Runtime"]
async fn real_rapidocr_probe_and_reload() {
    let models =
        std::env::var_os("BS_TEST_RAPIDOCR_MODELS_DIR").expect("set BS_TEST_RAPIDOCR_MODELS_DIR");
    let slot = RapidOcrSlot::new(Path::new(&models), Duration::from_secs(120));
    let catalog = ModelPoolCatalog::default_assets();
    let model = catalog
        .iter()
        .find(|asset| asset.id == "rapidocr-default")
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let app_paths = paths(tmp.path());
    bind_rapid_ocr(&app_paths, ModuleId::Capture);
    let router = router(&app_paths, slot.clone());
    let rgba = image::load_from_memory(probe_png()).unwrap().into_rgba8();
    let frame = Arc::new(bs_ocr::CapturedFrame {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    });
    let mut encoded_lines = None;
    for raw in [false, true] {
        let result = if raw {
            router
                .recognize_frame(ModuleId::Capture, frame.clone())
                .await
        } else {
            router.recognize(ModuleId::Capture, probe_png()).await
        }
        .unwrap();
        assert_eq!(result.engine_id, model.id);
        let lines = result.lines;
        assert!(
            lines
                .iter()
                .any(|line| line.text.to_lowercase().contains("hello")),
            "{lines:?}"
        );
        assert!(lines.iter().all(|line| {
            let (x, y, w, h) = line.bounds.bounding_rect();
            x >= 0.0 && y >= 0.0 && w > 0.0 && h > 0.0 && x + w <= 220.0001 && y + h <= 64.0001
        }));
        if let Some(encoded) = &encoded_lines {
            assert_eq!(&lines, encoded);
        } else {
            encoded_lines = Some(lines);
        }
        slot.unload().await;
        assert!(!slot.status().loaded);
    }
    eprintln!("PP-OCRv6 small recognized Hello via both router input paths after reload");

    let extension = Path::new(&models).join("PP-OCRv6_rec_medium.onnx");
    if extension.is_file() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths(tmp.path());
        let store = Arc::new(JsonSettingsStore::open(&paths).unwrap());
        let downloads = ModelDownloadService::new(&paths, store.clone());
        downloads
            .attach_local_file("rapidocr-multilang", &extension)
            .await
            .unwrap();
        let pool = store.pool().unwrap();
        let medium = pool.asset("rapidocr-multilang").unwrap();
        let lines = slot.recognize(medium, probe_png().to_vec()).await.unwrap();
        assert!(
            lines
                .iter()
                .any(|line| line.text.to_lowercase().contains("hello")),
            "{lines:?}"
        );
        slot.invalidate_extension().await;
        downloads.delete_model(&medium.id).await.unwrap();
        assert!(!slot.status().loaded);
        assert!(extension.is_file());
        eprintln!(
            "PP-OCRv6 medium import recognized Hello and retained the source file after removal"
        );
    }
}

#[tokio::test]
#[ignore = "requires a live ModelScope connection, native ONNX Runtime and a bilingual fixture"]
async fn real_offline_tiers() {
    use bs_core::catalog::{RAPID_V5_SERVER, RAPID_V6_MEDIUM};
    let root = std::env::var_os("BS_TEST_OCR_ROOT").expect("isolated OCR test directory");
    let paths = paths(Path::new(&root));
    let store = Arc::new(JsonSettingsStore::open(&paths).unwrap());
    let downloads = Arc::new(ModelDownloadService::new(&paths, store));
    let ids = [RAPID_V6_MEDIUM, RAPID_V5_SERVER, RAPID_DEFAULT];
    for id in ids {
        eprintln!("Verifying {id}");
        downloads
            .start_download(id, false)
            .unwrap()
            .await
            .unwrap()
            .unwrap();
    }
    let image =
        fs::read(std::env::var_os("BS_TEST_OCR_IMAGE").expect("bilingual PNG path")).unwrap();
    let meta = validate_image_payload(&image).unwrap();
    let slot = RapidOcrSlot::new(&paths.models_dir, Duration::from_secs(120));
    let router = router(&paths, slot.clone());
    for id in [RAPID_DEFAULT, RAPID_V6_MEDIUM, RAPID_V5_SERVER] {
        for run in ["cold", "warm"] {
            let result = router
                .recognize_with_model(id, "auto", &image)
                .await
                .unwrap();
            eprintln!(
                "{id} {run} {} ms: {} | {:?}",
                result.latency_ms, result.full_text, result.lines
            );
            let compact: String = result.full_text.split_whitespace().collect();
            for word in [
                "离线识别支持中文和英文",
                "Localmodelsreadthesameimage",
                "1.5K",
                "4.3M",
            ] {
                assert!(compact.contains(word), "{id}: missing {word}: {compact}");
            }
            assert_eq!(result.engine_id, id);
            assert_eq!(slot.status().model_id.as_deref(), Some(id));
            assert!(result.lines.iter().all(|line| {
                let pts = &line.bounds.points;
                let area: f64 = pts
                    .iter()
                    .zip(pts.iter().cycle().skip(1))
                    .map(|(a, b)| a.x * b.y - b.x * a.y)
                    .sum();
                !line.bounds.estimated
                    && area > 0.
                    && pts.iter().all(|p| {
                        (0. ..=f64::from(meta.width)).contains(&p.x)
                            && (0. ..=f64::from(meta.height)).contains(&p.y)
                    })
            }));
        }
    }
    router.unload_local().await;
    assert!(!slot.status().loaded);
}

#[tokio::test]
#[ignore = "requires the verified RapidOCR files in BS_TEST_OCR_ROOT"]
async fn real_package_import_reuse_and_remove() {
    use bs_core::catalog::{RAPID_V5_SERVER, RAPID_V6_MEDIUM, rapid_package};
    let source = paths(Path::new(&std::env::var_os("BS_TEST_OCR_ROOT").unwrap()))
        .models_dir
        .join(RAPID_DIRECTORY);
    let tmp = tempfile::tempdir().unwrap();
    let paths = paths(tmp.path());
    let store = Arc::new(JsonSettingsStore::open(&paths).unwrap());
    let service = Arc::new(ModelDownloadService::new(&paths, store.clone()));
    let installed = paths.models_dir.join(RAPID_DIRECTORY);
    service
        .attach_local_file(RAPID_DEFAULT, &source)
        .await
        .unwrap();
    let medium = rapid_package(RAPID_V6_MEDIUM).unwrap();
    let extension = service
        .import_local_ocr(&source.join(medium[2].file_name))
        .unwrap();
    service
        .attach_local_file(RAPID_V6_MEDIUM, &source.join(medium[0].file_name))
        .await
        .unwrap();
    let classifier = installed.join(medium[1].file_name);
    let original_time = classifier.metadata().unwrap().modified().unwrap();
    // All files can now be reused, including the external multilingual recognizer.
    service
        .start_download(RAPID_V6_MEDIUM, false)
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        classifier.metadata().unwrap().modified().unwrap(),
        original_time
    );
    service
        .attach_local_file(RAPID_V5_SERVER, &source)
        .await
        .unwrap();
    for id in [RAPID_V5_SERVER, RAPID_V6_MEDIUM] {
        let pool = store.pool().unwrap();
        assert_eq!(
            pool.asset(id).unwrap().install_state,
            bs_core::ModelInstallState::Ready
        );
        service.delete_model(id).await.unwrap();
        assert!(
            RAPID_BASE_FILES
                .iter()
                .all(|entry| bs_storage::rapid_file_present(&installed, entry))
        );
        assert!(
            !installed
                .join(rapid_package(id).unwrap()[0].file_name)
                .exists()
        );
    }
    // A valid single-file import must not certify another, same-length damaged file.
    let cls = installed.join(RAPID_BASE_FILES[1].file_name);
    let mut file = fs::OpenOptions::new().write(true).open(&cls).unwrap();
    std::io::Write::write_all(&mut file, b"invalid").unwrap();
    drop(file);
    assert!(matches!(
        service.attach_local_file(RAPID_DEFAULT, &source.join(RAPID_BASE_FILES[3].file_name)).await,
        Err(bs_providers::ModelDownloadError::RapidImportChecksum(name)) if name == RAPID_BASE_FILES[1].file_name
    ));
    service
        .attach_local_file(RAPID_DEFAULT, &source.join(RAPID_BASE_FILES[1].file_name))
        .await
        .unwrap();
    let router = router(&paths, RapidOcrSlot::new(&paths.models_dir, Duration::ZERO));
    for id in [RAPID_DEFAULT, extension.id.as_str()] {
        let output = router
            .recognize_with_model(id, "auto", probe_png())
            .await
            .unwrap();
        assert!(output.full_text.to_ascii_lowercase().contains("hello"));
    }
}
