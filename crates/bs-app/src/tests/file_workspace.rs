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

    fn clipboard_text(&self, _: slint::platform::Clipboard) -> Option<String> {
        Some("example.png".into())
    }
}

fn image_outcome() -> crate::io_work::ImageOutcome {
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
    crate::io_work::ImageOutcome {
        result,
        export: crate::io_work::ImageExport {
            png: vec![7].into(),
            stem: "image".into(),
            history_id: None,
        },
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
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::TranslateImage(_, ImageInput::File { bytes, .. }, _))) if *bytes == png && std::sync::Arc::strong_count(&bytes) == 2)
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
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::TranslateImage(_, ImageInput::Clipboard(pixels), _)))
            if (pixels.width(), pixels.height()) == (1, 1) && pixels.as_bytes() == [255; 4])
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
    let outcome = image_outcome();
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
    files.set_fitted_preview(files.get_translated_image());
    files.invoke_show_frame(true);
    assert_eq!(files.get_fitted_preview().size().width, 0);
    files.invoke_copy_image();
    assert_eq!(copied.borrow().last().unwrap().rgba, [255; 4]);
    files.invoke_save_image();
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SaveOriginal(_, frame))) if frame.rgba == [255;4])
    );
    files.invoke_extract_text();
    assert_eq!(files.get_image_source(), "recognized once");
    files.set_fitted_preview(files.get_original_image());
    files.invoke_show_frame(false);
    assert_eq!(files.get_fitted_preview().size().width, 0);
    assert!(
        rx.try_recv().is_err(),
        "switching frames and opening OCR must use cached data"
    );
    files.set_zoom(3.);
    files.set_fitted_preview(files.get_translated_image());
    files.invoke_clear_image();
    assert_eq!(files.get_zoom(), 1.);
    assert!(files.get_show_original());
    assert_eq!(files.get_fitted_preview().size().width, 0);
    assert_eq!(files.get_translated_image().size().width, 0);
    files.invoke_save_image();
    assert!(!files.invoke_copy_image());
    assert!(rx.try_recv().is_err());
    assert!(!files.get_image_busy() && !files.get_image_selected() && !files.get_has_image());
    assert!(files.get_image_source().is_empty());
    assert_eq!(files.get_original_image().size().width, 0);

    let mut binding = ui.get_binding();
    binding.unconfirmed = true;
    ui.set_binding(binding.clone());
    files.invoke_choose_path(next_path.to_str().unwrap().into(), true);
    assert_eq!(files.get_original_image().size().width, 2);
    assert!(!files.get_image_busy() && !files.get_image_status().is_empty());
    let add = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, b"fixture").unwrap();
        files.invoke_choose_path(path.to_str().unwrap().into(), false);
    };
    add("one.docx");
    add("two.pdf");
    let rows = files.get_documents();
    assert_eq!(rows.row_count(), 2);
    let first = rows.row_data(0).unwrap().ticket;
    let second = rows.row_data(1).unwrap().ticket;
    files.invoke_submit_document(second);
    assert!(ui.get_toast_warning() && ui.get_toast().contains("确认"));
    assert!(rx.try_recv().is_err());
    binding.unconfirmed = false;
    ui.set_binding(binding);
    files.invoke_submit_document(second);
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SubmitDocument(id, path, _))) if id == second && path == dir.path().join("two.pdf"))
    );
    files.invoke_remove_document(second);
    assert_eq!(files.get_documents().row_count(), 2);
    files.invoke_cancel_document(second);
    assert!(
        matches!(rx.try_recv(), Ok(Command::Io(IoCommand::CancelDocument(id))) if id == second)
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
    add("pending.xlsx");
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

fn file_window() -> (
    MainWindow,
    Rc<Bridge>,
    tokio::sync::mpsc::UnboundedReceiver<Command>,
) {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = MainWindow::new().unwrap();
    ui.set_active_page(UiPage::Io);
    ui.set_ready(true);
    let (sender, rx) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, sender, Default::default());
    bridge.bind_io_files(
        &ui,
        || Err(arboard::Error::ContentNotAvailable),
        |_| Err("private failure".into()),
    );
    (ui, bridge, rx)
}

