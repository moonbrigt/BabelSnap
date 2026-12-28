use std::{
    io::{Read, Write},
    path::Path,
};

use bs_docs::{DocsError, DocumentRequest, DocumentStage, InPlaceImageRenderer};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::io_work::{ImageInput, IoCommand, IoEvent, IoUpdate, IoWork};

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
async fn overlay_matches_export_without_reencoding_or_returning_a_second_original() {
    use crate::capture::{CaptureTranslation, CaptureWork};

    let f = Fixture::new(true);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &f,
        &format!("http://{}", server.local_addr().unwrap()),
        true,
    );
    let source = std::sync::Arc::new(bs_platform::CapturedFrame {
        width: 160,
        height: 80,
        rgba: [245, 245, 245, 255].repeat(160 * 80),
    });
    let mut results = Vec::new();
    for overlay in [false, true] {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let request = if overlay {
            CaptureWork::translate_overlay(MODULE, source.clone(), tx, Default::default())
        } else {
            CaptureWork::Translate(MODULE, source.clone(), tx, Default::default())
        };
        request.start(f.service.clone(), CancellationToken::new());
        let mut ocr = accept_request(&server, "data:image/png;base64").await;
        reply(&mut ocr, OCR_REPLY).await;
        for _ in 0..2 {
            let (mut stream, body) = mock::accept_request_body(&server).await;
            assert!(body.contains("Alpha") || body.contains("Beta"));
            reply(&mut stream, "translated").await;
        }
        let CaptureTranslation::Image(result) = rx.await.unwrap().unwrap() else {
            panic!("expected an OCR image");
        };
        results.push(result);
    }
    let [export, preview] = results.as_slice() else {
        unreachable!()
    };
    assert!(!export.original_png.is_empty() && !export.translated_png.is_empty());
    assert_eq!(export.original_rgba, source.rgba);
    assert!(preview.original_png.is_empty() && preview.translated_png.is_empty());
    assert!(preview.original_rgba.is_empty());
    assert_ne!(preview.translated_rgba, source.rgba);
    assert_eq!(preview.translated_rgba, export.translated_rgba);
    assert_eq!(
        (preview.translated_width, preview.translated_height),
        (160, 80)
    );
    assert_eq!(preview.omitted_blocks, export.omitted_blocks);
    assert_eq!(preview.source_text, export.source_text);
    assert_eq!(preview.translated_text, export.translated_text);
}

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
    let (sender, job) = tokio::sync::oneshot::channel();
    crate::capture::CaptureWork::Translate(
        ModuleId::Capture,
        frame.into(),
        sender,
        Default::default(),
    )
    .start(service, CancellationToken::new());
    let mut ocr = accept_request(&server, "data:image/png;base64").await;
    reply(&mut ocr, OCR_REPLY).await;
    for _ in 0..2 {
        let (mut stream, body) = mock::accept_request_body(&server).await;
        assert!(body.contains("Alpha") || body.contains("Beta"));
        assert!(body.contains("to en."));
        reply(&mut stream, "translated").await;
    }
    let result = job.await.unwrap().unwrap();
    let crate::capture::CaptureTranslation::Image(result) = result else {
        panic!("expected an OCR image")
    };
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
async fn an_io_pin_uses_only_io_models_and_writes_an_io_history_entry() {
    let fixture = Fixture::new(true);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        true,
    );
    assert!(
        fixture
            .service
            .snapshot()
            .unwrap()
            .unconfirmed_translation_modules
            .contains(&ModuleId::Capture)
    );
    let frame = bs_platform::CapturedFrame {
        width: 160,
        height: 80,
        rgba: [245, 245, 245, 255].repeat(160 * 80),
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let request = crate::capture::CaptureWork::Translate(
        ModuleId::IoTranslate,
        frame.into(),
        sender,
        Default::default(),
    );
    assert_eq!(request.module(), ModuleId::IoTranslate);
    request.start(fixture.service.clone(), CancellationToken::new());
    let mut ocr = accept_request(&server, "data:image/png;base64").await;
    reply(&mut ocr, OCR_REPLY).await;
    for _ in 0..2 {
        let (mut stream, body) = mock::accept_request_body(&server).await;
        assert!(body.contains("Alpha") || body.contains("Beta"));
        reply(&mut stream, "translated").await;
    }
    let result = receiver.await.unwrap().unwrap();
    let crate::capture::CaptureTranslation::Image(result) = result else {
        panic!("expected an OCR image")
    };
    assert_ne!(result.original_rgba, result.translated_rgba);
    let entries = fixture
        .service
        .search_history(&HistoryQuery::default())
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].content.source_kind,
        bs_core::HistorySourceKind::IoImage
    );
}

