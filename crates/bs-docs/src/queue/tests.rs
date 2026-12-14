use std::{net::TcpListener, time::Duration};

use bs_core::{ModelSource, StartupOptions};
use bs_ocr::RapidOcrSlot;
use bs_providers::{LocalLlamaRuntime, TranslationHttpClient};
use bs_storage::SecretStore;

use super::*;

fn queue(root: &Path) -> DocumentJobQueue {
    let paths = AppDataPaths::resolve(&StartupOptions {
        isolated: true,
        data_root: Some(root.into()),
    })
    .unwrap();
    let settings = Arc::new(JsonSettingsStore::open(&paths).unwrap());
    let mut general = settings.general().unwrap();
    general.results_directory = root.join("results");
    settings.save_general(&general).unwrap();
    let http = Arc::new(TranslationHttpClient::new().unwrap());
    let secrets = Arc::new(SecretStore::using_platform(&paths));
    let router = Arc::new(TranslationRouter::new(
        settings.clone(),
        secrets.clone(),
        http.clone(),
        Arc::new(LocalLlamaRuntime::new(root, http.clone(), &general)),
    ));
    let ocr = Arc::new(OcrPoolRouter::new(
        settings.clone(),
        secrets,
        http,
        RapidOcrSlot::new(&paths.models_dir, Duration::ZERO),
    ));
    let history = Arc::new(SqliteHistoryStore::new(&paths));
    DocumentJobQueue::new(paths, settings, router, ocr, history)
}

#[tokio::test]
async fn published_file_survives_an_unavailable_history_and_off_never_opens_it() {
    let dir = tempfile::tempdir().unwrap();
    let queue = queue(dir.path());
    let db = &queue.inner.paths.history_db;
    let output = dir.path().join("output.pdf");
    let contents = crate::pdf::tests::raster_pdf(1, 72);
    fs::write(&output, &contents).unwrap();
    let entry = NewHistoryEntry {
        source_kind: HistorySourceKind::IoDocument,
        source_app: None,
        source_language: "en".into(),
        target_language: "zh-Hans".into(),
        source_text: "Hello".into(),
        translated_text: "你好".into(),
        translation_model: "fixture".into(),
        ocr_engine_name: None,
        latency_ms: 0,
        result_file_path: None,
    };
    let publish = |enabled, retention| {
        let mut general = queue.inner.settings.general().unwrap();
        general.history_retention = retention;
        queue.inner.settings.save_general(&general).unwrap();
        let (path, warning) = queue
            .inner
            .publish(
                "translated",
                "pdf",
                &output,
                &CancellationToken::new(),
                enabled,
                entry.clone(),
            )
            .unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), contents);
        let super::HistoryWrite::Finished(saved) = warning else {
            panic!("expected direct write")
        };
        !saved
    };
    assert!(!publish(false, HistoryRetention::Hours24));
    assert!(!publish(true, HistoryRetention::Off));
    // The export started with recording enabled. Off took effect before
    // the published file could be linked to the history database.
    assert!(matches!(
        queue.inner.published_history(true, entry.clone()),
        HistoryWrite::Finished(true)
    ));
    assert!(!db.exists());
    fs::create_dir_all(db).unwrap();
    assert!(publish(true, HistoryRetention::Hours24));
    assert!(!publish(true, HistoryRetention::Off));
}

#[tokio::test]
async fn queued_pdf_never_adopts_a_new_ocr_server() {
    let dir = tempfile::tempdir().unwrap();
    if std::env::var_os("BABELSNAP_PDF_RUNTIME").is_none()
        && PdfDocumentTranslator::resolve(dir.path()).is_err()
    {
        return;
    }
    let queue = queue(dir.path());
    let source = dir.path().join("scan.pdf");
    fs::write(&source, crate::pdf::tests::raster_pdf(1, 72)).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let worker = queue.inner.worker.acquire().await.unwrap();
    let submitted = queue
        .inner
        .settings
        .pool_for_translation(ModuleId::IoTranslate)
        .unwrap();
    let request = DocumentRequest {
        source_language: "auto".into(),
        target_language: "zh-Hans".into(),
        model_id: None,
    };
    let job = queue
        .submit_file(&source, request.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(job.progress.borrow().stage, DocumentStage::Queued);
    queue
        .inner
        .settings
        .update_pool(|pool| {
            let mut profile = pool.asset("cloud-vision-ocr")?.clone();
            profile.id = "test-vision".into();
            profile.source = ModelSource::LocalExternal;
            profile.endpoint = Some(format!("http://{}", listener.local_addr().unwrap()));
            profile.remote_model_name = Some("fixture".into());
            profile.is_built_in = false;
            profile.is_mandatory = false;
            profile.requires_api_key = false;
            let mut binding = pool.bindings()[&ModuleId::IoTranslate].clone();
            binding.ocr_model_id = Some(profile.id.clone());
            pool.upsert_asset(profile)?.bind_module(binding)
        })
        .unwrap();
    // The controller also accepted this document before the OCR change, but
    // its worker did not even start staging until the new binding was saved.
    let deferred = queue
        .submit_snapshot(&source, request, CancellationToken::new(), true, &submitted)
        .await
        .unwrap();
    drop(worker);
    for mut job in [job, deferred] {
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            job.progress.wait_for(|state| state.stage.is_terminal()),
        )
        .await
        .unwrap()
        .unwrap()
        .clone();
        assert_eq!(result.stage, DocumentStage::Failed, "{result:?}");
        assert!(
            matches!(result.error.as_deref(), Some(DocsError::Provider(ProviderError::Validation(text))) if text.contains("OCR"))
        );
        assert!(result.output_path.is_none());
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
