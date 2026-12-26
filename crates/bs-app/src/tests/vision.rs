//! The loopback fixture verifies consent, request shape and delivery, not model quality.
use super::*;
use crate::capture::{CaptureTranslation, CaptureWork};
use bs_core::{CaptureTranslationMode as Mode, ProviderRegistry, VisionIssue, VisionOutput};
use tokio::sync::oneshot;

const CAP: ModuleId = ModuleId::Capture;

fn frame() -> Arc<bs_platform::CapturedFrame> {
    bs_platform::CapturedFrame {
        width: 42,
        height: 21,
        rgba: [16, 32, 48, 255].repeat(42 * 21),
    }
    .into()
}

async fn setup() -> (Fixture, TcpListener, String) {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service = &fixture.service;
    service
        .register_local_model(
            &format!("http://{}", server.local_addr().unwrap()),
            "test-image-translator",
            Zeroizing::default(),
            ModelKind::Translation,
            false,
        )
        .unwrap();
    let mut model = service
        .settings
        .pool()
        .unwrap()
        .assets()
        .iter()
        .find(|a| a.name == "test-image-translator")
        .unwrap()
        .clone();
    assert_eq!(model.image_input, Some(false));
    assert_eq!(
        ProviderRegistry::vision_support(&model),
        Err(VisionIssue::TextOnly)
    );
    model.image_input = Some(true);
    assert_eq!(
        ProviderRegistry::vision_support(&model),
        Ok(VisionOutput::Text)
    );
    let id = model.id.clone();
    service
        .settings
        .update_pool(|p| p.upsert_asset(model))
        .unwrap();
    (fixture, server, id)
}

fn enable(service: &AppService, id: &str) {
    let mut binding = service.binding(CAP).unwrap();
    binding.capture_mode = Mode::Vision;
    binding.vision_model_id = Some(id.into());
    binding.source_language = "en".into();
    service.select_module_binding(binding, false).unwrap();
}

#[tokio::test]
async fn every_target_uses_a_single_local_png_request_and_returns_text_without_invented_boxes() {
    let (fixture, server, id) = setup().await;
    let service = &fixture.service;
    let original = service.binding(CAP).unwrap();
    enable(service, &id);
    for &target in &bs_core::TRANSLATION_LANGUAGES[1..] {
        let mut b = service.binding(CAP).unwrap();
        b.target_language = target.into();
        service.select_module_binding(b, false).unwrap();
        let (tx, rx) = oneshot::channel();
        CaptureWork::Translate(CAP, frame(), tx, Default::default())
            .start(service.clone(), Default::default());
        let (mut socket, body) = mock::accept_request_body(&server).await;
        assert!(body.contains("data:image/png;base64,iVBOR"));
        assert!(body.contains("test-image-translator"));
        assert!(body.contains(&format!("from en to {target}.")));
        let expected = format!("translated for {target}");
        reply(&mut socket, &expected).await;
        let CaptureTranslation::Text(text) = rx.await.unwrap().unwrap() else {
            panic!("invented a translated image without coordinates");
        };
        assert!(text.lines.is_empty() && text.text.is_empty());
        assert_eq!(text.translation.as_deref(), Some(expected.as_str()));
        assert!(
            service
                .search_history(&HistoryQuery::default())
                .unwrap()
                .iter()
                .any(|row| {
                    let entry = &row.content;
                    entry.source_text.is_empty()
                        && entry.ocr_engine_name.is_none()
                        && entry.target_language == target
                        && entry.translated_text == expected
                })
        );
    }
    let restored = open(&fixture.paths);
    let mut b = restored.binding(CAP).unwrap();
    assert_eq!(b.capture_mode, Mode::Vision);
    assert_eq!(b.vision_model_id.as_deref(), Some(id.as_str()));
    assert_eq!(b.translation_model_id, original.translation_model_id);
    assert_eq!(b.ocr_model_id, original.ocr_model_id);
    b.capture_mode = Mode::Ocr;
    restored.select_module_binding(b, false).unwrap();
    let pool = open(&fixture.paths).settings.pool().unwrap();
    assert_eq!(
        pool.bindings()[&CAP].vision_model_id.as_deref(),
        Some(id.as_str())
    );
    assert!(pool.capture_vision_model().is_none());
}

