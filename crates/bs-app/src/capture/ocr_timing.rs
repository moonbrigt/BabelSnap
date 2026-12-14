//! End-to-end local OCR, including the native editor and an in-memory copy target.
use super::*;
use crate::{capture::CaptureWork, controller::AppService};
use bs_core::catalog::WINDOWS_NATIVE_OCR;
use bs_platform::diagnostics;
use std::time::Instant;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;

fn select_local(service: &AppService, id: &str) {
    assert!([RAPID_DEFAULT, WINDOWS_NATIVE_OCR].contains(&id));
    let mut binding = service.binding(ModuleId::Capture).unwrap();
    binding.ocr_model_id = Some(id.into());
    binding.source_language = "en".into();
    service
        .settings
        .update_pool(|pool| pool.bind_module(binding))
        .unwrap();
}

async fn recognize(service: &Arc<AppService>, frame: &Arc<CapturedFrame>) -> RecognizedText {
    let (tx, rx) = oneshot::channel();
    CaptureWork::Recognize(ModuleId::Capture, frame.clone(), tx, Default::default())
        .start(service.clone(), CancellationToken::new());
    rx.await.unwrap().unwrap()
}

fn present(frame: &CapturedFrame, result: RecognizedText, started: Instant, iteration: usize) {
    let recognition_us = started.elapsed().as_micros();
    let expected = result.text.clone();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ui = ocr_window::open(frame.clone(), result, tx).unwrap();
    ocr_window::bind_copy(&ui, move |text| text == expected.as_str());
    let window_started = Instant::now();
    loop {
        settle(1);
        if let Some(hwnd) = crate::capture::native::hwnd(ui.window())
            && ui.window().is_visible()
            && unsafe { GetActiveWindow() } == hwnd
        {
            break;
        }
        assert!(window_started.elapsed() < Duration::from_secs(4));
    }
    assert_eq!(unsafe { DwmFlush() }, 0);
    let visible_us = started.elapsed().as_micros();
    ui.set_editing(true);
    assert!(!ui.get_source_text().is_empty());
    assert!(ui.invoke_copy_all());
    let copy_us = started.elapsed().as_micros();
    ui.hide().unwrap();
    eprintln!(
        "iteration={iteration} recognition_us={recognition_us} visible_us={visible_us} copy_us={copy_us}"
    );
}

#[test]
#[ignore = "interactive Windows, local English OCR, installed RapidOCR, default 120 s idle timer"]
fn installed_ocr_cold_hot_and_editor_delivery() {
    let models =
        std::env::var_os("BS_REVIEW_058_BASE").expect("install the local OCR fixture first");
    bs_platform::enable_per_monitor_dpi_awareness();
    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(crate::selection::window_attributes)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = Fixture::new(false);
    let logging = diagnostics::start(&fixture.paths.data_root).unwrap();
    assert!(diagnostics::enabled(), "set BABELSNAP_DIAG_LOG=1");
    runtime.block_on(import_rapid(&fixture, models));
    let service = Arc::new(crate::tests::open(&fixture.paths));
    select_local(&service, RAPID_DEFAULT);
    let frame = Arc::new(source_frame());
    assert!(!service.rapid_ocr.status().loaded);
    let started = Instant::now();
    let first = runtime.block_on(recognize(&service, &frame));
    assert!(first.lines.len() >= 4 && service.rapid_ocr.status().loaded);
    let engine = first.engine.clone();
    let text = first.text.clone();
    present(&frame, first, started, 0);
    for i in 1..=30 {
        let started = Instant::now();
        let next = runtime.block_on(recognize(&service, &frame));
        assert_eq!(next.text, text);
        present(&frame, next, started, i);
    }

    runtime.block_on(async {
        // Same dimensions but no text. A stale cached result would expose the old rows.
        let empty = Arc::new(blank(frame.width, frame.height, [255; 4]));
        let result = recognize(&service, &empty).await;
        assert!(result.text.trim().is_empty() && result.lines.is_empty());
        assert_eq!(recognize(&service, &frame).await.text, text);
        select_local(&service, WINDOWS_NATIVE_OCR);
        let native = recognize(&service, &frame).await;
        assert_ne!(native.engine, engine);
        assert!(!native.text.is_empty());
        select_local(&service, RAPID_DEFAULT);
        assert_eq!(recognize(&service, &frame).await.text, text);
        service.network().unwrap().ocr.unload_local().await;
        assert!(!service.rapid_ocr.status().loaded);
        let started = Instant::now();
        assert_eq!(recognize(&service, &frame).await.text, text);
        eprintln!("manual_reload_us={}", started.elapsed().as_micros());
        let mut status = service.rapid_ocr.subscribe();
        assert!(status.borrow().loaded);
        let timeout = status.borrow().idle_unload_secs;
        assert_eq!(timeout, 120);
        let idle = Instant::now();
        tokio::time::timeout(
            Duration::from_secs(timeout + 15),
            status.wait_for(|s| !s.loaded),
        )
        .await
        .unwrap()
        .unwrap();
        eprintln!("idle_unload_ms={}", idle.elapsed().as_millis());
        let started = Instant::now();
        assert_eq!(recognize(&service, &frame).await.text, text);
        assert!(status.borrow().loaded);
        eprintln!("idle_reload_us={}", started.elapsed().as_micros());
        service.network().unwrap().ocr.unload_local().await;
    });
    drop(logging);
    let events = fs::read_to_string(diagnostics::log_path(&fixture.paths.data_root)).unwrap();
    assert!(!events.contains("Component library") && !events.contains("ORT_DYLIB_PATH"));
    for event in events.lines().filter(|line| line.starts_with("timing ")) {
        eprintln!("{event}");
    }
    assert_eq!(events.matches("stage=OcrReused ").count(), 30);
    assert_eq!(events.matches("stage=OcrEditable ").count(), 31);
    assert_eq!(events.matches("stage=OcrModelLoad ").count(), 3);
}
