use std::time::Duration;

use bs_core::{ModuleId, StartupOptions};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

use super::*;

const ID: &str = "local-qwen25-1.5b";
const CONTENT: &[u8] = b"GGUF fixture bytes for streaming";

#[test]
fn every_builtin_download_fits_the_bounded_transfer_limit() {
    for asset in ModelPoolCatalog::default_assets()
        .into_iter()
        .filter(|a| a.is_downloadable())
    {
        assert!(
            check_length(asset.size_bytes.unwrap()).is_ok(),
            "{}",
            asset.id
        );
    }
}

#[test]
fn large_download_and_resume_lengths_remain_bounded() {
    let (_, end, total) = content_range("bytes 4294967296-7300794111/7300794112").unwrap();
    assert_eq!(end + 1, total);
    assert_eq!(total, 7_300_794_112);
    check_length(total).unwrap();
    check_length(MAX_BYTES).unwrap();
    let (_, _, oversized) =
        content_range(&format!("bytes 4-{MAX_BYTES}/{}", MAX_BYTES + 1)).unwrap();
    assert!(matches!(
        check_length(oversized),
        Err(ModelDownloadError::TooLarge)
    ));
}

#[tokio::test]
async fn rapid_base_manifest_and_idempotent_removal() {
    use bs_core::catalog::{RAPID_BASE_FILES, RAPID_DEFAULT, RAPID_DICTIONARY};

    let fixture = Fixture::new().await;
    let pool = fixture.settings.pool().unwrap();
    let asset = pool.asset(RAPID_DEFAULT).unwrap();
    assert!(asset.is_downloadable());
    assert_eq!(
        asset.size_bytes,
        Some(RAPID_BASE_FILES.iter().map(|file| file.size).sum())
    );
    assert!(RAPID_BASE_FILES.iter().all(|file| {
        let source = file.source();
        source.primary_url.ends_with(file.file_name) && source.sha256.len() == 64
    }));

    let directory = fixture.service.rapid_directory();
    let source = fixture.paths.data_root.join(RAPID_DICTIONARY);
    fs::write(&source, b"wrong dictionary").unwrap();
    assert!(matches!(
        fixture
            .service
            .attach_local_file(RAPID_DEFAULT, &source)
            .await,
        Err(ModelDownloadError::RapidImportChecksum(RAPID_DICTIONARY))
    ));
    assert!(!directory.join(RAPID_DICTIONARY).exists());

    let unrelated = directory.join("keep.dll");
    fs::write(&unrelated, b"runtime").unwrap();
    for file in &RAPID_BASE_FILES {
        fs::write(directory.join(file.file_name), b"partial installation").unwrap();
        fs::write(
            directory.join(file.file_name).with_added_extension("part"),
            b"unfinished",
        )
        .unwrap();
    }
    for _ in 0..2 {
        fixture.service.delete_model(RAPID_DEFAULT).await.unwrap();
        assert!(RAPID_BASE_FILES.iter().all(|file| {
            let destination = directory.join(file.file_name);
            !destination.exists() && !destination.with_added_extension("part").exists()
        }));
        assert!(unrelated.is_file() && source.is_file());
    }
    assert!(
        fixture
            .settings
            .pool()
            .unwrap()
            .asset(RAPID_DEFAULT)
            .is_ok()
    );
}

#[tokio::test]
async fn removing_a_complete_package_keeps_all_files_of_the_other_tier() {
    use bs_core::catalog::{RAPID_DEFAULT, RAPID_V5_SERVER, RAPID_V6_MEDIUM, rapid_package};
    for (keep, remove) in [
        (RAPID_DEFAULT, RAPID_V6_MEDIUM),
        (RAPID_V6_MEDIUM, RAPID_DEFAULT),
        (RAPID_DEFAULT, RAPID_V5_SERVER),
    ] {
        let fixture = Fixture::new().await;
        let dir = fixture.service.rapid_directory();
        fs::create_dir_all(&dir).unwrap();
        for id in [keep, remove] {
            for entry in rapid_package(id).unwrap() {
                File::create(dir.join(entry.file_name))
                    .unwrap()
                    .set_len(entry.size)
                    .unwrap();
            }
            let model = fixture.settings.pool().unwrap().asset(id).unwrap().clone();
            set_download_state(&fixture.settings, &model, ModelInstallState::Ready, None).unwrap();
        }
        fixture.service.delete_model(remove).await.unwrap();
        assert!(
            rapid_package(keep)
                .unwrap()
                .iter()
                .all(|entry| bs_storage::rapid_file_present(&dir, entry))
        );
        let pool = fixture.settings.pool().unwrap();
        assert_eq!(
            pool.asset(keep).unwrap().install_state,
            ModelInstallState::Ready
        );
        assert_eq!(
            pool.asset(remove).unwrap().install_state,
            ModelInstallState::NotInstalled
        );
        assert!(
            !dir.join(rapid_package(remove).unwrap()[0].file_name)
                .exists()
        );
    }
}