#[test]
fn image_auto_swap_uses_current_detection_and_failed_saves_keep_pixels_ocr_and_export() {
    use crate::{
        commands::{BindingChange, Event},
        ui_events::on_event,
        view_model as vm,
    };
    let (ui, bridge, mut rx) = file_window();
    bridge.bind_translation_history(&ui);
    let fixture = crate::tests::Fixture::new(false);
    let mut binding = fixture.service.binding(ModuleId::IoTranslate).unwrap();
    binding.source_language = "auto".into();
    binding.target_language = "zh-Hans".into();
    fixture
        .service
        .select_module_binding(binding.clone(), true)
        .unwrap();
    let reflect = |event| on_event(&ui, &mut bridge.state.lock().unwrap(), event);
    let snapshot = || Event::Snapshot(Box::new(fixture.service.snapshot().unwrap()));
    reflect(snapshot());
    ui.set_io_tab(1);
    let files = ui.global::<IoFiles>();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.png");
    let png = bs_docs::InPlaceImageRenderer::encode_rgba(1, 1, vec![255; 4]).unwrap();
    std::fs::write(&path, png).unwrap();
    let translate = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
        bridge.drop_file(&ui, path.clone());
        let Ok(Command::Io(IoCommand::TranslateImage(ticket, ..))) = rx.try_recv() else {
            panic!("expected OCR")
        };
        assert!(
            bridge
                .state
                .lock()
                .unwrap()
                .files
                .detected_source_language
                .is_empty()
        );
        reflect(Event::Io(IoEvent::Image(
            ticket,
            Ok(Box::new(image_outcome())),
        )));
    };
    translate(&mut rx);
    let pixels = files.get_translated_image();
    for swap in [false, true] {
        assert_eq!(ui.get_source_index(), 0);
        if swap {
            ui.invoke_io_swap();
        } else {
            ui.invoke_io_target(vm::target_index("fr"));
        }
        let Ok(Command::Bind(_, BindingChange::Languages(src, dst))) = rx.try_recv() else {
            panic!("expected pending language change")
        };
        if swap {
            assert_eq!((src.as_str(), dst.as_str()), ("zh-Hans", "en"));
        }
        assert!(files.get_has_image());
        files.invoke_translate_image();
        assert!(rx.try_recv().is_err());
        reflect(snapshot());
        reflect(Event::RestoreIoLanguages(src, dst));
        assert_eq!(files.get_translated_image(), pixels);
        assert_eq!(files.get_image_source(), "recognized once");
        assert!(files.get_has_image() && !files.get_show_original());
        files.invoke_save_image();
        assert!(matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SaveImage(e))) if *e.png == [7]));
    }
    translate(&mut rx);
    files.invoke_clear_image();
    ui.invoke_io_swap();
    assert!(rx.try_recv().is_err());
    translate(&mut rx);
    assert_eq!(ui.get_source_index(), 0);
    ui.invoke_io_swap();
    assert!(
        matches!(rx.try_recv(), Ok(Command::Bind(_, BindingChange::Languages(src, dst))) if src == "zh-Hans" && dst == "en")
    );
    binding.source_language = "zh-Hans".into();
    binding.target_language = "en".into();
    fixture
        .service
        .select_module_binding(binding, true)
        .unwrap();
    reflect(snapshot());
    assert_eq!(ui.get_source_index(), vm::source_index("zh-Hans"));
    assert_eq!(ui.get_target_index(), vm::target_index("en"));
    assert!(!files.get_has_image());
    assert!(
        bridge
            .state
            .lock()
            .unwrap()
            .files
            .detected_source_language
            .is_empty()
    );
}