#[tokio::test]
async fn switching_mode_drops_pending_pixels_and_embedded_text_never_uses_a_hidden_provider() {
    let (fixture, server, id) = setup().await;
    let (bus, mut events, task) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    let (delayed_tx, delayed_rx) = oneshot::channel();
    let delayed = CaptureWork::Translate(CAP, frame(), delayed_tx, Default::default());
    for change in [
        BindingChange::CaptureMode(Mode::Vision),
        BindingChange::VisionModel(id.clone()),
    ] {
        bus.send(Command::Bind(CAP, change)).unwrap();
        next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    }
    bus.send(Command::CaptureWork(delayed)).unwrap();
    assert!(
        timeout(Duration::from_secs(2), delayed_rx)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );
    let (tx, rx) = oneshot::channel();
    bus.send(Command::CaptureWork(CaptureWork::Text(
        CAP,
        "never send".into(),
        tx,
        Default::default(),
    )))
    .unwrap();
    assert!(matches!(
        rx.await.unwrap(),
        Err(AppError::Message("vision-text"))
    ));
    let (tx, rx) = oneshot::channel();
    bus.send(Command::CaptureWork(CaptureWork::Translate(
        CAP,
        frame(),
        tx,
        Default::default(),
    )))
    .unwrap();
    let mut old = accept_request(&server, "data:image/png;base64").await;
    bus.send(Command::Bind(CAP, BindingChange::CaptureMode(Mode::Ocr)))
        .unwrap();
    next(
        &mut events,
        |e| matches!(e,Event::Snapshot(s) if s.pool.bindings()[&CAP].capture_mode==Mode::Ocr),
    )
    .await;
    assert!(
        timeout(Duration::from_secs(3), rx)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_disconnected(&mut old).await;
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

#[tokio::test]
async fn declaration_is_not_verification_and_route_edits_invalidate_both_probe_and_binding() {
    let (fixture, server, id) = setup().await;
    let s = &fixture.service;
    assert!(!s.snapshot().unwrap().verified_images.contains(&id));
    for answer in ["unexpected", "Hello"] {
        let local = s.clone();
        let name = id.clone();
        let probe = tokio::spawn(async move { local.test_image_input(&name).await });
        let (mut socket, body) = mock::accept_request_body(&server).await;
        assert!(body.contains("data:image/png;base64,iVBOR"));
        assert!(body.contains("without translation"));
        assert!(!body.contains("Hello"));
        reply(&mut socket, answer).await;
        let result = probe.await.unwrap();
        if answer == "Hello" {
            assert!(result.unwrap().ok);
        } else {
            assert!(matches!(result, Err(AppError::Message("vision-sample"))));
        }
        assert_eq!(
            s.snapshot().unwrap().verified_images.contains(&id),
            answer == "Hello"
        );
    }
    assert!(
        open(&fixture.paths)
            .snapshot()
            .unwrap()
            .verified_images
            .is_empty()
    );
    enable(s, &id);
    let mut model = s.settings.pool().unwrap().asset(&id).unwrap().clone();
    model.remote_model_name = Some("replacement".into());
    s.settings.update_pool(|p| p.upsert_asset(model)).unwrap();
    let snapshot = s.snapshot().unwrap();
    assert!(!snapshot.verified_images.contains(&id));
    assert!(snapshot.pool.bindings()[&CAP].vision_model_id.is_none());
    assert!(matches!(
        s.translate_capture(CAP, frame()).await,
        Err(AppError::Message("vision-unavailable"))
    ));
    enable(s, &id);
    s.remove_custom_model(&id).unwrap();
    let reopened = open(&fixture.paths);
    let pool = reopened.settings.pool().unwrap();
    assert_eq!(pool.bindings()[&CAP].capture_mode, Mode::Vision);
    assert!(pool.capture_vision_model().is_none());
    assert!(pool.resolve_module_translation(CAP).is_some());
    assert!(matches!(
        reopened.translate_capture(CAP, frame()).await,
        Err(AppError::Message("vision-unavailable"))
    ));
    assert!(
        timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn removing_the_text_model_guards_ocr_translation_without_disabling_separate_vision() {
    let (fixture, server, id) = setup().await;
    let s = &fixture.service;
    let mut text = s.settings.pool().unwrap().asset(&id).unwrap().clone();
    text.id = "text-neighbor".into();
    text.image_input = Some(false);
    s.settings.update_pool(|p| p.upsert_asset(text)).unwrap();
    let mut binding = s.binding(CAP).unwrap();
    binding.translation_model_id = Some("text-neighbor".into());
    s.select_module_binding(binding, true).unwrap();
    enable(s, &id);
    s.remove_custom_model("text-neighbor").unwrap();
    let reopened = Arc::new(open(&fixture.paths));
    let pool = reopened.settings.pool_for_image_translation(CAP).unwrap();
    assert_eq!(pool.capture_vision_model().unwrap().id, id);
    assert!(reopened.settings.pool_for_translation(CAP).is_err());
    let (tx, rx) = oneshot::channel();
    CaptureWork::Translate(CAP, frame(), tx, Default::default())
        .start(reopened.clone(), Default::default());
    reply(
        &mut accept_request(&server, "data:image/png;base64").await,
        "image only",
    )
    .await;
    assert!(matches!(rx.await.unwrap(), Ok(CaptureTranslation::Text(_))));
    let mut b = reopened.binding(CAP).unwrap();
    b.capture_mode = Mode::Ocr;
    reopened.select_module_binding(b, false).unwrap();
    assert!(reopened.settings.pool_for_image_translation(CAP).is_err());
}

#[test]
fn vision_reasons_do_not_infer_from_names_or_treat_remote_destinations_as_local() {
    let mut model = bs_core::ModelPoolState::default()
        .asset("openai-compatible")
        .unwrap()
        .clone();
    model.name = "Vision OCR".into();
    model.is_built_in = false;
    model.image_input = None;
    assert_eq!(
        ProviderRegistry::vision_support(&model),
        Err(VisionIssue::Undeclared)
    );
    model.image_input = Some(true);
    model.endpoint = Some("https://example.invalid/v1".into());
    assert_eq!(
        ProviderRegistry::vision_support(&model),
        Err(VisionIssue::RemoteEndpoint)
    );
    model.provider_key = "anthropic".into();
    assert_eq!(
        ProviderRegistry::vision_support(&model),
        Err(VisionIssue::UnsupportedBackend)
    );
    model.kind = ModelKind::Ocr;
    assert_eq!(
        ProviderRegistry::vision_support(&model),
        Err(VisionIssue::OcrOnly)
    );
}

#[tokio::test]
async fn a_click_during_a_failed_snapshot_cannot_reach_the_recovered_recipient() {
    let (fixture, server, id) = setup().await;
    enable(&fixture.service, &id);
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    // A directory in place of the isolated fixture's vault makes its read fail.
    let blocker = fixture.paths.data_root.join("secrets.bin");
    std::fs::create_dir(&blocker).unwrap();
    bus.send(Command::Lab(CAP, true)).unwrap();
    next(&mut events, |e| matches!(e, Event::SnapshotUnavailable)).await;
    next(&mut events, |e| {
        matches!(e, Event::Error(AppError::Storage(_)))
    })
    .await;
    let (tx, rx) = oneshot::channel();
    let deferred = CaptureWork::Translate(CAP, frame(), tx, Default::default());
    std::fs::remove_dir(&blocker).unwrap();
    bus.send(Command::Lab(CAP, true)).unwrap();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    bus.send(Command::CaptureWork(deferred)).unwrap();
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), rx)
            .await
            .unwrap()
            .unwrap(),
        Err(AppError::Message("capture-changed"))
    ));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), server.accept())
            .await
            .is_err()
    );
    let (tx, rx) = oneshot::channel();
    bus.send(Command::CaptureWork(CaptureWork::Translate(
        CAP,
        frame(),
        tx,
        Default::default(),
    )))
    .unwrap();
    let (mut socket, _) = mock::accept_request_body(&server).await;
    reply(&mut socket, "after recovery").await;
    assert!(
        matches!(rx.await.unwrap().unwrap(), CaptureTranslation::Text(t) if t.translation.as_deref() == Some("after recovery"))
    );
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[test]
fn capture_picker_offers_only_catalogued_pairs_for_managed_vision() {
    use slint::Model;
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let id = bs_core::catalog::QWEN3_VL_4B;
    enable(service, id);
    let selected = || {
        let snapshot = service.snapshot().unwrap();
        let groups =
            crate::view_model::pool_groups(&snapshot, ModelKind::Translation, Some(CAP), false);
        let rows = groups.row_data(0).unwrap().rows;
        assert_eq!(rows.iter().filter(|r| r.downloadable).count(), 5);
        rows.iter().find(|r| r.id == id).unwrap()
    };
    let row = selected();
    assert!(row.downloadable && !row.selectable && !row.current);
    assert!(!row.needs_base && row.reason.contains("视觉投影"));
    let snapshot = service.snapshot().unwrap();
    for english in [true, false] {
        let groups =
            crate::view_model::pool_groups(&snapshot, ModelKind::Translation, Some(CAP), english);
        for group in groups.iter() {
            for item in group.rows.iter() {
                assert!(!item.reason.is_empty(), "missing reason for {}", item.id);
                if item.downloadable {
                    assert!(!item.needs_base && !item.selectable);
                    assert!(
                        item.reason
                            .contains(if english { "projector" } else { "投影" })
                    );
                }
            }
        }
    }
    let pair = bs_core::catalog::vision_package(id).unwrap();
    let dir = fixture.paths.models_dir.join(id);
    fs::create_dir_all(&dir).unwrap();
    let main = dir.join(pair.model.name);
    fs::File::create(&main)
        .unwrap()
        .set_len(pair.model.size)
        .unwrap();
    service
        .settings
        .update_pool(|pool| {
            let mut asset = pool.asset(id)?.clone();
            asset.local_file_path = Some(main);
            asset.install_state = bs_core::ModelInstallState::Ready;
            pool.upsert_asset(asset)
        })
        .unwrap();
    assert!(!selected().selectable);
    let path = dir.join(pair.projector.name);
    fs::File::create(&path)
        .unwrap()
        .set_len(pair.projector.size)
        .unwrap();
    let row = selected();
    assert!(row.ready && row.selectable && row.current && row.image_test);
    fs::remove_file(path).unwrap();
    assert!(!selected().selectable);
}