#[test]
fn cancelling_a_queued_rapid_import_keeps_the_package_reserved() {
    use bs_core::catalog::{RAPID_DEFAULT, RAPID_DICTIONARY};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let fixture = Fixture::new().await;
        let (release, wait) = std::sync::mpsc::channel();
        let (started, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        ready.await.unwrap();
        let input = fixture.paths.data_root.join(RAPID_DICTIONARY);
        let mut import = Box::pin(fixture.service.attach_local_file(RAPID_DEFAULT, &input));
        tokio::select! {
            biased;
            result = &mut import => panic!("import completed before the worker was available: {result:?}"),
            () = std::future::ready(()) => (),
        }
        drop(import);
        let result = fixture.service.delete_model(RAPID_DEFAULT).await;
        release.send(()).unwrap();
        blocker.await.unwrap();
        assert!(matches!(result, Err(ModelDownloadError::Busy)));
        // Drain the queued import before the fixture's temporary directory disappears.
        tokio::task::spawn_blocking(|| ()).await.unwrap();
    });
}

struct Fixture {
    _tmp: tempfile::TempDir,
    paths: AppDataPaths,
    settings: Arc<JsonSettingsStore>,
    service: Arc<ModelDownloadService>,
    listener: TcpListener,
}

impl Fixture {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppDataPaths::resolve(&StartupOptions {
            isolated: true,
            data_root: Some(tmp.path().into()),
        })
        .unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let settings = Arc::new(JsonSettingsStore::open(&paths).unwrap());
        let service = Arc::new(ModelDownloadService::new(&paths, settings.clone()));
        Self {
            _tmp: tmp,
            paths,
            settings,
            service,
            listener,
        }
    }

    fn asset(&self) -> ModelAsset {
        let mut model = self.settings.pool().unwrap().asset(ID).unwrap().clone();
        let address = self.listener.local_addr().unwrap();
        let source = model.download.as_mut().unwrap();
        source.primary_url = format!("http://{address}/primary");
        source.mirror_url = Some(format!("http://{address}/mirror"));
        source.sha256 = format!("{:X}", Sha256::digest(CONTENT));
        model
    }

    fn state(&self) -> ModelInstallState {
        self.settings
            .pool()
            .unwrap()
            .asset(ID)
            .unwrap()
            .install_state
    }

    async fn request(&self, path: &str) -> (TcpStream, String) {
        timeout(Duration::from_secs(5), async {
            let (mut socket, _) = self.listener.accept().await.unwrap();
            let mut data = Vec::new();
            while !data.ends_with(b"\r\n\r\n") {
                assert!(socket.read_buf(&mut data).await.unwrap() > 0);
                assert!(data.len() < 8192);
            }
            let headers = String::from_utf8(data).unwrap();
            assert!(
                headers.starts_with(&format!("GET {path} HTTP/1.1\r\n")),
                "{headers}"
            );
            (socket, headers)
        })
        .await
        .unwrap()
    }
}

