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
async fn rapid_files_reuse_only_matching_bytes_and_fetch_missing_or_corrupt_files() {
    let fixture = Fixture::new().await;
    let directory = fixture.service.rapid_directory();
    fs::create_dir_all(&directory).unwrap();
    let source = fixture.asset().download.unwrap();
    let client = download_client().unwrap();
    let cancel = CancellationToken::new();
    let files = bs_core::catalog::RAPID_V6_MEDIUM_FILES;
    for (i, entry) in files.iter().enumerate() {
        let path = directory.join(entry.file_name);
        if i == 1 || i == 2 {
            fs::write(&path, CONTENT).unwrap();
        } else if i == 3 {
            fs::write(&path, vec![0; CONTENT.len()]).unwrap();
        }
        let transfer = rapid_package::download_file(
            &client,
            &source,
            CONTENT.len() as u64,
            &path,
            &[],
            &cancel,
            |_| {},
        );
        if i == 1 || i == 2 {
            // No server reply: any network transfer would time out.
            timeout(Duration::from_secs(3), transfer)
                .await
                .unwrap()
                .unwrap();
        } else {
            let serve = async {
                let (mut socket, _) = fixture.request("/primary").await;
                reply(&mut socket, "200 OK", "", CONTENT).await;
            };
            let (result, ()) = tokio::join!(transfer, serve);
            result.unwrap();
        }
        assert_eq!(fs::read(path).unwrap(), CONTENT);
    }
}

#[tokio::test]
async fn rapid_download_protects_a_different_import_at_its_managed_destination() {
    let fixture = Fixture::new().await;
    let dir = fixture.service.rapid_directory();
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(bs_core::catalog::RAPID_V6_MEDIUM_FILES[2].file_name);
    let original = vec![42; CONTENT.len()];
    fs::write(&path, &original).unwrap();
    let second = ModelDownloadService::new(
        &fixture.paths,
        Arc::new(JsonSettingsStore::open(&fixture.paths).unwrap()),
    );
    let other = second.import_local_ocr(&path).unwrap();
    assert_ne!(other.id, RAPID_MULTILANG);
    let pool = rapid_package::package_pool(&fixture.settings).unwrap();
    let mut source = fixture.asset().download.unwrap();
    source.file_name = path.file_name().unwrap().to_str().unwrap().into();
    let result = rapid_package::download_file(
        &download_client().unwrap(),
        &source,
        CONTENT.len() as u64,
        &path,
        pool.assets(),
        &CancellationToken::new(),
        |_| {},
    )
    .await;
    assert!(matches!(result, Err(ModelDownloadError::Existing)));
    assert_eq!(fs::read(path).unwrap(), original);
    assert_eq!(
        fixture.settings.pool().unwrap().asset(&other.id).unwrap(),
        &other
    );
}

#[tokio::test]
async fn deleted_import_can_be_repaired_but_a_reappearing_file_is_protected() {
    let fixture = Fixture::new().await;
    let dir = fixture.service.rapid_directory();
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(bs_core::catalog::RAPID_V6_MEDIUM_FILES[2].file_name);
    let asset = register_extension(&fixture, &path);
    let source = fixture.asset().download.unwrap();
    let client = download_client().unwrap();
    let cancel = CancellationToken::new();
    for restore in [true, false] {
        let transfer = rapid_package::download_file(
            &client,
            &source,
            CONTENT.len() as u64,
            &path,
            std::slice::from_ref(&asset),
            &cancel,
            |_| {},
        );
        let serve = async {
            let (mut socket, _) = fixture.request("/primary").await;
            if restore {
                fs::write(&path, b"original").unwrap();
            }
            reply(&mut socket, "200 OK", "", CONTENT).await;
        };
        let (result, ()) = tokio::join!(transfer, serve);
        if restore {
            assert!(matches!(result, Err(ModelDownloadError::Existing)));
            assert_eq!(fs::read(&path).unwrap(), b"original");
            fs::remove_file(&path).unwrap();
        } else {
            result.unwrap();
            assert_eq!(fs::read(&path).unwrap(), CONTENT);
        }
    }
}

