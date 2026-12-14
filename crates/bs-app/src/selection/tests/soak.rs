//! Loopback only. Does not install global hooks, read clipboard data or capture the desktop.
use super::*;
use crate::{
    capture::{CaptureChange, CaptureWork},
    commands::{Command, Event},
    tests::next,
};

#[cfg(windows)]
fn handles() -> u32 {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0;
    // SAFETY: the pseudo-handle is valid until exit and count is writable.
    assert_ne!(
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) },
        0
    );
    count
}

#[tokio::test]
#[ignore = "100 mixed local cycles, optionally spread over BABELSNAP_SOAK_SECONDS"]
async fn mixed_controller_soak() {
    let seconds = std::env::var("BABELSNAP_SOAK_SECONDS")
        .map(|s| s.parse::<u64>().expect("duration in seconds"))
        .unwrap_or(0);
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&fixture, &server);
    for module in [MODULE, ModuleId::Capture] {
        let mut b = service.binding(module).unwrap();
        b.translation_model_id = Some("openai-compatible".into());
        service.select_module_binding(b, true).unwrap();
    }
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut selection = Coordinator::new(tx.clone(), false);
    selection.sync(service).unwrap();
    let start = Instant::now();
    let mut latencies = Vec::new();
    let cycles = 100.max(seconds.div_ceil(15)) as usize;
    for i in 1..=cycles {
        let iteration = Instant::now();
        selection
            .queue
            .submit(service.clone(), request(Some("obsolete")), tx.clone());
        let mut old = accept_request(&server, "obsolete").await;
        selection
            .operation(Operation::Cancel(selection.session_id()), service, &|_| {})
            .unwrap();
        let current = format!("current {i}");
        let begin = Instant::now();
        selection
            .queue
            .submit(service.clone(), request(Some(&current)), tx.clone());
        reply(&mut accept_request(&server, &current).await, &current).await;
        let displays = finish(&mut selection, &mut rx, service).await;
        assert!(
            matches!(displays.last(), Some(Display::Done(_,out)) if out.entry.translated_text==current)
        );
        latencies.push(begin.elapsed().as_micros());
        assert_disconnected(&mut old).await;
        selection
            .operation(Operation::Dismiss(selection.session_id()), service, &|_| {})
            .unwrap();
        assert!(selection.queue.request.is_none());
        bus.send(Command::Capture(CaptureChange::TriggerNow))
            .unwrap();
        next(&mut events, |e| matches!(e, Event::TriggerCapture(..))).await;
        let (send, recv) = tokio::sync::oneshot::channel();
        bus.send(Command::CaptureWork(CaptureWork::Text(
            ModuleId::Capture,
            "edited".into(),
            send,
            Default::default(),
        )))
        .unwrap();
        reply(&mut accept_request(&server, "edited").await, "ready").await;
        let (text, _) = timeout(Duration::from_secs(4), recv)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(text, "ready");
        for enabled in [false, true] {
            bus.send(Command::Lab(MODULE, enabled)).unwrap();
            next(
                &mut events,
                |e| matches!(e,Event::Snapshot(s) if s.labs.is_enabled(MODULE)==enabled),
            )
            .await;
        }
        if i == 1 || i % 20 == 0 || i == cycles {
            let rss = bs_platform::current_process_rss_bytes();
            #[cfg(windows)]
            let count = handles();
            #[cfg(not(windows))]
            let count = 0;
            eprintln!(
                "cycle={i} elapsed_s={} rss={rss:?} handles={count} cycle_ms={}",
                start.elapsed().as_secs(),
                iteration.elapsed().as_millis()
            );
        }
        let deadline = start + Duration::from_secs_f64(seconds as f64 * i as f64 / cycles as f64);
        tokio::time::sleep_until(deadline.into()).await;
    }
    selection.shutdown().await;
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    let rows = service
        .search_history(&HistoryQuery {
            limit: 2 * cycles + 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rows.len(), cycles * 2);
    assert_eq!(
        rows.iter()
            .filter(|e| e.content.source_kind == HistorySourceKind::Selection)
            .map(|e| &e.content.source_text)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        cycles
    );
    assert!(!rows.iter().any(|e| e.content.source_text == "obsolete"));
    latencies.sort_unstable();
    eprintln!(
        "cycles={cycles} elapsed_s={} selection_us p50={} p95={} max={} cancellations={cycles}",
        start.elapsed().as_secs(),
        latencies[cycles.div_ceil(2) - 1],
        latencies[(cycles * 95).div_ceil(100) - 1],
        latencies[cycles - 1]
    );
}