async fn reply(socket: &mut TcpStream, status: &str, extra: &str, data: &[u8]) {
    let headers = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
        data.len()
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    socket.write_all(data).await.unwrap();
    socket.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_primary_falls_back_resumes_verifies_and_installs_atomically() {
    let fixture = Fixture::new().await;
    let asset = fixture.asset();
    let (_, dest) = fixture.service.destination(&asset).unwrap();
    let part = dest.with_added_extension("part");
    fs::create_dir_all(&fixture.paths.models_dir).unwrap();
    fs::write(&part, &CONTENT[..4]).unwrap();
    let mut progress = fixture.service.subscribe();
    let task = fixture.service.start(asset, false).unwrap();
    let (mut primary, headers) = fixture.request("/primary").await;
    assert!(headers.contains("range: bytes=4-"));
    assert!(headers.contains(&format!("user-agent: {APP_NAME}/{APP_VERSION}")));
    assert!(fixture.service.is_downloading(ID));
    assert!(!dest.exists());
    reply(&mut primary, "404 Not Found", "", b"unavailable").await;
    let (mut mirror, headers) = fixture.request("/mirror").await;
    assert!(headers.contains("range: bytes=4-"));
    let range = format!(
        "Content-Range: bytes 4-{}/{}\r\n",
        CONTENT.len() - 1,
        CONTENT.len()
    );
    reply(&mut mirror, "206 Partial Content", &range, &CONTENT[4..]).await;
    assert_eq!(task.await.unwrap().unwrap(), dest);
    assert_eq!(fs::read(&dest).unwrap(), CONTENT);
    assert!(!part.exists());
    assert_eq!(fixture.state(), ModelInstallState::Ready);
    let mut events = Vec::new();
    while let Ok(event) = progress.try_recv() {
        events.push(event);
    }
    assert_eq!(
        events.first().unwrap().state,
        ModelInstallState::Downloading
    );
    assert!(
        events
            .iter()
            .any(|event| event.state == ModelInstallState::Downloading
                && event.bytes_downloaded == CONTENT.len() as u64)
    );
    let final_event = events.last().unwrap();
    assert_eq!(final_event.state, ModelInstallState::Ready);
    assert_eq!(final_event.percent, Some(100));

    for _ in 0..2 {
        fixture.service.delete_model(ID).await.unwrap();
        assert_eq!(fixture.state(), ModelInstallState::NotInstalled);
        assert!(!dest.exists());
    }
}

#[tokio::test]
async fn unexpected_hash_discards_partial_and_persists_error() {
    let fixture = Fixture::new().await;
    let asset = fixture.asset();
    let (_, dest) = fixture.service.destination(&asset).unwrap();
    let task = fixture.service.start(asset, false).unwrap();
    let (mut socket, _) = fixture.request("/primary").await;
    reply(&mut socket, "200 OK", "", b"unrelated response").await;
    assert!(matches!(
        task.await.unwrap(),
        Err(ModelDownloadError::Checksum)
    ));
    assert!(!dest.with_added_extension("part").exists());
    assert!(!dest.exists());
    assert_eq!(fixture.state(), ModelInstallState::Error);
    assert_eq!(
        JsonSettingsStore::open(&fixture.paths)
            .unwrap()
            .pool()
            .unwrap()
            .asset(ID)
            .unwrap()
            .install_state,
        ModelInstallState::Error
    );
}

#[tokio::test]
async fn cancel_releases_file_and_removes_partial_before_retry() {
    let fixture = Fixture::new().await;
    let asset = fixture.asset();
    let (_, dest) = fixture.service.destination(&asset).unwrap();
    let mut progress = fixture.service.subscribe();
    let task = fixture.service.start(asset.clone(), false).unwrap();
    let (mut socket, _) = fixture.request("/primary").await;
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 300\r\n\r\nGGUF")
        .await
        .unwrap();
    timeout(Duration::from_secs(4), async {
        while progress.recv().await.unwrap().bytes_downloaded == 0 {}
    })
    .await
    .unwrap();
    assert!(dest.with_added_extension("part").is_file());
    fixture.service.cancel(ID);
    assert!(matches!(
        task.await.unwrap(),
        Err(ModelDownloadError::Cancelled)
    ));
    assert!(!dest.exists());
    assert!(!dest.with_added_extension("part").exists());
    assert!(!fixture.service.is_downloading(ID));
    assert_eq!(fixture.state(), ModelInstallState::NotInstalled);
    let retry = fixture.service.start(asset, false).unwrap();
    let (mut next, headers) = fixture.request("/primary").await;
    assert!(!headers.contains("range:"));
    reply(&mut next, "200 OK", "", CONTENT).await;
    retry.await.unwrap().unwrap();
}

#[tokio::test]
async fn imports_are_idempotent_and_repeated_removal_preserves_original_files() {
    let fixture = Fixture::new().await;
    let gguf = fixture.paths.data_root.join("user.GGUF");
    let onnx = fixture.paths.data_root.join("user.onnx");
    let empty = fixture.paths.data_root.join("empty.onnx");
    fs::write(&gguf, CONTENT).unwrap();
    fs::write(&onnx, b"onnx fixture").unwrap();
    fs::write(&empty, b"").unwrap();
    assert!(matches!(
        fixture.service.import_local_ocr(&empty),
        Err(ModelDownloadError::InvalidOnnx)
    ));
    assert!(matches!(
        fixture.service.import_local_gguf(&onnx, "invalid"),
        Err(ModelDownloadError::InvalidGguf)
    ));
    let imported = fixture
        .service
        .import_local_gguf(&gguf, "Personal GGUF")
        .unwrap();
    assert_eq!(imported.name, "Personal GGUF");
    assert_eq!(
        fixture
            .service
            .import_local_gguf(&gguf, "Duplicate")
            .unwrap()
            .id,
        imported.id
    );
    let ocr = fixture.service.import_local_ocr(&onnx).unwrap();
    assert_eq!(ocr.provider_key, "rapidocr-multilang");
    for model in [imported, ocr] {
        assert!(bs_core::ProviderRegistry::supports_asset(&model));
        let mut incompatible = model.clone();
        incompatible.source = bs_core::ModelSource::Cloud;
        assert!(!bs_core::ProviderRegistry::supports_asset(&incompatible));
        assert_eq!(model.install_state, ModelInstallState::Imported);
        let before = fixture.settings.pool().unwrap();
        let mut expected = before.bindings()[&ModuleId::Capture].clone();
        let mut binding = expected.clone();
        if model.kind == ModelKind::Ocr {
            expected.ocr_model_id = None;
            binding.ocr_model_id = Some(model.id.clone());
        } else {
            expected.translation_model_id = None;
            binding.translation_model_id = Some(model.id.clone());
        }
        fixture
            .settings
            .bind_module_confirming(binding, Some(model.kind))
            .unwrap();
        let bound = fixture.settings.pool().unwrap();
        let active = match model.kind {
            ModelKind::Ocr => bound.resolve_module_ocr(ModuleId::Capture),
            ModelKind::Translation => bound.resolve_module_translation(ModuleId::Capture),
        };
        assert_eq!(active.unwrap().asset.id, model.id);
        for _ in 0..2 {
            fixture.service.delete_model(&model.id).await.unwrap();
        }
        let pool = fixture.settings.pool().unwrap();
        assert!(pool.asset(&model.id).is_err());
        // Removing a model must clear exactly its route. A previously
        // inherited OCR choice is now explicit and must survive text removal.
        assert_eq!(pool.bindings()[&ModuleId::Capture], expected);
        assert!(pool.resolve_module_translation(ModuleId::Capture).is_none());
        assert!(
            pool.unconfirmed_translation_modules()
                .contains(&ModuleId::Capture)
        );
        match model.kind {
            ModelKind::Translation => assert_eq!(
                pool.resolve_module_ocr(ModuleId::Capture).unwrap().asset.id,
                before
                    .resolve_module_ocr(ModuleId::Capture)
                    .unwrap()
                    .asset
                    .id
            ),
            ModelKind::Ocr => {
                assert!(pool.resolve_module_ocr(ModuleId::Capture).is_none());
                assert!(pool.unconfirmed_ocr_modules().contains(&ModuleId::Capture));
            }
        }
    }
    assert_eq!(fs::read(gguf).unwrap(), CONTENT);
    assert_eq!(fs::read(onnx).unwrap(), b"onnx fixture");
}

#[tokio::test]
async fn built_in_attachment_preserves_a_user_file_at_the_managed_path_even_on_repeat_delete() {
    let fixture = Fixture::new().await;
    let asset = fixture.asset();
    let (_, dest) = fixture.service.destination(&asset).unwrap();
    fs::create_dir_all(&fixture.paths.models_dir).unwrap();
    fs::write(&dest, CONTENT).unwrap();
    fixture.service.attach_local_file(ID, &dest).await.unwrap();
    assert_eq!(fixture.state(), ModelInstallState::Imported);
    for _ in 0..2 {
        fixture.service.delete_model(ID).await.unwrap();
        assert_eq!(fixture.state(), ModelInstallState::NotInstalled);
        assert_eq!(fs::read(&dest).unwrap(), CONTENT);
    }
}