fn register_extension(fixture: &Fixture, path: &Path) -> ModelAsset {
    let mut asset = fixture
        .settings
        .pool()
        .unwrap()
        .asset(RAPID_MULTILANG)
        .unwrap()
        .clone();
    asset.local_file_path = Some(path.into());
    asset.install_state = ModelInstallState::Imported;
    fixture
        .settings
        .update_pool(|pool| pool.upsert_asset(asset.clone()))
        .unwrap();
    asset
}

#[tokio::test]
async fn failed_import_verification_persists_error_and_allows_in_place_recovery() {
    let fixture = Fixture::new().await;
    let path = fixture.paths.data_root.join("import.onnx");
    fs::write(&path, b"damaged").unwrap();
    let asset = register_extension(&fixture, &path);
    let source = fixture.asset().download.unwrap();
    let cancel = CancellationToken::new();
    assert!(matches!(
        fixture
            .service
            .verify_imported(&asset, &source, &cancel)
            .await,
        Err(ModelDownloadError::Checksum)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"damaged");
    let pool = JsonSettingsStore::open(&fixture.paths)
        .unwrap()
        .pool()
        .unwrap();
    let failed = pool.asset(RAPID_MULTILANG).unwrap();
    assert_eq!(failed.install_state, ModelInstallState::Error);
    assert_eq!(failed.local_file_path.as_ref(), Some(&path));
    fs::write(&path, CONTENT).unwrap();
    assert_eq!(
        fixture
            .service
            .verify_imported(failed, &source, &cancel)
            .await
            .unwrap(),
        Some(path)
    );
    assert_eq!(
        fixture
            .settings
            .pool()
            .unwrap()
            .asset(RAPID_MULTILANG)
            .unwrap(),
        &asset
    );
}

#[tokio::test]
async fn cancelling_import_hash_keeps_registration_and_never_reports_success() {
    let fixture = Fixture::new().await;
    let path = fixture.paths.data_root.join("import.onnx");
    fs::File::create(&path)
        .unwrap()
        .set_len(16 * 1024 * 1024)
        .unwrap();
    let asset = register_extension(&fixture, &path);
    let source = asset.download.as_ref().unwrap();
    let cancel = CancellationToken::new();
    let check = fixture.service.verify_imported(&asset, source, &cancel);
    tokio::pin!(check);
    tokio::select! {
        biased;
        result = &mut check => panic!("unexpected completion: {result:?}"),
        _ = tokio::task::yield_now() => cancel.cancel(),
    }
    assert!(matches!(
        timeout(Duration::from_secs(1), check).await.unwrap(),
        Err(ModelDownloadError::Cancelled)
    ));
    assert_eq!(
        fixture
            .settings
            .pool()
            .unwrap()
            .asset(RAPID_MULTILANG)
            .unwrap(),
        &asset
    );
    assert_eq!(fs::metadata(path).unwrap().len(), 16 * 1024 * 1024);
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn imported_recognizer_link_is_rejected_even_with_matching_content() {
    let fixture = Fixture::new().await;
    let target = fixture.paths.data_root.join("target.onnx");
    let link = fixture.paths.data_root.join("registered.onnx");
    fs::write(&target, CONTENT).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&target, &link).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let asset = register_extension(&fixture, &link);
    assert!(!rapid_recognizer_present(&asset));
    let source = fixture.asset().download.unwrap();
    assert!(matches!(
        fixture
            .service
            .verify_imported(&asset, &source, &CancellationToken::new())
            .await,
        Err(ModelDownloadError::Existing)
    ));
    assert_eq!(fs::read(target).unwrap(), CONTENT);
    assert!(link.symlink_metadata().unwrap().is_symlink());
}

#[tokio::test]
#[ignore = "requires the local RapidOCR base and medium packages"]
async fn rapid_extension_completes_base_and_preserves_import() {
    use bs_core::catalog::{
        RAPID_DEFAULT, RAPID_DIRECTORY, RAPID_V6_MEDIUM, RAPID_V6_MEDIUM_FILES,
    };
    let fixture = Fixture::new().await;
    let source = PathBuf::from(std::env::var_os("BS_TEST_RAPIDOCR_MODELS_DIR").unwrap())
        .join(RAPID_DIRECTORY);
    let directory = fixture.service.rapid_directory();
    fs::create_dir_all(&directory).unwrap();
    for id in [RAPID_DEFAULT, RAPID_V6_MEDIUM] {
        for entry in package_files(id).unwrap() {
            fs::copy(
                source.join(entry.file_name),
                directory.join(entry.file_name),
            )
            .unwrap();
        }
    }
    let recognizer = directory.join(RAPID_V6_MEDIUM_FILES[2].file_name);
    for id in [RAPID_MULTILANG, RAPID_V6_MEDIUM] {
        fixture
            .service
            .start_download(id, false)
            .unwrap()
            .await
            .unwrap()
            .unwrap();
    }
    let pool = fixture.settings.pool().unwrap();
    for id in [RAPID_DEFAULT, RAPID_MULTILANG, RAPID_V6_MEDIUM] {
        assert_eq!(
            pool.asset(id).unwrap().install_state,
            ModelInstallState::Ready
        );
    }
    assert_eq!(
        pool.asset(RAPID_MULTILANG)
            .unwrap()
            .local_file_path
            .as_ref(),
        Some(&recognizer)
    );
    let imported = fixture.paths.data_root.join("imported.onnx");
    fs::copy(&recognizer, &imported).unwrap();
    fixture
        .service
        .attach_local_file(RAPID_MULTILANG, &imported)
        .await
        .unwrap();
    let before = fixture
        .settings
        .pool()
        .unwrap()
        .asset(RAPID_MULTILANG)
        .unwrap()
        .clone();
    fixture
        .service
        .start_download(RAPID_MULTILANG, false)
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fixture
            .settings
            .pool()
            .unwrap()
            .asset(RAPID_MULTILANG)
            .unwrap(),
        &before
    );
    fs::write(&imported, b"changed after import").unwrap();
    let repair = fixture
        .service
        .start_download(RAPID_MULTILANG, false)
        .unwrap()
        .await
        .unwrap();
    assert!(matches!(repair, Err(ModelDownloadError::Checksum)));
    let pool = fixture.settings.pool().unwrap();
    assert_eq!(
        pool.asset(RAPID_DEFAULT).unwrap().install_state,
        ModelInstallState::Ready
    );
    assert_eq!(
        pool.asset(RAPID_MULTILANG).unwrap().install_state,
        ModelInstallState::Error
    );
    fixture.service.delete_model(RAPID_MULTILANG).await.unwrap();
    assert_eq!(fs::read(imported).unwrap(), b"changed after import");
    assert!(
        fixture
            .settings
            .pool()
            .unwrap()
            .asset(RAPID_MULTILANG)
            .unwrap()
            .local_file_path
            .is_none()
    );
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
        (RAPID_DEFAULT, bs_core::catalog::RAPID_V5_ARABIC),
        (bs_core::catalog::RAPID_V5_TH, RAPID_DEFAULT),
        (
            bs_core::catalog::RAPID_V5_KOREAN,
            bs_core::catalog::RAPID_V5_TH,
        ),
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
        for file in rapid_package(remove).unwrap() {
            let shared = rapid_package(keep)
                .unwrap()
                .iter()
                .any(|other| other.file_name == file.file_name);
            assert_eq!(
                dir.join(file.file_name).exists(),
                shared,
                "{remove}: {}",
                file.file_name
            );
        }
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
async fn transfer_diagnostics_distinguish_fatal_responses_restarts_and_exhausted_mirrors() {
    use bs_platform::diagnostics;
    // Keep the process-wide sink separate from concurrent download tests.
    const CHILD: &str = "BS_DOWNLOAD_STATUS_CHILD";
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
    let fixture = Fixture::new().await;
    let _session = diagnostics::start(&fixture.paths.data_root).unwrap();
    diagnostics::set_developer(&fixture.paths.data_root, true).unwrap();
    let client = download_client().unwrap();
    let source = fixture.asset().download.unwrap();
    let part = fixture.paths.data_root.join("test.part");
    for (status, code) in [
        ("403 Forbidden", "unauthorized"),
        ("429 Too Many Requests", "rate_limited"),
    ] {
        let (result, ()) = tokio::join!(
            timeout(
                Duration::from_secs(5),
                fetch(&client, &source, &part, false, |_, _| {})
            ),
            async {
                let (mut socket, _) = fixture.request("/primary").await;
                reply(&mut socket, status, "", b"private vendor body").await;
            }
        );
        assert!(matches!(result.unwrap(), Err(ModelDownloadError::Network)));
        let archive = diagnostics::archive().unwrap();
        let field = format!("http={} ", &status[..3]);
        assert_eq!(archive.logs.matches(&field).count(), 1);
        assert!(
            archive
                .errors
                .lines()
                .any(|line| line.contains("stage=DownloadTransfer ")
                    && line.contains(&field)
                    && line.contains(&format!("outcome={code}")))
        );
        assert!(!archive.logs.contains("private vendor body"));
    }
    fs::write(&part, b"partial").unwrap();
    let (result, ()) = tokio::join!(fetch(&client, &source, &part, false, |_, _| {}), async {
        for (path, status) in [
            ("/primary", "416 Range Not Satisfiable"),
            ("/primary", "503 Unavailable"),
            ("/mirror", "503 Unavailable"),
        ] {
            let (mut socket, headers) = fixture.request(path).await;
            assert_eq!(headers.contains("range: bytes="), status.starts_with("416"));
            reply(&mut socket, status, "", b"").await;
        }
    });
    assert!(matches!(result, Err(ModelDownloadError::Network)));
    let archive = diagnostics::archive().unwrap();
    for status in [416, 503] {
        assert_eq!(
            archive
                .logs
                .lines()
                .filter(|line| line.contains(&format!("http={status} "))
                    && line.contains("outcome=fallback"))
                .count(),
            1
        );
    }
    assert!(
        archive
            .errors
            .lines()
            .any(|line| line.contains("http=503 ") && line.contains("outcome=upstream"))
    );
}

#[tokio::test]
async fn unexpected_hash_discards_partial_and_persists_error() {
    use bs_platform::diagnostics;
    let fixture = Fixture::new().await;
    let _session = diagnostics::start(&fixture.paths.data_root).unwrap();
    diagnostics::set_developer(&fixture.paths.data_root, true).unwrap();
    let asset = fixture.asset();
    let (_, dest) = fixture.service.destination(&asset).unwrap();
    let task = fixture.service.start(asset, false).unwrap();
    let (mut socket, _) = fixture.request("/primary").await;
    reply(&mut socket, "200 OK", "", b"unrelated response").await;
    assert!(matches!(
        task.await.unwrap(),
        Err(ModelDownloadError::Checksum)
    ));
    let archive = diagnostics::archive().unwrap();
    assert!(
        archive
            .logs
            .lines()
            .any(|line| line.contains("stage=DownloadTransfer") && line.contains("http=200"))
    );
    assert!(archive.errors.contains("outcome=checksum"));
    assert!(!archive.logs.contains("unrelated response"));
    assert!(!archive.logs.contains("127.0.0.1"));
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

#[tokio::test]
async fn vision_pair_checks_every_file_resumes_and_preserves_a_shared_import() {
    let fixture = Fixture::new().await;
    let id = bs_core::catalog::QWEN3_VL_4B;
    let model = fixture.settings.pool().unwrap().asset(id).unwrap().clone();
    let pair = model.vision_package().unwrap();
    let address = fixture.listener.local_addr().unwrap();
    let files = pair.sources().map(|(mut source, _)| {
        source.primary_url = format!("http://{address}/{}", source.file_name);
        source.sha256 = format!("{:x}", Sha256::digest(CONTENT));
        (source, CONTENT.len() as u64)
    });
    let service = &fixture.service;
    let dir = fixture.paths.models_dir.join(id);
    let main = dir.join(pair.model.name);
    let projector = dir.join(pair.projector.name);
    let state = || {
        fixture
            .settings
            .pool()
            .unwrap()
            .asset(id)
            .unwrap()
            .install_state
    };
    let download = |cancel| service.download_vision(&model, files.clone(), cancel);
    let mut progress = service.subscribe();
    let bad = async {
        let (mut primary, _) = fixture.request(&format!("/{}", pair.model.name)).await;
        reply(&mut primary, "200 OK", "", CONTENT).await;
        let (mut second, _) = fixture.request(&format!("/{}", pair.projector.name)).await;
        assert!(main.is_file());
        assert_eq!(state(), ModelInstallState::NotInstalled);
        reply(&mut second, "200 OK", "", b"invalid").await;
    };
    let ((failed, _), ()) = tokio::join!(download(CancellationToken::new()), bad);
    assert!(matches!(failed, Err(ModelDownloadError::Checksum)));
    assert!(!projector.exists());
    assert_eq!(state(), ModelInstallState::NotInstalled);
    let cancel = CancellationToken::new();
    let stop = async {
        let (_socket, _) = fixture.request(&format!("/{}", pair.projector.name)).await;
        cancel.cancel();
    };
    let ((result, event), ()) = tokio::join!(download(cancel.clone()), stop);
    assert!(matches!(result, Err(ModelDownloadError::Cancelled)));
    assert_eq!(event.state, ModelInstallState::NotInstalled);
    assert_eq!(state(), ModelInstallState::NotInstalled);
    fs::write(projector.with_added_extension("part"), &CONTENT[..5]).unwrap();
    let resume = async {
        let (mut second, headers) = fixture.request(&format!("/{}", pair.projector.name)).await;
        assert!(headers.to_ascii_lowercase().contains("range: bytes=5-"));
        reply(
            &mut second,
            "206 Partial Content",
            &format!(
                "Content-Range: bytes 5-{}/{}\r\n",
                CONTENT.len() - 1,
                CONTENT.len()
            ),
            &CONTENT[5..],
        )
        .await;
    };
    let ((result, event), ()) = tokio::join!(download(CancellationToken::new()), resume);
    assert_eq!(result.unwrap(), main);
    assert_eq!(event.percent, Some(100));
    assert_eq!(event.bytes_downloaded, 2 * CONTENT.len() as u64);
    assert_eq!(state(), ModelInstallState::Ready);
    assert!(
        std::iter::from_fn(|| progress.try_recv().ok())
            .any(|p| p.bytes_downloaded == CONTENT.len() as u64 && p.percent == Some(50))
    );
    let installed = fixture.settings.pool().unwrap().asset(id).unwrap().clone();
    let verify = |cancel| service.download_vision(&installed, files.clone(), cancel);
    let cancel = CancellationToken::new();
    let ((result, event), ()) = tokio::join!(biased; verify(cancel.clone()), async {
        cancel.cancel();
    });
    assert!(matches!(result, Err(ModelDownloadError::Cancelled)));
    assert_eq!(
        fixture.settings.pool().unwrap().asset(id).unwrap(),
        &installed
    );
    assert_eq!(event.state, ModelInstallState::Ready);

    fs::write(&projector, vec![0; CONTENT.len()]).unwrap();
    let cancel = CancellationToken::new();
    let interrupt_repair = async {
        let (_socket, _) = fixture.request(&format!("/{}", pair.projector.name)).await;
        assert_eq!(state(), ModelInstallState::NotInstalled);
        cancel.cancel();
    };
    let ((result, event), ()) = tokio::join!(verify(cancel.clone()), interrupt_repair);
    assert!(matches!(result, Err(ModelDownloadError::Cancelled)));
    assert_eq!(event.state, ModelInstallState::NotInstalled);
    assert_eq!(fixture.settings.pool().unwrap().asset(id).unwrap(), &model);

    fs::write(&projector, CONTENT).unwrap();
    assert_eq!(download(CancellationToken::new()).await.0.unwrap(), main);
    assert_eq!(state(), ModelInstallState::Ready);
    fs::write(&projector, vec![0; CONTENT.len()]).unwrap();
    let reject = async {
        let (mut socket, _) = fixture.request(&format!("/{}", pair.projector.name)).await;
        reply(&mut socket, "200 OK", "", b"invalid").await;
    };
    let ((failed, _), ()) = tokio::join!(
        service.download_vision(&installed, files.clone(), CancellationToken::new()),
        reject
    );
    assert!(matches!(failed, Err(ModelDownloadError::Checksum)));
    assert_eq!(state(), ModelInstallState::NotInstalled);
    let missing = async {
        let (mut socket, _) = fixture.request(&format!("/{}", pair.projector.name)).await;
        fs::remove_file(&main).unwrap();
        reply(&mut socket, "200 OK", "", CONTENT).await;
    };
    let ((failed, _), ()) = tokio::join!(download(CancellationToken::new()), missing);
    assert!(matches!(failed, Err(ModelDownloadError::File)));
    assert_eq!(state(), ModelInstallState::NotInstalled);
    fs::write(&main, CONTENT).unwrap();
    assert!(download(CancellationToken::new()).await.0.is_ok());
    service.import_local_gguf(&main, "shared").unwrap();
    service.delete_model(id).await.unwrap();
    assert!(main.exists() && !projector.exists());
    assert_eq!(state(), ModelInstallState::NotInstalled);
}