#[test]
fn image_paste_yields_to_source_and_path_editor_until_popup_closes() {
    use slint::{
        LogicalSize,
        platform::{Key, WindowEvent},
        winit_030::{
            EventResult,
            winit::keyboard::{Key as WinitKey, ModifiersState},
        },
    };
    let (ui, _bridge, mut rx) = file_window();
    let files = ui.global::<IoFiles>();
    files.set_native_picker(false);
    let chosen = Rc::new(RefCell::new(None));
    let sink = chosen.clone();
    files.on_choose_path(move |text, image| *sink.borrow_mut() = Some((text, image)));
    let reads = Rc::new(std::cell::Cell::new(0));
    let count = reads.clone();
    files.on_paste_image(move || count.set(count.get() + 1));
    ui.show().unwrap();
    let window = ui.window();
    window.set_size(LogicalSize::new(1040., 600.));
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    let press = |text: slint::SharedString| {
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    };
    let paste = || {
        crate::io_ui::image_key(
            &ui,
            ModifiersState::CONTROL,
            &WinitKey::Character("v".into()),
            false,
        )
    };
    let paste_text = || {
        assert!(matches!(paste(), EventResult::Propagate));
        window.dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        press("v".into());
        window.dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
        assert_eq!(reads.get(), 0);
        assert!(!files.get_image_selected());
    };
    window.take_snapshot().unwrap();
    let position = slint::LogicalPosition::new(350., 243.);
    let button = slint::platform::PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    assert!(ui.get_io_editing());
    paste_text();
    assert_eq!(ui.get_source_text(), "example.png");
    ui.set_io_tab(1);
    window.take_snapshot().unwrap();
    files.invoke_pick_image();
    assert!(ui.get_io_editing());
    window.take_snapshot().unwrap();
    paste_text();
    press(Key::Return.into());
    assert_eq!(*chosen.borrow(), Some(("example.png".into(), true)));
    assert!(!ui.get_io_editing());
    assert!(matches!(paste(), EventResult::PreventDefault));
    assert_eq!(reads.get(), 1);
    assert!(rx.try_recv().is_err());
}

#[test]
fn invalid_drops_and_clipboard_failures_preserve_the_current_image_and_queue() {
    use slint::winit_030::winit::keyboard::{Key, ModifiersState};
    let (ui, bridge, mut rx) = file_window();
    let files = ui.global::<IoFiles>();
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("first.PNG");
    let png = bs_docs::InPlaceImageRenderer::encode_rgba(2, 2, vec![128; 16]).unwrap();
    std::fs::write(&good, &png).unwrap();
    let large = dir.path().join("large.pdf");
    std::fs::File::create(&large)
        .unwrap()
        .set_len(50 * 1024 * 1024 + 1)
        .unwrap();
    let large_image = dir.path().join("large.png");
    std::fs::hard_link(&large, &large_image).unwrap();
    let unsupported = dir.path().join("wrong.gif");
    std::fs::write(&unsupported, &png).unwrap();
    let paste = |repeat| {
        crate::io_ui::image_key(
            &ui,
            ModifiersState::CONTROL,
            &Key::Character("V".into()),
            repeat,
        )
    };
    ui.set_io_tab(1);
    ui.set_update_open(true);
    bridge.drop_file(&ui, good.clone());
    paste(false);
    ui.set_update_open(false);
    paste(true);
    assert!(!files.get_image_selected() && ui.get_toast().is_empty());
    bridge.drop_file(&ui, good);
    let Ok(Command::Io(IoCommand::TranslateImage(ticket, ..))) = rx.try_recv() else {
        panic!("drop did not start OCR")
    };
    let current = files.get_original_image();
    for en in [false, true] {
        ui.global::<I18n>().set_english(en);
        paste(false);
        assert!(ui.get_toast().contains(if en {
            "No readable image"
        } else {
            "没有可读取"
        }));
        assert!(!files.invoke_copy_image());
        assert!(ui.get_toast().contains(if en {
            "Could not copy"
        } else {
            "无法将图片"
        }));
        assert!(!ui.get_toast().contains("private failure"));
        for tab in [1, 2] {
            ui.set_io_tab(tab);
            for path in [
                unsupported.clone(),
                dir.path().join(if tab == 1 {
                    "missing.png"
                } else {
                    "missing.pdf"
                }),
                if tab == 1 {
                    large_image.clone()
                } else {
                    large.clone()
                },
            ] {
                ui.set_toast("".into());
                bridge.drop_file(&ui, path);
                assert!(ui.get_toast_warning() && !ui.get_toast().is_empty());
                assert_eq!(ui.get_toast().is_ascii(), en);
            }
            if tab == 2 {
                assert!(ui.get_toast().contains("50 MiB"));
                ui.set_toast("".into());
                paste(false);
                assert!(ui.get_toast().is_empty());
            }
        }
        ui.set_io_tab(1);
    }
    assert_eq!(files.get_documents().row_count(), 0);
    assert!(files.get_image_busy() && files.get_original_image() == current);
    files.invoke_clear_image();
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Io(IoCommand::CancelImage))
    ));
    on_io_event(
        &ui,
        &mut bridge.state.lock().unwrap().files,
        IoEvent::Image(ticket, Err(AppError::Message("stale"))),
    );
    assert!(files.get_image_status().is_empty() && !files.get_image_selected());
    assert!(rx.try_recv().is_err());
}

