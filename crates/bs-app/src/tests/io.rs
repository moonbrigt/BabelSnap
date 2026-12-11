use std::{
    io::{Read, Write},
    path::Path,
};

use bs_docs::{DocsError, DocumentRequest, DocumentStage, InPlaceImageRenderer};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::io_work::{ImageInput, IoCommand, IoEvent};

fn configure(fixture: &Fixture, endpoint: &str, image: bool) {
    let service = &fixture.service;
    service
        .save_model(draft(
            "openai-compatible",
            "openai-compatible",
            endpoint,
            KEY,
        ))
        .unwrap();
    let mut binding = service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    if image {
        let mut vision = draft("cloud-vision-ocr", "cloud-vision-ocr", endpoint, KEY);
        vision.kind = ModelKind::Ocr;
        service.save_model(vision).unwrap();
        binding.ocr_model_id = Some("cloud-vision-ocr".into());
    }
    service.select_module_binding(binding, true).unwrap();
}

fn languages() -> DocumentRequest {
    DocumentRequest {
        source_language: "auto".into(),
        target_language: "en".into(),
        model_id: None,
    }
}

fn image() -> Vec<u8> {
    InPlaceImageRenderer::encode_rgba(160, 80, [245, 245, 245, 255].repeat(160 * 80)).unwrap()
}

const OCR_REPLY: &str = r#"{\"lines\":[{\"text\":\"Alpha\",\"points\":[{\"x\":10,\"y\":10},{\"x\":90,\"y\":10},{\"x\":90,\"y\":28},{\"x\":10,\"y\":28}]},{\"text\":\"Beta\",\"points\":[{\"x\":10,\"y\":40},{\"x\":90,\"y\":40},{\"x\":90,\"y\":58},{\"x\":10,\"y\":58}]}]}"#;

#[tokio::test]
async fn capture_translation_uses_only_capture_confirmation_and_records_capture_history() {
    let f = Fixture::new(true);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let mut vision = draft("cloud-vision-ocr", "cloud-vision-ocr", &endpoint, KEY);
    vision.kind = ModelKind::Ocr;
    f.service.save_model(vision).unwrap();
    f.service
        .save_model(draft(
            "openai-compatible",
            "openai-compatible",
            &endpoint,
            KEY,
        ))
        .unwrap();
    let mut binding = f.service.binding(ModuleId::Capture).unwrap();
    binding.ocr_model_id = Some("cloud-vision-ocr".into());
    binding.translation_model_id = Some("openai-compatible".into());
    binding.target_language = "en".into();
    f.service.select_module_binding(binding, true).unwrap();
    assert!(
        f.service
            .snapshot()
            .unwrap()
            .unconfirmed_translation_modules
            .contains(&ModuleId::IoTranslate)
    );
    let service = f.service.clone();
    let frame = bs_platform::CapturedFrame {
        width: 160,
        height: 80,
        rgba: [245, 245, 245, 255].repeat(160 * 80),
    };
    let job = tokio::spawn(async move { service.translate_capture(frame.into()).await });
    let mut ocr = accept_request(&server, "data:image/png;base64").await;
    reply(&mut ocr, OCR_REPLY).await;
    for _ in 0..2 {
        let (mut stream, body) = mock::accept_request_body(&server).await;
        assert!(body.contains("Alpha") || body.contains("Beta"));
        assert!(body.contains("to en."));
        reply(&mut stream, "translated").await;
    }
    let result = job.await.unwrap().unwrap();
    assert_ne!(result.original_rgba, result.translated_rgba);
    configure(&f, &endpoint, true);
    let path = f.paths.data_root.join("parity.png");
    fs::write(&path, image()).unwrap();
    let bytes = crate::io_work::read_image_file(&path).unwrap();
    let service = f.service.clone();
    let file_job = tokio::spawn(async move {
        service
            .translate_image_bytes(bytes, &languages(), &CancellationToken::new())
            .await
    });
    let mut ocr = accept_request(&server, "data:image/png;base64").await;
    reply(&mut ocr, OCR_REPLY).await;
    for _ in 0..2 {
        let (mut stream, _) = mock::accept_request_body(&server).await;
        reply(&mut stream, "translated").await;
    }
    let file = file_job.await.unwrap().unwrap();
    assert_eq!(result.source_text, file.source_text);
    assert_eq!(result.translated_text, file.translated_text);
    assert_eq!(result.translated_rgba, file.translated_rgba);
    assert_eq!(result.translated_png, file.translated_png);
    let entries = f.service.search_history(&HistoryQuery::default()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].content.source_kind,
        bs_core::HistorySourceKind::Capture
    );
    assert_eq!(entries[0].content.target_language, "en");
}