async fn reply_image_pair(server: &TcpListener) {
    let mut ocr = accept_request(server, "data:image/png;base64").await;
    reply(&mut ocr, OCR_REPLY).await;
    let (first, first_body) = mock::accept_request_body(server).await;
    // Both translations must start before either reply is returned.
    let (second, second_body) = mock::accept_request_body(server).await;
    let (mut alpha, mut beta) = if first_body.contains("Alpha") {
        assert!(second_body.contains("Beta"));
        (first, second)
    } else {
        assert!(second_body.contains("Alpha") && first_body.contains("Beta"));
        (second, first)
    };
    reply(&mut beta, "Second").await;
    reply(&mut alpha, "First").await;
}

/// Includes file read, decode, loopback OCR, two concurrent translations,
/// rendering, export preparation and delivery to the controller event stream.
/// Excludes GUI rendering and the user-initiated save.
#[tokio::test]
#[ignore = "release image workspace timing with loopback providers"]
async fn image_workspace_timing() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        true,
    );
    let path = fixture.paths.data_root.join("workspace.png");
    let rgba = [245, 245, 245, 255].repeat(1920 * 1080);
    fs::write(
        &path,
        InPlaceImageRenderer::encode_rgba(1920, 1080, rgba.clone()).unwrap(),
    )
    .unwrap();
    let (commands, mut events, controller) = fixture.start();
    for ticket in 1..=22 {
        let start = std::time::Instant::now();
        commands
            .send(Command::Io(IoCommand::TranslateImage(
                ticket,
                ImageInput::File {
                    bytes: crate::io_work::read_image_file(&path).unwrap().into(),
                    path: path.clone(),
                },
                languages(),
            )))
            .unwrap();
        reply_image_pair(&server).await;
        let event = next(&mut events, |event| {
            matches!(event, Event::Io(IoEvent::Image(_, _)))
        })
        .await;
        let elapsed = start.elapsed();
        let Event::Io(IoEvent::Image(id, outcome)) = event else {
            unreachable!()
        };
        let outcome = outcome.unwrap();
        assert_eq!(id, ticket);
        assert_eq!(outcome.result.translated_text, "First\nSecond");
        assert_eq!(outcome.result.original_rgba, rgba);
        assert_ne!(outcome.result.translated_rgba, rgba);
        assert!(!outcome.export.png.is_empty());
        eprintln!("image_workspace ticket={ticket} us={}", elapsed.as_micros());
    }
    commands.send(Command::Stop).unwrap();
    controller.await.unwrap();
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
                bytes: crate::io_work::read_image_file(&input).unwrap().into(),
                path: input,
            },
            languages(),
        )))
        .unwrap();
    reply_image_pair(&server).await;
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
    assert!(outcome.result.original_png.is_empty());
    assert!(!outcome.export.png.is_empty());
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
async fn history_failure_is_attached_to_the_published_document_without_delaying_export() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        false,
    );
    let input = fixture.paths.data_root.join("history-unavailable.docx");
    word_file(&input);
    fs::create_dir_all(&fixture.paths.history_db).unwrap();
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    let (resume, pause) = std::sync::mpsc::channel();
    fixture
        .service
        .history_queue()
        .submit(crate::history_work::Work::Pause(pause))
        .unwrap();
    bus.send(Command::Io(IoCommand::SubmitDocument(
        51,
        input,
        languages(),
    )))
    .unwrap();
    reply(
        &mut accept_request(&server, "Hello document").await,
        "已导出",
    )
    .await;
    let Event::Io(IoEvent::Document(51, Ok(done))) = next(&mut events, |e| {
        matches!(e, Event::Io(IoEvent::Document(51, Ok(job))) if job.stage == DocumentStage::Completed)
    }).await else { panic!() };
    assert!(!done.history_warning);
    let path = done.output_path.unwrap();
    assert!(path.is_file());
    resume.send(()).unwrap();
    let Event::Io(IoEvent::Document(51, Ok(warning))) = next(
        &mut events,
        |e| matches!(e, Event::Io(IoEvent::Document(51, Ok(job))) if job.history_warning),
    )
    .await
    else {
        panic!()
    };
    assert_eq!(done.job_id, warning.job_id);
    assert_eq!(warning.stage, DocumentStage::Completed);
    assert_eq!(warning.output_path.as_ref(), Some(&path));
    assert!(path.is_file());
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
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
        .send(Command::Io(IoCommand::CancelDocument(2)))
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
    commands
        .send(Command::History(7, HistoryQuery::default()))
        .unwrap();
    let Event::History(_, Ok(rows)) =
        next(&mut events, |event| matches!(event, Event::History(7, _))).await
    else {
        panic!("document history unavailable");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].content.source_kind, HistorySourceKind::IoDocument);
    commands.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn disabling_window_cancels_active_and_waiting_files_and_text_without_detaching_duplicates() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        true,
    );
    let input = fixture.paths.data_root.join("disable.docx");
    word_file(&input);
    let (bus, mut events, controller) = fixture.start();
    let submit = |id| {
        bus.send(Command::Io(IoCommand::SubmitDocument(
            id,
            input.clone(),
            languages(),
        )))
        .unwrap()
    };
    submit(1);
    let mut doc = accept_request(&server, "Hello document").await;
    submit(1);
    submit(2);
    next(&mut events, |e| matches!(e, Event::Io(IoEvent::Document(2, Ok(job))) if job.stage == DocumentStage::Queued)).await;
    bus.send(Command::Io(IoCommand::TranslateImage(
        3,
        ImageInput::File {
            path: "preview.png".into(),
            bytes: image().into(),
        },
        languages(),
    )))
    .unwrap();
    let mut ocr = accept_request(&server, "data:image/png;base64").await;
    bus.send(Command::Translate(4, request("window text")))
        .unwrap();
    let mut text = accept_request(&server, "window text").await;
    bus.send(Command::Lab(MODULE, false)).unwrap();
    let mut cancelled = Vec::new();
    while cancelled.len() < 2 {
        let event = next(
            &mut events,
            |e| matches!(e, Event::Io(IoEvent::Document(_, Ok(job))) if job.stage.is_terminal()),
        )
        .await;
        let Event::Io(IoEvent::Document(id, Ok(job))) = event else {
            unreachable!()
        };
        assert_eq!(job.stage, DocumentStage::Cancelled);
        assert!(
            !fixture
                .paths
                .data_root
                .join("jobs")
                .join(job.job_id)
                .exists()
        );
        cancelled.push(id);
    }
    cancelled.sort_unstable();
    assert_eq!(cancelled, [1, 2]);
    for socket in [&mut doc, &mut ocr, &mut text] {
        assert_disconnected(socket).await;
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    assert!(
        fixture
            .service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn developer_document_submit_reports_each_failure_once() {
    use bs_platform::diagnostics;
    if !in_diagnostics_process() {
        return;
    }
    let fixture = Fixture::new(true);
    let _session = diagnostics::start(&fixture.paths.data_root).unwrap();
    fixture.service.set_lab(ModuleId::Developer, true).unwrap();
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    for (ticket, code) in [(1, "confirmation_required"), (2, "validation")] {
        if ticket == 2 {
            configure(&fixture, "http://127.0.0.1:1", false);
        }
        diagnostics::clear().unwrap();
        bus.send(Command::Io(IoCommand::SubmitDocument(
            ticket,
            "private.invalid".into(),
            languages(),
        )))
        .unwrap();
        let event = next(
            &mut events,
            |e| matches!(e, Event::Io(IoEvent::Document(t, _)) if *t == ticket),
        )
        .await;
        assert!(matches!(event, Event::Io(IoEvent::Document(_, Err(_)))));
        let log = diagnostics::archive().unwrap().logs;
        let records = log
            .lines()
            .filter(|line| line.contains("stage=DocumentSubmit "))
            .collect::<Vec<_>>();
        assert_eq!(records.len(), ticket as usize);
        let failure = records.last().unwrap();
        assert!(failure.contains("level=ERROR ") && failure.contains(&format!("outcome={code}")));
        if ticket == 2 {
            assert!(records[0].contains("outcome=started"));
            let id = records[0]
                .split_ascii_whitespace()
                .find(|field| field.starts_with("id="))
                .unwrap();
            assert!(failure.split_ascii_whitespace().any(|field| field == id));
        }
        assert!(!log.contains("private.invalid"));
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn developer_workbench_image_failures_keep_one_trace_before_and_inside_pipeline() {
    use bs_platform::diagnostics;

    if !in_diagnostics_process() {
        return;
    }
    let fixture = Fixture::new(true);
    let _session = diagnostics::start(&fixture.paths.data_root).unwrap();
    fixture.service.set_lab(ModuleId::Developer, true).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    for ticket in [1, 2, 3] {
        if ticket == 2 {
            configure(
                &fixture,
                &format!("http://{}", listener.local_addr().unwrap()),
                true,
            );
        } else if ticket == 3 {
            bus.send(Command::Lab(MODULE, false)).unwrap();
        }
        diagnostics::clear().unwrap();
        bus.send(Command::Io(IoCommand::TranslateImage(
            ticket,
            ImageInput::File {
                path: "private-image.png".into(),
                bytes: image().into(),
            },
            languages(),
        )))
        .unwrap();
        if ticket == 2 {
            let socket = accept_request(&listener, "data:image/png;base64").await;
            mock::respond(socket, mock::Response::Reject).await;
        }
        let event = next(
            &mut events,
            |e| matches!(e, Event::Io(IoEvent::Image(t, _)) if *t == ticket),
        )
        .await;
        assert!(matches!(event, Event::Io(IoEvent::Image(_, Err(_)))));
        let logs = diagnostics::archive().unwrap().logs;
        if ticket == 3 {
            assert_eq!(logs.matches("stage=ImagePipeline ").count(), 1);
            assert!(
                logs.lines()
                    .any(|line| line.contains("stage=ImagePipeline ")
                        && line.contains("outcome=cancelled"))
            );
            assert!(!logs.contains("stage=ImageQueue "));
            continue;
        }
        let id = logs
            .lines()
            .find(|line| line.contains("stage=ImageQueue "))
            .unwrap()
            .split_ascii_whitespace()
            .find(|field| field.starts_with("id="))
            .unwrap();
        let failures = logs
            .lines()
            .filter(|line| line.contains("stage=ImagePipeline ") && line.contains("level=ERROR "))
            .collect::<Vec<_>>();
        assert_eq!(failures.len(), 1, "{logs}");
        assert!(
            failures[0]
                .split_ascii_whitespace()
                .any(|field| field == id)
        );
        if ticket == 1 {
            assert!(failures[0].contains("outcome=confirmation_required"));
            assert!(!logs.contains("stage=NetworkRequest "));
        } else {
            assert!(failures[0].contains("outcome=unauthorized"));
            assert!(logs.lines().any(|line| line.contains("http=401 ")
                && line.split_ascii_whitespace().any(|field| field == id)));
        }
        assert!(!logs.contains("private-image") && !logs.contains("private fixture"));
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn image_provider_rejection_never_shows_the_raw_body_in_either_locale() {
    let fixture = Fixture::new(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", listener.local_addr().unwrap()),
        true,
    );
    let stop = CancellationToken::new();
    let request = languages();
    let (result, ()) = tokio::join!(
        fixture
            .service
            .translate_image_bytes(image(), &request, &stop),
        async {
            let socket = accept_request(&listener, "data:image/png;base64").await;
            mock::respond(socket, mock::Response::Reject).await;
        }
    );
    let Err(error) = result else {
        panic!("OCR rejection should fail the job")
    };
    for en in [false, true] {
        let message = crate::feedback::error(&error, en);
        assert!(!message.is_empty() && !message.contains("private fixture"));
        assert_eq!(message.is_ascii(), en);
    }
}

#[tokio::test]
async fn switching_the_window_model_or_language_closes_inflight_translation() {
    let fixture = Fixture::new(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &listener);
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    for change in [
        BindingChange::Languages("ja".into(), "fr".into()),
        BindingChange::Model(ModelKind::Translation, Some("bing-free".into())),
    ] {
        bus.send(Command::Translate(5, request("pending source")))
            .unwrap();
        let mut socket = accept_request(&listener, "pending source").await;
        bus.send(Command::Bind(MODULE, change)).unwrap();
        next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
        assert_disconnected(&mut socket).await;
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    assert!(
        fixture
            .service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn disabled_window_rejects_new_ocr_image_and_file_requests_until_reenabled() {
    use crate::capture::CaptureWork;
    let f = Fixture::new(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(
        &f,
        &format!("http://{}", listener.local_addr().unwrap()),
        true,
    );
    let (bus, mut events, controller) = f.start();
    let submit = || {
        let (tx, rx) = tokio::sync::oneshot::channel();
        bus.send(Command::CaptureWork(CaptureWork::Text(
            MODULE,
            "source".into(),
            tx,
            Default::default(),
        )))
        .unwrap();
        rx
    };
    let first = submit();
    let mut connection = accept_request(&listener, "source").await;
    bus.send(Command::Lab(MODULE, false)).unwrap();
    let second = submit();
    for rx in [first, second] {
        assert!(matches!(
            timeout(Duration::from_secs(3), rx).await.unwrap().unwrap(),
            Err(AppError::Message("module-disabled"))
        ));
    }
    assert_disconnected(&mut connection).await;
    let path = f.paths.data_root.join("never.docx");
    bus.send(Command::Io(IoCommand::TranslateImage(
        3,
        ImageInput::File {
            path: path.clone(),
            bytes: image().into(),
        },
        languages(),
    )))
    .unwrap();
    bus.send(Command::Io(IoCommand::SubmitDocument(4, path, languages())))
        .unwrap();
    next(&mut events, |event| {
        matches!(
            event,
            Event::Io(IoEvent::Image(3, Err(AppError::Message("module-disabled"))))
        )
    })
    .await;
    next(&mut events, |event| {
        matches!(
            event,
            Event::Io(IoEvent::Document(
                4,
                Err(AppError::Message("module-disabled"))
            ))
        )
    })
    .await;
    assert!(
        timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    bus.send(Command::Lab(MODULE, true)).unwrap();
    let last = submit();
    reply(&mut accept_request(&listener, "source").await, "current").await;
    assert_eq!(last.await.unwrap().unwrap().0, "current");
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    let rows = f.service.search_history(&HistoryQuery::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].content.translated_text, "current");
}

#[tokio::test]
async fn documents_can_finish_without_opening_disabled_history() {
    verify_document_history_off(false).await;
}

#[tokio::test]
async fn enabling_recording_before_the_first_poll_does_not_enroll_a_submitted_document() {
    verify_document_history_off(true).await;
}

async fn verify_document_history_off(enable_before_poll: bool) {
    let f = Fixture::new(false);
    let mut general = f.service.settings.general().unwrap();
    general.history_retention = HistoryRetention::Off;
    f.service.settings.save_general(&general).unwrap();
    fs::create_dir_all(&f.paths.history_db).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(
        &f,
        &format!("http://{}", listener.local_addr().unwrap()),
        false,
    );
    let input = f.paths.data_root.join("document.docx");
    word_file(&input);
    let submission = f
        .service
        .submit_document(&input, languages(), CancellationToken::new());
    if enable_before_poll {
        general.history_retention = HistoryRetention::Forever;
        f.service.settings.save_general(&general).unwrap();
    }
    let mut job = submission.await.unwrap();
    reply(
        &mut accept_request(&listener, "Hello document").await,
        "Translated",
    )
    .await;
    let done = timeout(
        Duration::from_secs(5),
        job.progress.wait_for(|event| event.stage.is_terminal()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(done.stage, DocumentStage::Completed);
    assert!(done.output_path.as_ref().is_some_and(|p| p.is_file()));
    assert!(f.paths.history_db.is_dir());
    assert!(!done.history_warning);
}

#[tokio::test]
async fn deferred_io_rejects_an_endpoint_edit_even_before_route_cancellation() {
    let fixture = Fixture::new(false);
    let original = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let replacement = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let original_url = format!("http://{}", original.local_addr().unwrap());
    let replacement_url = format!("http://{}", replacement.local_addr().unwrap());
    let path = fixture.paths.data_root.join("deferred.docx");
    word_file(&path);
    let mut io = IoWork::default();
    for command in [
        IoCommand::SubmitDocument(1, path, languages()),
        IoCommand::TranslateImage(
            2,
            ImageInput::File {
                path: "deferred.png".into(),
                bytes: image().into(),
            },
            languages(),
        ),
        IoCommand::TranslateImage(
            3,
            ImageInput::Clipboard(slint::SharedPixelBuffer::clone_from_slice(
                &[245u8, 245, 245, 255].repeat(160 * 80),
                160,
                80,
            )),
            languages(),
        ),
    ] {
        configure(&fixture, &original_url, true);
        let (tx, mut updates) = mpsc::unbounded_channel();
        let change_ocr = matches!(command, IoCommand::TranslateImage(2, ..));
        io.handle(command, &fixture.service, tx);
        // Current-thread runtime: the worker has not polled yet. Persist the edit
        // without calling route_changed, as if the worker had passed that check.
        if change_ocr {
            let mut ocr = draft(
                "cloud-vision-ocr",
                "cloud-vision-ocr",
                &replacement_url,
                KEY,
            );
            ocr.kind = ModelKind::Ocr;
            fixture.service.save_model(ocr).unwrap();
        } else {
            configure_mock(&fixture, &replacement);
        }
        let update = tokio::select! {
            biased;
            _ = original.accept() => panic!("stale IO reached the old endpoint"),
            _ = replacement.accept() => panic!("stale IO reached the replacement endpoint"),
            update = timeout(Duration::from_secs(5), updates.recv()) => update.unwrap().unwrap(),
        };
        match update {
            IoUpdate::Document(1, Err(AppError::Docs(DocsError::Cancelled))) => {
                io.finish_document(1);
                assert!(!fixture.paths.data_root.join("jobs").exists());
            }
            IoUpdate::Image(
                ticket @ (2 | 3),
                _,
                _,
                _,
                Err(AppError::Docs(DocsError::Core(bs_core::CoreError::InvalidBinding))),
            ) => assert!(io.finish_image(ticket)),
            _ => panic!("deferred IO accepted a changed route"),
        }
    }
    io.shutdown().await;
}

#[tokio::test]
async fn confirming_a_recovered_pool_cannot_authorize_already_submitted_io() {
    let fixture = Fixture::new(true);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let path = fixture.paths.data_root.join("unconfirmed.docx");
    word_file(&path);
    let mut io = IoWork::default();
    let (tx, mut updates) = mpsc::unbounded_channel();
    io.handle(
        IoCommand::TranslateImage(
            1,
            ImageInput::File {
                path: "unconfirmed.png".into(),
                bytes: image().into(),
            },
            languages(),
        ),
        &fixture.service,
        tx,
    );
    let document = fixture
        .service
        .submit_document(&path, languages(), CancellationToken::new());
    configure(
        &fixture,
        &format!("http://{}", server.local_addr().unwrap()),
        true,
    );
    assert!(matches!(
        document.await,
        Err(AppError::Storage(
            bs_storage::StorageError::TranslationModelUnconfirmed(MODULE)
        ))
    ));
    assert!(matches!(
        timeout(Duration::from_secs(5), updates.recv())
            .await
            .unwrap(),
        Some(IoUpdate::Image(
            1,
            _,
            _,
            _,
            Err(AppError::Storage(
                bs_storage::StorageError::TranslationModelUnconfirmed(MODULE)
            ))
        ))
    ));
    assert!(fixture.service.current_network().is_none());
    assert!(!fixture.paths.data_root.join("jobs").exists());
    io.shutdown().await;
}

#[tokio::test]
async fn editing_an_endpoint_during_ocr_never_redirects_existing_image_text() {
    let fixture = Fixture::new(false);
    let original = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let changed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(
        &fixture,
        &format!("http://{}", original.local_addr().unwrap()),
        true,
    );
    let old = fixture.service.snapshot().unwrap().io_route();
    let service = fixture.service.clone();
    let pending = tokio::spawn(async move {
        service
            .translate_image_bytes(image(), &languages(), &CancellationToken::new())
            .await
    });
    let mut ocr = accept_request(&original, "data:image/png;base64").await;
    configure_mock(&fixture, &changed);
    let new = fixture.service.snapshot().unwrap().io_route();
    assert!(old.text != new.text && old.ocr == new.ocr);
    reply(&mut ocr, OCR_REPLY).await;
    let result = timeout(Duration::from_secs(3), pending)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_err());
    assert!(
        timeout(Duration::from_millis(50), changed.accept())
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(50), original.accept())
            .await
            .is_err()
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
async fn queued_document_never_sends_its_text_to_a_replacement_endpoint() {
    let f = Fixture::new(false);
    let original = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let replacement = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&f, &original);
    let input = f.paths.data_root.join("queued.docx");
    word_file(&input);
    let submit = || {
        f.service
            .submit_document(&input, languages(), CancellationToken::new())
    };
    let mut active = submit().await.unwrap();
    let mut socket = accept_request(&original, "Hello document").await;
    let mut waiting = submit().await.unwrap();
    configure_mock(&f, &replacement);
    reply(&mut socket, "Delivered").await;
    let wait = |state: &bs_docs::DocumentJobProgress| state.stage.is_terminal();
    let finished = timeout(Duration::from_secs(5), active.progress.wait_for(wait))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished.stage, DocumentStage::Completed);
    let rejected = timeout(Duration::from_secs(5), waiting.progress.wait_for(wait))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rejected.stage, DocumentStage::Failed);
    assert!(
        timeout(Duration::from_millis(50), replacement.accept())
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(50), original.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn model_edit_in_the_same_controller_turn_aborts_unstarted_documents() {
    let f = Fixture::new(false);
    let original = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let replacement = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&f, &original);
    let input = f.paths.data_root.join("unstarted.docx");
    word_file(&input);
    let (bus, mut events, controller) = f.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    bus.send(Command::Io(IoCommand::SubmitDocument(
        8,
        input,
        languages(),
    )))
    .unwrap();
    bus.send(Command::SaveModel(draft(
        "openai-compatible",
        "openai-compatible",
        &format!("http://{}", replacement.local_addr().unwrap()),
        KEY,
    )))
    .unwrap();
    next(&mut events, |e| {
        matches!(
            e,
            Event::Io(IoEvent::Document(
                8,
                Err(AppError::Docs(DocsError::Cancelled))
            ))
        )
    })
    .await;
    assert!(
        timeout(Duration::from_millis(50), replacement.accept())
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(50), original.accept())
            .await
            .is_err()
    );
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}