#[test]
fn document_aliases_share_a_ticket_until_completion() {
    let (ui, bridge, mut rx) = file_window();
    ui.set_io_tab(2);
    let files = ui.global::<IoFiles>();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let path = dir.path().join("Report.docx");
    std::fs::write(&path, b"fixture").unwrap();
    bridge.drop_file(&ui, path.clone());
    let ticket = files.get_documents().row_data(0).unwrap().ticket;
    let aliases = [
        dir.path().join("sub/../Report.docx"),
        #[cfg(windows)]
        dir.path().join("report.docx"),
    ];
    for active in [false, true] {
        if active {
            files.invoke_submit_document(ticket);
            assert!(
                matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SubmitDocument(id, selected, _))) if id == ticket && selected == path)
            );
        }
        for alias in &aliases {
            ui.set_toast("".into());
            bridge.drop_file(&ui, alias.clone());
            assert!(!ui.get_toast_warning() && !ui.get_toast().is_empty());
            assert_eq!(files.get_documents().row_count(), 1);
            assert_eq!(files.get_documents().row_data(0).unwrap().ticket, ticket);
        }
    }
    on_io_event(
        &ui,
        &mut bridge.state.lock().unwrap().files,
        IoEvent::Document(
            ticket,
            Ok(bs_docs::DocumentJobProgress {
                job_id: "done".into(),
                stage: bs_docs::DocumentStage::Completed,
                completed_units: 1,
                total_units: 1,
                output_path: Some(dir.path().join("translated.docx")),
                error: None,
                history_warning: false,
                cleanup_warning: false,
            }),
        ),
    );
    bridge.drop_file(&ui, aliases[0].clone());
    let rows = files.get_documents();
    assert_eq!(rows.row_count(), 2);
    assert!(rows.iter().any(|job| job.pending && job.ticket != ticket));
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_failed_or_cancelled_document_can_retry_without_stale_progress_or_duplicate_submits() {
    use bs_docs::{DocsError, DocumentJobProgress, DocumentStage};
    let (ui, bridge, mut rx) = file_window();
    ui.set_io_tab(2);
    let files = ui.global::<IoFiles>();
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("report.DOCX");
    std::fs::write(&input, b"fixture").unwrap();
    bridge.drop_file(&ui, input.clone());
    bridge.drop_file(&ui, input.clone());
    assert_eq!(files.get_documents().row_count(), 1);
    let row = || files.get_documents().row_data(0).unwrap();
    let event = |id, result| {
        on_io_event(
            &ui,
            &mut bridge.state.lock().unwrap().files,
            IoEvent::Document(id, result),
        )
    };
    let mut previous = None;
    for attempt in 0..4 {
        let pending = row();
        assert!(pending.pending && !pending.busy && !pending.cancelling);
        assert_eq!(pending.retry, attempt > 0);
        files.invoke_submit_document(pending.ticket);
        let ticket = row().ticket;
        assert_ne!(Some(ticket), previous);
        assert!(
            matches!(rx.try_recv(), Ok(Command::Io(IoCommand::SubmitDocument(id, path, _))) if id == ticket && path == input)
        );
        files.invoke_submit_document(ticket);
        files.invoke_remove_document(ticket);
        files.invoke_open_document(ticket);
        assert!(rx.try_recv().is_err());
        if let Some(old) = previous {
            event(old, Err(DocsError::Cancelled.into()));
        }
        assert!(row().busy && !row().failed && !row().cancelling);
        if attempt == 0 {
            event(ticket, Err(DocsError::InvalidOffice.into()));
        } else if attempt == 1 {
            event(
                ticket,
                Ok(DocumentJobProgress {
                    job_id: "failed".into(),
                    stage: DocumentStage::Failed,
                    completed_units: 0,
                    total_units: 1,
                    error: Some(Arc::new(DocsError::NoDocumentText)),
                    output_path: None,
                    history_warning: false,
                    cleanup_warning: false,
                }),
            );
        } else {
            files.invoke_cancel_document(ticket);
            files.invoke_cancel_document(ticket);
            assert!(row().cancelling);
            assert!(
                matches!(rx.try_recv(), Ok(Command::Io(IoCommand::CancelDocument(id))) if id == ticket)
            );
            assert!(rx.try_recv().is_err());
            event(ticket, Err(DocsError::Cancelled.into()));
        }
        assert_eq!(row().failed, attempt < 2);
        previous = Some(ticket);
    }
    files.invoke_clear_completed();
    assert_eq!(files.get_documents().row_count(), 1);
    files.invoke_remove_document(row().ticket);
    assert_eq!(files.get_documents().row_count(), 0);
    files.invoke_open_results();
    assert!(matches!(rx.try_recv(), Ok(Command::OpenResults)));
}