#[tokio::test]
async fn image_file_runs_ocr_and_ordered_translation_then_saves_and_links_history() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        true,
    );
    let input = fixture.paths.data_root.join("original.png");
    fs::write(&input, image()).unwrap();

    let (commands, mut events, controller) = fixture.start();
    commands
        .send(Command::Io(IoCommand::TranslateImage(
            1,
            ImageInput::File {
                bytes: crate::io_work::read_image_file(&input).unwrap(),
                path: input,
            },
            languages(),
        )))
        .unwrap();
    let mut ocr = accept_request(&server, "data:image/png;base64").await;
    reply(&mut ocr, OCR_REPLY).await;
    let (first, first_body) = mock::accept_request_body(&server).await;
    // Both translations must start before either reply is returned.
    let (second, second_body) = mock::accept_request_body(&server).await;
    let (mut alpha, mut beta) = if first_body.contains("Alpha") {
        assert!(second_body.contains("Beta"));
        (first, second)
    } else {
        assert!(second_body.contains("Alpha") && first_body.contains("Beta"));
        (second, first)
    };
    reply(&mut beta, "Second").await;
    reply(&mut alpha, "First").await;
    let event = next(&mut events, |event| {
        matches!(event, Event::Io(IoEvent::Image(1, _)))
    })
    .await;
    let Event::Io(IoEvent::Image(_, outcome)) = event else {
        unreachable!()
    };
    let outcome = outcome.unwrap();
    assert_eq!(outcome.result.translated_text, "First\nSecond");
    assert_eq!(outcome.result.original_rgba.len(), 160 * 80 * 4);
    assert_ne!(outcome.result.original_rgba, outcome.result.translated_rgba);
    commands
        .send(Command::Io(IoCommand::SaveImage(outcome.export.clone())))
        .unwrap();
    let Event::Exported(path) =
        next(&mut events, |event| matches!(event, Event::Exported(_))).await
    else {
        unreachable!()
    };
    assert_eq!(fs::read(&path).unwrap(), outcome.export.png.as_ref());
    let history = fixture
        .service
        .search_history(&HistoryQuery {
            source_kind: Some(HistorySourceKind::IoImage),
            ..HistoryQuery::default()
        })
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content.result_file_path.as_ref(), Some(&path));
    assert_eq!(history[0].content.translated_text, "First\nSecond");
    assert!(history[0].content.ocr_engine_name.is_some());
    commands.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn image_corrupt_pool_blocks_before_ocr_and_cancel_closes_translation_requests() {
    let corrupt = Fixture::new(true);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let result = corrupt
        .service
        .translate_image_bytes(image(), &languages(), &CancellationToken::new())
        .await;
    assert!(matches!(
        result,
        Err(AppError::Storage(
            bs_storage::StorageError::TranslationModelUnconfirmed(MODULE)
        ))
    ));
    assert!(corrupt.service.current_network().is_none());

    let fixture = Fixture::new(false);
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        true,
    );
    let stop = CancellationToken::new();
    let run = async {
        let result = fixture
            .service
            .translate_image_bytes(image(), &languages(), &stop)
            .await;
        assert!(matches!(result, Err(AppError::Docs(DocsError::Cancelled))));
    };
    let serve = async {
        let mut ocr = accept_request(&server, "data:image/png;base64").await;
        reply(&mut ocr, OCR_REPLY).await;
        let (mut first, _) = mock::accept_request_body(&server).await;
        let (mut second, _) = mock::accept_request_body(&server).await;
        stop.cancel();
        assert_disconnected(&mut first).await;
        assert_disconnected(&mut second).await;
    };
    tokio::join!(run, serve);
    assert!(
        fixture
            .service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
}

fn word_file(path: &Path) {
    let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
    archive
        .start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    archive.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hello document</w:t></w:r></w:p></w:body></w:document>"#).unwrap();
    archive.finish().unwrap();
}

