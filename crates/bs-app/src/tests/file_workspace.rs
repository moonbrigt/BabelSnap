use super::*;
use crate::controller::AppError;
use crate::{
    IoFiles,
    io_ui::on_io_event,
    io_work::{ImageInput, IoCommand, IoEvent},
};
use slint::{
    Model,
    platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow},
};

struct Headless;
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(Default::default()))
    }
}

#[test]
fn replacement_ignores_old_image_replies_and_documents_wait_for_submit() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = MainWindow::new().unwrap();
    let (sender, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Rc::new(Bridge {
        state: Default::default(),
        sender,
        window: ui.as_weak(),
    });
    let copied = Rc::new(RefCell::new(Vec::new()));
    let sink = copied.clone();
    bridge.bind_io_files(
        &ui,
        || {
            Ok(arboard::ImageData {
                width: 1,
                height: 1,
                bytes: vec![255; 4].into(),
            })
        },
        move |frame| {
            sink.borrow_mut().push(frame.clone());
            Ok(())
        },
    );
    let files = ui.global::<IoFiles>();
    let dir = tempfile::tempdir().unwrap();
    let first_path = dir.path().join("first.png");
    let next_path = dir.path().join("next.png");
    let png = bs_docs::InPlaceImageRenderer::encode_rgba(2, 1, vec![128; 8]).unwrap();
    std::fs::write(&first_path, &png).unwrap();
    std::fs::write(&next_path, &png).unwrap();
    files.invoke_choose_path(first_path.to_str().unwrap().into(), true);
    let Ok(Command::Io(IoCommand::TranslateImage(first, _, _))) = rx.try_recv() else {
        panic!("image should start immediately");
    };
    assert!(files.get_image_busy() && files.get_show_original());
    assert_eq!(files.get_original_image().size().width, 2);
    files.invoke_translate_image();
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Io(IoCommand::CancelImage))
    ));
    // Retrying uses the pixels already shown, even if the source file changes.
    std::fs::write(&first_path, b"replaced on disk").unwrap();
    files.invoke_translate_image();
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::TranslateImage(_, ImageInput::File { bytes, .. }, _))) if bytes == png)
    );
    assert_eq!(files.get_original_image().size().width, 2);
    files.invoke_choose_path(next_path.to_str().unwrap().into(), true);
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Io(IoCommand::CancelImage))
    ));
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::TranslateImage(id, ImageInput::File { path, .. }, _))) if id != first && path == next_path)
    );
    on_io_event(
        &ui,
        &mut bridge.state.lock().unwrap().files,
        IoEvent::Image(first, Err(AppError::Message("stale"))),
    );
    assert!(files.get_image_busy());
    files.invoke_paste_image();
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Io(IoCommand::CancelImage))
    ));
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::TranslateImage(_, ImageInput::Clipboard {width: 1, height: 1, rgba}, _))) if rgba == [255; 4])
    );
    // Cancel while the paste is in flight. Late results must not erase the original.
    files.invoke_translate_image();
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Io(IoCommand::CancelImage))
    ));
    assert!(!files.get_image_busy() && files.get_image_selected() && files.get_show_original());
    assert_eq!(
        files.get_original_image().to_rgba8().unwrap().as_bytes(),
        &[255; 4]
    );
    files.invoke_translate_image();
    let Ok(Command::Io(IoCommand::TranslateImage(retry, _, _))) = rx.try_recv() else {
        panic!("retry missing")
    };
    on_io_event(
        &ui,
        &mut bridge.state.lock().unwrap().files,
        IoEvent::Image(retry, Err(AppError::Message("failed"))),
    );
    assert!(files.get_show_original() && !files.get_image_busy());
    assert_eq!(files.get_original_image().size().width, 1);
    files.invoke_translate_image();
    let Ok(Command::Io(IoCommand::TranslateImage(ticket, _, _))) = rx.try_recv() else {
        panic!("second retry missing")
    };
    let result = bs_docs::ImageTranslationResult {
        omitted_blocks: 0,
        original_png: vec![],
        original_rgba: vec![255; 4],
        original_width: 1,
        original_height: 1,
        translated_png: vec![],
        translated_rgba: vec![3, 4, 5, 255],
        translated_width: 1,
        translated_height: 1,
        source_text: "recognized once".into(),
        source_lines: vec![],
        translated_text: "translated".into(),
        detected_source_language: "en".into(),
        model_name: "test".into(),
        ocr_name: "test".into(),
        latency_ms: 0,
    };
    let outcome = crate::io_work::ImageOutcome {
        result,
        export: crate::io_work::ImageExport {
            png: vec![7].into(),
            stem: "image".into(),
            history_id: None,
        },
    };
    on_io_event(
        &ui,
        &mut bridge.state.lock().unwrap().files,
        IoEvent::Image(ticket, Ok(Box::new(outcome))),
    );
    assert!(files.get_has_image() && !files.get_show_original() && !files.get_image_busy());
    assert_eq!(
        files.get_translated_image().to_rgba8().unwrap().as_bytes(),
        &[3, 4, 5, 255]
    );
    files.invoke_copy_image();
    assert_eq!(copied.borrow().last().unwrap().rgba, [3, 4, 5, 255]);
    files.invoke_save_image();
    assert!(matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SaveImage(e))) if *e.png == [7]));
    files.set_show_original(true);
    files.invoke_copy_image();
    assert_eq!(copied.borrow().last().unwrap().rgba, [255; 4]);
    files.invoke_save_image();
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SaveOriginal(_, frame))) if frame.rgba == [255;4])
    );
    files.invoke_extract_text();
    assert_eq!(files.get_image_source(), "recognized once");
    files.set_show_original(false);
    assert!(
        rx.try_recv().is_err(),
        "switching frames and opening OCR must use cached data"
    );
    files.invoke_clear_image();
    assert!(!files.get_image_busy() && !files.get_image_selected() && !files.get_has_image());
    assert!(files.get_image_source().is_empty());
    assert_eq!(files.get_original_image().size().width, 0);

    let mut binding = ui.get_binding();
    binding.unconfirmed = true;
    ui.set_binding(binding.clone());
    files.invoke_choose_path(next_path.to_str().unwrap().into(), true);
    assert_eq!(files.get_original_image().size().width, 2);
    assert!(!files.get_image_busy() && !files.get_image_status().is_empty());
    files.invoke_choose_path("one.docx".into(), false);
    files.invoke_choose_path("two.pdf".into(), false);
    let rows = files.get_documents();
    assert_eq!(rows.row_count(), 2);
    let first = rows.row_data(0).unwrap().ticket;
    let second = rows.row_data(1).unwrap().ticket;
    files.invoke_submit_document(second);
    assert!(rx.try_recv().is_err());
    binding.unconfirmed = false;
    ui.set_binding(binding);
    files.invoke_submit_document(second);
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SubmitDocument(id, path, _))) if id == second && path == std::path::Path::new("two.pdf"))
    );
    files.invoke_remove_document(second);
    assert_eq!(files.get_documents().row_count(), 2);
    files.invoke_cancel_document(second);
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::CancelDocument(id, _))) if id == second)
    );
    files.invoke_remove_document(first);
    assert_eq!(files.get_documents().row_count(), 1);
    let output = PathBuf::from("translated.pdf");
    let progress = bs_docs::DocumentJobProgress {
        job_id: "document".into(),
        stage: bs_docs::DocumentStage::Completed,
        completed_units: 1,
        total_units: 1,
        output_path: Some(output.clone()),
        error: None,
        history_warning: false,
        cleanup_warning: false,
    };
    on_io_event(
        &ui,
        &mut bridge.state.lock().unwrap().files,
        IoEvent::Document(second, Ok(progress.clone())),
    );
    files.invoke_choose_path("pending.xlsx".into(), false);
    assert!(files.get_has_completed());
    on_io_event(
        &ui,
        &mut bridge.state.lock().unwrap().files,
        IoEvent::Document(
            second,
            Ok(bs_docs::DocumentJobProgress {
                history_warning: true,
                ..progress
            }),
        ),
    );
    let rows = files.get_documents();
    let completed = (0..rows.row_count())
        .map(|index| rows.row_data(index).unwrap())
        .find(|row| row.ticket == second)
        .unwrap();
    assert!(completed.complete && !completed.failed);
    assert!(matches!(
        completed.status.as_str(),
        "已导出，历史未写入" | "Exported, history not saved"
    ));
    files.invoke_open_document(second);
    assert!(matches!(rx.try_recv(), Ok(Command::OpenPath(path)) if path == output));
    files.invoke_clear_completed();
    assert!(!files.get_has_completed());
    let remaining = files.get_documents();
    assert_eq!(remaining.row_count(), 1);
    assert_eq!(remaining.row_data(0).unwrap().name, "pending.xlsx");
}