#[test]
fn queued_resize_cannot_overwrite_a_switched_cleared_or_replaced_frame() {
    use slint::platform::EventLoopProxy;
    use std::sync::mpsc;

    // The event-loop proxy is global to the process. Hold real worker replies
    // at the UI boundary so the test never relies on resize timing.
    const CHILD: &str = "BS_IO_PREVIEW_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return;
    }
    #[derive(Clone)]
    struct Queue(mpsc::Sender<Box<dyn FnOnce() + Send>>);
    impl Platform for Queue {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Headless.create_window_adapter()
        }
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(self.clone()))
        }
    }
    impl EventLoopProxy for Queue {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            Ok(())
        }
        fn invoke_from_event_loop(
            &self,
            action: Box<dyn FnOnce() + Send>,
        ) -> Result<(), slint::EventLoopError> {
            self.0.send(action).unwrap();
            Ok(())
        }
    }
    let (tx, rx) = mpsc::channel();
    slint::platform::set_platform(Box::new(Queue(tx))).unwrap();
    let ui = MainWindow::new().unwrap();
    let (sender, _commands) = tokio::sync::mpsc::unbounded_channel();
    let bridge = Bridge::new(&ui, sender, Default::default());
    bridge.bind_io_files(
        &ui,
        || {
            Ok(arboard::ImageData {
                width: 8,
                height: 8,
                bytes: [255, 0, 0, 255].repeat(64).into(),
            })
        },
        |_| Ok(()),
    );
    let files = ui.global::<IoFiles>();
    files.invoke_paste_image();
    let resize = || {
        files.invoke_resize_preview(files.get_original_image(), 4, 4);
        rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap()
    };
    let old = resize();
    files.set_translated_image(slint::Image::from_rgba8(
        slint::SharedPixelBuffer::clone_from_slice(&[0u8, 0, 255, 255].repeat(64), 8, 8),
    ));
    files.set_has_image(true);
    files.invoke_show_frame(false);
    old();
    assert_eq!(files.get_fitted_preview().size().width, 0);
    files.invoke_show_frame(true);
    let old = resize();
    files.invoke_clear_image();
    files.invoke_paste_image();
    old();
    assert_eq!(files.get_fitted_preview().size().width, 0);
    let obsolete = resize();
    let current = resize();
    obsolete();
    assert_eq!(files.get_fitted_preview().size().width, 0);
    current();
    assert_eq!(files.get_fitted_preview().size().width, 4);
    resize()();
    assert_eq!(files.get_fitted_preview().size().width, 4);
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