#[tokio::test]
async fn documents_stage_before_queue_translate_export_and_record_history() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        false,
    );
    let input = fixture.paths.data_root.join("test.docx");
    word_file(&input);
    let mut job = fixture
        .service
        .submit_document(&input, languages(), CancellationToken::new())
        .await
        .unwrap();
    let staged = fixture.paths.data_root.join("jobs").join(&job.id);
    assert_eq!(job.progress.borrow().stage, DocumentStage::Queued);
    assert_eq!(
        fs::read(staged.join("input.docx")).unwrap(),
        fs::read(&input).unwrap()
    );
    fs::remove_file(input).unwrap();
    job.progress
        .wait_for(|event| event.stage == DocumentStage::Extracting)
        .await
        .unwrap();
    let mut socket = accept_request(&server, "Hello document").await;
    assert_eq!(job.progress.borrow().stage, DocumentStage::Translating);
    let results = fixture
        .service
        .settings
        .general()
        .unwrap()
        .results_directory;
    fs::create_dir_all(&results).unwrap();
    fs::write(results.join("test_translated.docx"), b"existing").unwrap();
    reply(&mut socket, "Translated document").await;
    let writing = job
        .progress
        .wait_for(|event| {
            matches!(
                event.stage,
                DocumentStage::Writing | DocumentStage::Completed
            )
        })
        .await
        .unwrap()
        .stage;
    assert!(matches!(
        writing,
        DocumentStage::Writing | DocumentStage::Completed
    ));
    let done = timeout(
        Duration::from_secs(5),
        job.progress.wait_for(|event| event.stage.is_terminal()),
    )
    .await
    .unwrap()
    .unwrap()
    .clone();
    assert_eq!(done.stage, DocumentStage::Completed, "{done:?}");
    let output = done.output_path.unwrap();
    assert_eq!(output.file_name().unwrap(), "test_translated-1.docx");
    assert_eq!(
        fs::read(results.join("test_translated.docx")).unwrap(),
        b"existing"
    );
    assert!(!staged.exists());
    let mut archive = zip::ZipArchive::new(fs::File::open(&output).unwrap()).unwrap();
    let mut content = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut content)
        .unwrap();
    assert!(
        content.contains("<w:b/>") && content.contains("Translated document"),
        "{content}"
    );
    let history = fixture
        .service
        .search_history(&HistoryQuery {
            source_kind: Some(HistorySourceKind::IoDocument),
            ..HistoryQuery::default()
        })
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content.result_file_path.as_ref(), Some(&output));
}

#[tokio::test]
async fn cancelling_active_and_waiting_documents_removes_staging_and_creates_no_result() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        false,
    );
    let input = fixture.paths.data_root.join("test.docx");
    word_file(&input);
    let mut active = fixture
        .service
        .submit_document(&input, languages(), CancellationToken::new())
        .await
        .unwrap();
    let mut socket = accept_request(&server, "Hello document").await;
    let mut waiting = fixture
        .service
        .submit_document(&input, languages(), CancellationToken::new())
        .await
        .unwrap();
    fixture.service.cancel_document(&waiting.id);
    let done = timeout(
        Duration::from_secs(5),
        waiting.progress.wait_for(|event| event.stage.is_terminal()),
    )
    .await
    .unwrap()
    .unwrap()
    .clone();
    assert_eq!(done.stage, DocumentStage::Cancelled);
    assert!(
        !fixture
            .paths
            .data_root
            .join("jobs")
            .join(waiting.id)
            .exists()
    );
    fixture.service.cancel_document(&active.id);
    assert_disconnected(&mut socket).await;
    let done = timeout(
        Duration::from_secs(5),
        active.progress.wait_for(|event| event.stage.is_terminal()),
    )
    .await
    .unwrap()
    .unwrap()
    .clone();
    assert_eq!(done.stage, DocumentStage::Cancelled);
    assert!(
        !fixture
            .paths
            .data_root
            .join("jobs")
            .join(active.id)
            .exists()
    );
    assert!(
        fixture
            .service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn document_controller_cancels_one_ticket_and_completes_the_other() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        false,
    );
    let input = fixture.paths.data_root.join("multiple.docx");
    word_file(&input);
    let (commands, mut events, controller) = fixture.start();
    commands
        .send(Command::Io(IoCommand::SubmitDocument(
            1,
            input.clone(),
            languages(),
        )))
        .unwrap();
    let mut socket = accept_request(&server, "Hello document").await;
    commands
        .send(Command::Io(IoCommand::SubmitDocument(
            2,
            input,
            languages(),
        )))
        .unwrap();
    let Event::Io(IoEvent::Document(2, waiting)) = next(&mut events, |event| {
        matches!(event, Event::Io(IoEvent::Document(2, _)))
    })
    .await
    else {
        unreachable!()
    };
    let waiting = waiting.unwrap();
    assert_eq!(waiting.stage, DocumentStage::Queued);
    commands
        .send(Command::Io(IoCommand::CancelDocument(
            2,
            Some(waiting.job_id),
        )))
        .unwrap();
    next(&mut events, |event| {
        matches!(
            event, Event::Io(IoEvent::Document(2, Ok(job))) if job.stage == DocumentStage::Cancelled
        )
    })
    .await;
    reply(&mut socket, "Translated independently").await;
    next(&mut events, |event| {
        matches!(
            event, Event::Io(IoEvent::Document(1, Ok(job))) if job.stage == DocumentStage::Completed
        )
    })
    .await;
    assert_eq!(
        fixture
            .service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .len(),
        1
    );
    commands.send(Command::Stop).unwrap();
    controller.await.unwrap();
}