#[tokio::test]
#[ignore = "requires a verified local pair in BS_VISION_DIR and a multimodal BABELSNAP_LLAMA_SERVER"]
async fn real_managed_vision_capture() {
    let fixture = Fixture::new(false);
    let id = std::env::var("BS_VISION_ID").unwrap();
    let dir = std::path::PathBuf::from(std::env::var_os("BS_VISION_DIR").unwrap());
    let pair = bs_core::catalog::vision_package(&id).unwrap();
    let service = &fixture.service;
    service
        .settings
        .update_pool(|pool| {
            let mut asset = pool.asset(&id)?.clone();
            asset.local_file_path = Some(dir.join(pair.model.name));
            asset.install_state = bs_core::ModelInstallState::Ready;
            pool.upsert_asset(asset)
        })
        .unwrap();
    enable(service, &id);
    let mut binding = service.binding(CAP).unwrap();
    binding.target_language = "zh-Hans".into();
    service
        .select_module_binding(binding.clone(), false)
        .unwrap();
    let snapshot = service.snapshot().unwrap();
    let asset = snapshot.pool.capture_vision_model().unwrap();
    assert!(snapshot.model_ready(asset));
    let network = service.network().unwrap();
    let output = network
        .router
        .translate_capture_image(&binding, asset, bs_ocr::probe_png())
        .await
        .unwrap();
    network.runtime.unload().await.unwrap();
    eprintln!("{id} synthetic Hello: {}", output.translated_text);
    assert!(output.translated_text.contains("你好") || output.translated_text.contains("您好"));
}