#[test]
fn shared_result_windows_use_cached_pixels_and_text() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let (sender, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let frame = |color| bs_platform::CapturedFrame {
        width: 2,
        height: 2,
        rgba: [color, color, color, 255].repeat(4),
    };
    let ocr = crate::capture::open_ocr_result(
        frame(20),
        crate::capture::RecognizedText {
            #[cfg(windows)]
            partial: None,
            translation: None,
            trace: Default::default(),
            text: "cached OCR".into(),
            lines: vec![bs_core::OcrLine {
                text: "cached OCR".into(),
                bounds: bs_core::OcrQuad {
                    estimated: true,
                    ..bs_core::OcrQuad::from_rect(0., 0., 2., 2.)
                },
                confidence: None,
            }],
            #[cfg(windows)]
            engine: "test".into(),
        },
        ModuleId::IoTranslate,
        sender.clone(),
    )
    .unwrap();
    assert_eq!(
        ocr.get_original().to_rgba8().unwrap().as_bytes(),
        frame(20).rgba
    );
    assert_eq!(ocr.get_content(), "cached OCR");
    assert!(!ocr.get_comparing());
    assert!(commands.try_recv().is_err());
    ocr.invoke_translate_text();
    assert!(
        matches!(commands.try_recv(), Ok(Command::CaptureWork(crate::capture::CaptureWork::Text(ModuleId::IoTranslate, text, _, _))) if text == "cached OCR")
    );
    ocr.hide().unwrap();

    let source = ["First", "Second", "ORT_DYLIB_PATH"];
    let ui = crate::capture::open_ocr_result(
        frame(20),
        crate::capture::RecognizedText {
            #[cfg(windows)]
            partial: None,
            translation: None,
            trace: Default::default(),
            text: source.join("\n"),
            lines: source
                .iter()
                .enumerate()
                .map(|(i, line)| bs_core::OcrLine {
                    text: (*line).into(),
                    bounds: bs_core::OcrQuad::from_rect(0., i as f64 / 2., 1., 0.5),
                    confidence: None,
                })
                .collect(),
            #[cfg(windows)]
            engine: "test".into(),
        },
        ModuleId::Capture,
        sender.clone(),
    )
    .unwrap();
    let original = ui.get_rows().row_data(2).unwrap();
    for (text, index) in [
        ("First\nSecond\nORT_DYLIB_PAT", 2),
        ("Second\nORT_DYLIB_PAT", 1),
        ("Second\nInserted\n\nORT_DYLIB_PAT", 2),
    ] {
        ui.set_editing(true);
        ui.set_source_text(text.into());
        ui.invoke_show_comparison();
        assert!(ui.get_comparing());
        let rows: Vec<_> = ui.get_rows().iter().collect();
        let edited = &rows[index];
        assert_eq!(edited.text, "ORT_DYLIB_PAT");
        assert_eq!(
            (edited.left, edited.top, edited.w, edited.h),
            (original.left, original.top, original.w, original.h)
        );
        assert_eq!(
            rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
            text.lines().filter(|s| !s.is_empty()).collect::<Vec<_>>()
        );
        if let Some(inserted) = rows.iter().find(|row| row.text == "Inserted") {
            assert_eq!((inserted.w, inserted.h), (0., 0.));
        }
        assert_eq!(ui.get_content(), text);
        ui.invoke_translate_text();
        assert!(
            matches!(commands.try_recv(), Ok(Command::CaptureWork(crate::capture::CaptureWork::Text(_, s, _, _))) if s == text)
        );
    }
    ui.set_editing(true);
    ui.set_source_text("".into());
    ui.invoke_show_comparison();
    assert!(ui.get_comparing());
    assert_eq!(ui.get_rows().row_count(), 0);
    ui.hide().unwrap();

    let dir = tempfile::tempdir().unwrap();
    for translated_first in [true, false] {
        let pin = crate::capture::open_pin_frames(
            frame(20),
            Some((frame(90), translated_first)),
            bs_core::IntPoint::new(0, 0),
            dir.path().to_owned(),
            sender.clone(),
        )
        .unwrap();
        for expected in [translated_first, !translated_first, translated_first] {
            assert_eq!(pin.get_is_translated(), expected);
            assert_eq!(
                pin.get_photo().to_rgba8().unwrap().as_bytes(),
                frame(if expected { 90 } else { 20 }).rgba
            );
            pin.invoke_translate_image();
        }
        assert!(commands.try_recv().is_err());
        pin.hide().unwrap();
    }
}
