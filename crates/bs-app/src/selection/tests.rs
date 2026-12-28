use super::*;
use crate::tests::{
    Fixture, configure_mock,
    mock::{accept_request, assert_disconnected, reply},
    open,
};
use bs_core::{
    HistoryQuery, HistorySourceKind, HoldModifier, IntPoint, selection::ForegroundAppInfo,
};
use bs_platform::SelectionTarget;
use std::{cell::RefCell, time::Duration};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};

pub(super) fn request(text: Option<&str>) -> Request {
    Request {
        sample: SelectionSample {
            target: SelectionTarget { window: 0, pid: 0 },
            input: SelectionInput::Hotkey,
            point: IntPoint::default(),
            time: Instant::now(),
            clipboard_sequence: 0,
            #[cfg(windows)]
            focus: None,
        },
        app: ForegroundAppInfo {
            process_name: "fixture-editor".into(),
            ..Default::default()
        },
        direct: false,
        text: text.map(str::to_owned),
        target: "en".into(),
        model_id: None,
    }
}
async fn finish(
    c: &mut Coordinator,
    rx: &mut mpsc::UnboundedReceiver<Update>,
    s: &Arc<AppService>,
) -> Vec<Display> {
    let events = RefCell::new(Vec::new());
    timeout(Duration::from_secs(5), async {
        loop {
            let update = rx.recv().await.unwrap();
            let done = matches!(update,Update::Finished(id,_) if id==c.queue.generation);
            c.update(update, s, &|e| events.borrow_mut().push(e))
                .unwrap();
            if done {
                break;
            }
        }
    })
    .await
    .unwrap();
    events.into_inner()
}
#[tokio::test(flavor = "current_thread")]
async fn a_queued_selection_cannot_follow_an_endpoint_edit_even_before_cancellation() {
    let fixture = Fixture::new(false);
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &first);
    let service = &fixture.service;
    let mut binding = service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    service.select_module_binding(binding, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(service).unwrap();
    c.queue
        .submit(service.clone(), request(Some("queued for first")), tx);
    // No yield between submit and save. Deliberately withhold route_changed.
    configure_mock(&fixture, &second);
    timeout(Duration::from_secs(3), async {
        loop {
            if let Update::Finished(_, result) = rx.recv().await.unwrap() {
                assert!(result.is_err());
                break;
            }
        }
    })
    .await
    .unwrap();
    for server in [first, second] {
        assert!(
            timeout(Duration::from_millis(80), server.accept())
                .await
                .is_err()
        );
    }
    assert!(
        service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn developer_selection_substages_follow_each_queued_request() {
    use bs_platform::diagnostics;

    if !crate::tests::in_diagnostics_process() {
        return;
    }
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&fixture, &server);
    let mut binding = service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    service.select_module_binding(binding, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(service).unwrap();
    let _session = diagnostics::start(&fixture.paths.data_root).unwrap();
    diagnostics::set_developer(&fixture.paths.data_root, true).unwrap();

    let mut rejected = request(None);
    rejected.sample.target.pid = std::process::id();
    c.queue.submit(service.clone(), rejected, tx.clone());
    assert!(matches!(
        finish(&mut c, &mut rx, service).await.as_slice(),
        [Display::Failed(_, "selection-target", false)]
    ));
    c.queue
        .submit(service.clone(), request(Some("private selection")), tx);
    reply(
        &mut accept_request(&server, "private selection").await,
        "translated",
    )
    .await;
    assert!(matches!(
        finish(&mut c, &mut rx, service).await.last(),
        Some(Display::Done(..))
    ));
    c.shutdown().await;

    let archive = diagnostics::archive().unwrap();
    assert_eq!((archive.skipped, archive.recovered), (0, 0));
    let logs = archive.logs;
    let id = |line: &str| {
        line.split_ascii_whitespace()
            .find_map(|field| field.strip_prefix("id="))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let queued: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("stage=SelectionQueue "))
        .map(id)
        .collect();
    assert_eq!(queued.len(), 2);
    assert_ne!(queued[0], queued[1]);
    let workers: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("stage=worker_queue "))
        .map(id)
        .collect();
    assert_eq!(workers, queued);
    assert_eq!(
        id(logs
            .lines()
            .find(|line| line.contains("stage=acquire_target "))
            .unwrap()),
        queued[0]
    );
    for marker in [
        "stage=SelectionAcquired ",
        "stage=client_init ",
        "stage=client_ready ",
        "stage=NetworkResponse ",
        "translate ",
        "stage=provider ",
        "stage=translation ",
    ] {
        let line = logs
            .lines()
            .find(|line| line.contains(marker))
            .unwrap_or_else(|| panic!("missing {marker} in {logs}"));
        assert_eq!(id(line), queued[1], "{marker}");
    }
    assert!(!logs.contains("private selection"));
}

#[tokio::test]
async fn selection_delivers_translation_even_when_history_cannot_open() {
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    std::fs::create_dir_all(&fixture.paths.history_db).unwrap();
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&fixture, &server);
    let mut binding = service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    service.select_module_binding(binding, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(service).unwrap();
    c.queue
        .submit(service.clone(), request(Some("history unreachable")), tx);
    reply(
        &mut accept_request(&server, "history unreachable").await,
        "delivered",
    )
    .await;
    let events = finish(&mut c, &mut rx, service).await;
    assert!(
        matches!(events.last(), Some(Display::Done(_, out)) if out.entry.translated_text == "delivered" && out.history_id.is_none())
    );
    assert!(service.search_history(&HistoryQuery::default()).is_err());
    c.shutdown().await;
}
#[tokio::test]
async fn selection_queue_survives_failure_and_only_latest_result_reaches_history() {
    let f = Fixture::new(false);
    let s = &f.service;
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&f, &server);
    let mut binding = s.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    s.select_module_binding(binding, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(s).unwrap();
    c.queue.submit(s.clone(), request(None), tx.clone());
    assert!(matches!(
        finish(&mut c, &mut rx, s).await.as_slice(),
        [Display::Failed(_, "selection-target", false)]
    ));
    c.queue
        .submit(s.clone(), request(Some("provider error")), tx.clone());
    use crate::tests::mock::{Response, respond};
    respond(
        accept_request(&server, "provider error").await,
        Response::Reject,
    )
    .await;
    assert!(matches!(
        finish(&mut c, &mut rx, s).await.last(),
        Some(Display::Failed(_, "selection-translation-failed", false))
    ));
    c.queue
        .submit(s.clone(), request(Some("first success")), tx.clone());
    reply(&mut accept_request(&server, "first success").await, "one").await;
    assert!(
        matches!(finish(&mut c,&mut rx,s).await.last(),Some(Display::Done(_,out)) if out.entry.translated_text=="one")
    );
    c.queue
        .submit(s.clone(), request(Some("slow selection")), tx.clone());
    let mut slow = accept_request(&server, "slow selection").await;
    c.queue
        .submit(s.clone(), request(Some("new selection")), tx.clone());
    assert_disconnected(&mut slow).await;
    reply(
        &mut accept_request(&server, "new selection").await,
        "latest",
    )
    .await;
    let events = finish(&mut c, &mut rx, s).await;
    assert!(
        matches!(events.as_slice(),[Display::Busy(_,_,text,_,_),Display::Done(_,out)] if text=="new selection" && out.entry.translated_text=="latest")
    );
    let entries = s.search_history(&HistoryQuery::default()).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|e| e.content.source_kind == HistorySourceKind::Selection
                && e.content.source_app.as_deref() == Some("fixture-editor")
                && e.content.source_text != "slow selection")
    );
    let Display::Done(_, out) = events.last().unwrap() else {
        unreachable!()
    };
    let path = s
        .save_text_markdown(
            &s.paths.results_dir,
            out.entry.clone(),
            out.history_id.as_deref(),
        )
        .unwrap();
    assert!(path.is_file());
    assert!(
        s.search_history(&HistoryQuery::default())
            .unwrap()
            .iter()
            .any(|e| e.content.result_file_path.as_ref() == Some(&path))
    );
    let session = c.session_id();
    c.operation(
        Operation::Retry(session, Some("ja".into()), None),
        s,
        &|_| {},
    )
    .unwrap();
    let mut slow = accept_request(&server, "new selection").await;
    c.operation(
        Operation::Retry(session, Some("de".into()), None),
        s,
        &|_| {},
    )
    .unwrap();
    assert_disconnected(&mut slow).await;
    reply(
        &mut accept_request(&server, "new selection").await,
        "Deutsch",
    )
    .await;
    assert!(
        matches!(finish(&mut c,&mut rx,s).await.last(),Some(Display::Done(id,out)) if *id==session && out.entry.target_language=="de")
    );
    c.shutdown().await;
}
#[tokio::test]
async fn each_popup_target_reaches_the_request_result_and_history() {
    let f = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&f, &server);
    let mut binding = f.service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    f.service.select_module_binding(binding, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(&f.service).unwrap();
    for &target in &bs_core::TRANSLATION_LANGUAGES[1..] {
        let mut req = request(Some("phrase"));
        req.target = target.into();
        c.queue.submit(f.service.clone(), req, tx.clone());
        let (mut socket, body) = crate::tests::mock::accept_request_body(&server).await;
        assert!(body.contains(&format!("to {target}.")));
        let text = format!("popup {target}");
        reply(&mut socket, &text).await;
        assert!(matches!(finish(&mut c, &mut rx, &f.service).await.last(),
            Some(Display::Done(_, out)) if out.entry.target_language == target && out.entry.translated_text == text));
        assert!(
            f.service
                .search_history(&HistoryQuery::default())
                .unwrap()
                .iter()
                .any(|r| r.content.target_language == target
                    && r.content.translated_text == text
                    && r.content.source_kind == HistorySourceKind::Selection)
        );
    }
    c.shutdown().await;
}

#[tokio::test]
async fn a_route_change_cancels_queued_input_and_invalidates_the_popup_session() {
    let f = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&f, &server);
    let mut binding = f.service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    f.service.select_module_binding(binding, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(&f.service).unwrap();
    c.queue
        .submit(f.service.clone(), request(Some("old target")), tx.clone());
    let mut slow = accept_request(&server, "old target").await;
    let old_session = c.session_id();
    let stale = rx.recv().await.unwrap();
    let sample = request(None).sample;
    c.route_changed();
    assert_disconnected(&mut slow).await;
    assert_ne!(c.session_id(), old_session);
    assert!(c.queue.request.is_none());
    let reject = |_: Display| panic!("stale selection was displayed");
    c.update(stale, &f.service, &reject).unwrap();
    c.update(Update::Input(c.epoch, sample), &f.service, &reject)
        .unwrap();
    c.operation(
        Operation::Retry(old_session, None, None),
        &f.service,
        &reject,
    )
    .unwrap();
    c.queue
        .submit(f.service.clone(), request(Some("queued")), tx);
    c.route_changed();
    c.shutdown().await;
    assert!(
        timeout(Duration::from_millis(100), server.accept())
            .await
            .is_err()
    );
    assert!(
        f.service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn main_window_selection_binding_change_closes_old_results_before_snapshot() {
    use crate::commands::{BindingChange, Command, Event};
    use crate::tests::next;
    let f = Fixture::new(false);
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&f, &server);
    let (bus, mut events, controller) = f.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    bus.send(Command::Bind(
        MODULE,
        BindingChange::Model(ModelKind::Translation, Some("openai-compatible".into())),
    ))
    .unwrap();
    let first = next(&mut events, |e| {
        matches!(e, Event::Selection(Display::Close) | Event::Snapshot(_))
    })
    .await;
    assert!(matches!(first, Event::Selection(Display::Close)));
    next(&mut events, |e| matches!(e, Event::Snapshot(s) if s.pool.bindings()[&MODULE].translation_model_id.as_deref() == Some("openai-compatible"))).await;
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
}

#[tokio::test]
async fn cancelling_a_translation_allows_an_immediate_retry_and_filters_stale_results() {
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&fixture, &server);
    let mut binding = service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    service.select_module_binding(binding, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(service).unwrap();
    c.queue
        .submit(service.clone(), request(Some("retry this")), tx);
    let mut slow = accept_request(&server, "retry this").await;
    let session = c.session_id();
    let generation = c.queue.generation;
    c.update(rx.recv().await.unwrap(), service, &|event| {
        assert!(matches!(event, Display::Busy(..)))
    })
    .unwrap();
    c.operation(Operation::Cancel(session), service, &|event| {
        assert!(matches!(event, Display::Cancelled(id) if id == session))
    })
    .unwrap();
    c.operation(
        Operation::Retry(session, Some("ko".to_owned()), None),
        service,
        &|_| {},
    )
    .unwrap();
    let (mut socket, body) = crate::tests::mock::accept_request_body(&server).await;
    assert!(body.contains("retry this") && body.contains("to ko."));
    reply(&mut socket, "again").await;
    let events = finish(&mut c, &mut rx, service).await;
    let Some(Display::Done(id, out)) = events.last() else {
        panic!("missing retry result")
    };
    assert_eq!(*id, session);
    assert_eq!(out.entry.target_language, "ko");
    assert_eq!(out.entry.translated_text, "again");
    assert_disconnected(&mut slow).await;
    let mut stale = out.entry.clone();
    stale.translated_text = "discard this".into();
    c.update(Update::Finished(generation, Ok(stale)), service, &|_| {
        panic!("stale request reached UI")
    })
    .unwrap();
    let history = service.search_history(&HistoryQuery::default()).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content.translated_text, "again");
    c.shutdown().await;
}

#[tokio::test]
async fn hold_modifier_drag_survives_same_process_activation_and_rejects_other_targets() {
    use SelectionInput::*;

    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut coordinator = Coordinator::new(tx, false);
    coordinator.settings = Some(SelectionSettings {
        blacklisted_processes: vec!["blocked popup".into()],
        ..Default::default()
    });

    let foreground = std::cell::Cell::new(Some(1));
    let mut send = |window, pid, title: &str, input, x, elapsed| {
        coordinator
            .trigger(
                service,
                SelectionSample {
                    target: SelectionTarget { window, pid },
                    input,
                    point: IntPoint::new(x, 0),
                    time: coordinator.origin + Duration::from_millis(elapsed),
                    clipboard_sequence: 0,
                    #[cfg(windows)]
                    focus: None,
                },
                ForegroundAppInfo {
                    pid,
                    process_name: "fixture-editor".into(),
                    window_title: title.into(),
                    ..Default::default()
                },
                || {
                    Some((
                        SelectionTarget {
                            window: foreground.get()?,
                            pid: 10,
                        },
                        ForegroundAppInfo {
                            pid: 10,
                            process_name: "fixture-editor".into(),
                            window_title: "document".into(),
                            ..Default::default()
                        },
                    ))
                },
                &|_| {},
            )
            .unwrap();
        coordinator
            .queue
            .request
            .as_ref()
            .map(|request| request.sample.target)
    };
    let down = Down { held: true };
    let up = Up { held: false };
    let release = Modifier {
        key: HoldModifier::Ctrl,
        pressed: false,
    };
    assert_eq!(send(1, 10, "main", down, 0, 0), None);
    assert_eq!(send(2, 11, "other process", up, 40, 75), None);
    assert_eq!(send(1, 10, "main", down, 0, 100), None);
    assert_eq!(send(2, 10, "blocked popup", up, 40, 175), None);
    assert_eq!(send(1, 10, "main", down, 0, 200), None);
    assert_eq!(send(2, 10, "blocked popup", release, 30, 260), None);
    assert_eq!(send(1, 10, "main", up, 40, 275), None);
    assert_eq!(send(1, 10, "document A", down, 0, 300), None);
    foreground.set(Some(2));
    assert_eq!(send(2, 10, "document B", up, 40, 375), None);
    assert_eq!(send(1, 10, "document A", down, 0, 400), None);
    assert_eq!(send(2, 10, "document B", release, 30, 465), None);
    assert_eq!(send(2, 10, "document B", up, 40, 475), None);
    foreground.set(None);
    assert_eq!(send(1, 10, "main", down, 0, 500), None);
    assert_eq!(send(2, 10, "popup", up, 40, 575), None);
    foreground.set(Some(2));
    assert_eq!(send(2, 10, "main", down, 0, 600), None);
    assert_eq!(send(1, 10, "popup", release, 30, 665), None);
    assert_eq!(
        send(1, 10, "popup", up, 40, 675),
        Some(SelectionTarget { window: 2, pid: 10 })
    );
    coordinator.shutdown().await;
}

#[tokio::test]
async fn all_selection_modes_reach_acquisition_with_mode_specific_feedback() {
    use SelectionInput::*;
    use SelectionTriggerMode::*;

    let fixture = Fixture::new(false);
    let service = &fixture.service;
    for mode in [
        SelectThenHotkey,
        SelectionHoverIcon,
        HoldModifierDrag,
        AutoOnSelect,
        DoubleCtrlC,
    ] {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut coordinator = Coordinator::new(tx, false);
        Change::Mode(mode).save(service).unwrap();
        coordinator.sync(service).unwrap();
        let events = RefCell::new(Vec::new());
        let mut sample = request(None).sample;
        sample.time = coordinator.origin;
        let mut send = |coordinator: &mut Coordinator, window, input, x| {
            sample.target.window = window;
            sample.input = input;
            sample.point = IntPoint::new(x, 0);
            sample.time += Duration::from_millis(20);
            coordinator
                .trigger(service, sample, request(None).app, || None, &|event| {
                    events.borrow_mut().push(event)
                })
                .unwrap();
        };
        match mode {
            SelectThenHotkey => send(&mut coordinator, 1, Hotkey, 0),
            DoubleCtrlC => {
                send(&mut coordinator, -2, Copy, 0);
                send(&mut coordinator, -3, Copy, 0);
                assert!(coordinator.queue.request.is_none());
                send(&mut coordinator, -3, Copy, 0);
            }
            _ => {
                send(&mut coordinator, 1, Down { held: true }, 0);
                send(&mut coordinator, 2, Up { held: true }, 40);
                assert!(coordinator.hover.is_none() && coordinator.queue.request.is_none());
                send(&mut coordinator, 2, Down { held: true }, 0);
                send(&mut coordinator, 2, Up { held: true }, 0);
                assert!(coordinator.hover.is_none() && coordinator.queue.request.is_none());
                send(&mut coordinator, 2, Down { held: true }, 0);
                send(&mut coordinator, 2, Up { held: true }, 40);
                if mode == SelectionHoverIcon {
                    assert!(coordinator.queue.request.is_none());
                    let id = coordinator.queue.generation;
                    assert!(
                        matches!(events.borrow().as_slice(), [Display::Hover(actual, _)] if *actual == id)
                    );
                    coordinator
                        .operation(Operation::Hover(id), service, &|_| {})
                        .unwrap();
                }
            }
        }
        let queued = coordinator.queue.request.as_ref().unwrap();
        assert_eq!(queued.direct, mode == DoubleCtrlC);
        // The fixture HWND has no owning process. Acquisition fails before any OS copy/read.
        let notify = matches!(mode, SelectThenHotkey | SelectionHoverIcon);
        assert!(matches!(
            finish(&mut coordinator, &mut rx, service).await.as_slice(),
            [Display::Failed(_, "selection-target", actual)] if *actual == notify
        ));
    }
}

#[cfg(windows)]
#[tokio::test]
async fn short_hold_drags_and_double_click_supersede_queued_work_in_either_release_order() {
    use SelectionInput::{Down, Modifier, Up};
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let (tx, _) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx, false);
    c.sync(service).unwrap();
    let mut sample = request(None).sample;
    sample.focus = Some(Default::default());
    c.focus_current = |sample, mode| {
        assert!(sample.focus.is_some());
        assert_eq!(mode, SelectionTriggerMode::HoldModifierDrag);
        true
    };
    let mut send = |c: &mut Coordinator, input, x| {
        sample.time += Duration::from_millis(2);
        sample.input = input;
        sample.point = IntPoint::new(x, 10);
        c.trigger(service, sample, request(None).app, || None, &|_| {
            panic!("early display")
        })
        .unwrap();
    };
    let down = Down { held: true };
    let release = Modifier {
        key: HoldModifier::Ctrl,
        pressed: false,
    };
    send(&mut c, down, 0);
    send(&mut c, Up { held: true }, 8);
    let first = c.queue.generation;
    send(&mut c, release, 8);
    assert_eq!(c.queue.generation, first);
    assert_eq!(c.queue.request.as_ref().unwrap().sample.point.x, 8);

    // A physical second press won the race with delivery of the first result.
    c.focus_current = |_, _| false;
    c.update(
        Update::Acquired(first, "obsolete".into()),
        service,
        &|event| {
            assert!(matches!(event, Display::WaitingForCtrl(id, None) if id == first));
        },
    )
    .unwrap();
    assert!(c.queue.request.is_none());
    c.focus_current = |_, _| true;
    send(&mut c, down, 12);
    send(&mut c, release, 19);
    send(&mut c, Up { held: false }, 20);
    let second = c.queue.generation;
    assert_ne!(first, second);
    assert_eq!(c.queue.request.as_ref().unwrap().sample.point.x, 20);
    let unexpected = |_| panic!("obsolete update reached the popup");
    c.update(
        Update::Acquired(first, "stale".into()),
        service,
        &unexpected,
    )
    .unwrap();
    c.update(
        Update::Acquired(second, "second".into()),
        service,
        &|event| {
            assert!(matches!(event, Display::Busy(id, _, _, _, _) if id == second));
        },
    )
    .unwrap();

    // The first click alone must not launch a request or destroy retry state.
    send(&mut c, down, 32);
    send(&mut c, Up { held: true }, 32);
    assert_eq!(c.queue.generation, second);
    send(&mut c, down, 33);
    send(&mut c, Up { held: true }, 33);
    let last = c.queue.generation;
    assert_ne!(second, last);
    c.operation(Operation::Dismiss(second), service, &unexpected)
        .unwrap();
    c.operation(Operation::Cancel(second), service, &unexpected)
        .unwrap();
    c.update(
        Update::Finished(second, Err(AppError::Message("selection-empty"))),
        service,
        &unexpected,
    )
    .unwrap();
    c.update(Update::Acquired(last, "word".into()), service, &|event| {
        assert!(matches!(event, Display::Busy(id, _, text, _, _) if id == last && text == "word"));
    })
    .unwrap();
    assert_eq!(c.popup_session, Some(last));
    assert_eq!(
        c.queue.request.as_ref().unwrap().text.as_deref(),
        Some("word")
    );
    c.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn next_press_cancels_queued_drag_before_a_second_release_or_modifier() {
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    for input in [
        SelectionInput::Down { held: false },
        SelectionInput::Down { held: true },
        SelectionInput::OtherButtonDown,
    ] {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut c = Coordinator::new(tx.clone(), false);
        c.settings = Some(SelectionSettings {
            mode: SelectionTriggerMode::HoldModifierDrag,
            ..Default::default()
        });
        let mut pending = request(None);
        pending.sample.input = SelectionInput::Up { held: true };
        let press = SelectionSample {
            input,
            time: Instant::now(),
            ..pending.sample
        };
        // On this current-thread runtime the first worker cannot start
        // until after the second press. No window or clipboard is involved.
        c.queue.submit(service.clone(), pending, tx);
        let stale = c.queue.generation;
        c.update(Update::Input(c.epoch, press), service, &|event| {
            assert!(matches!(event, Display::WaitingForCtrl(id, None) if id == stale));
        })
        .unwrap();
        assert!(c.queue.request.is_none());
        assert_ne!(c.queue.generation, stale);
        c.update(
            Update::Acquired(stale, "other field".into()),
            service,
            &|_| panic!("late text reached the popup"),
        )
        .unwrap();
        tokio::task::yield_now().await;
        assert!(rx.try_recv().is_err());

        let mut acquired = request(Some("original field"));
        acquired.sample.input = SelectionInput::Up { held: false };
        c.queue.request = Some(acquired);
        c.update(Update::Input(c.epoch, press), service, &|_| {
            panic!("a popup click cancelled an acquired translation")
        })
        .unwrap();
        assert_eq!(
            c.queue.request.as_ref().unwrap().text.as_deref(),
            Some("original field")
        );
        c.shutdown().await;
    }
}

#[cfg(windows)]
#[tokio::test]
async fn hold_drag_reports_empty_text_without_notifying_for_passive_selection() {
    let f = Fixture::new(false);
    for mode in [
        SelectionTriggerMode::HoldModifierDrag,
        SelectionTriggerMode::AutoOnSelect,
    ] {
        let (tx, _) = mpsc::unbounded_channel();
        let mut c = Coordinator::new(tx, false);
        Change::Mode(mode).save(&f.service).unwrap();
        c.sync(&f.service).unwrap();
        let mut req = request(None);
        req.sample.input = SelectionInput::Up { held: true };
        c.queue.request = Some(req);
        let events = RefCell::new(Vec::new());
        c.update(
            Update::Finished(
                c.queue.generation,
                Err(AppError::Message("selection-empty")),
            ),
            &f.service,
            &|event| events.borrow_mut().push(event),
        )
        .unwrap();
        let events = events.into_inner();
        if mode == SelectionTriggerMode::HoldModifierDrag {
            assert!(matches!(
                events.as_slice(),
                [Display::DragMiss(_, "selection-empty")]
            ));
        } else {
            assert!(matches!(
                events.as_slice(),
                [Display::Failed(_, "selection-empty", false)]
            ));
        }
    }
}

#[tokio::test]
async fn popup_model_choice_confirms_only_selection_and_retranslates_the_same_session() {
    let f = Fixture::new(true);
    let s = &f.service;
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    configure_mock(&f, &server);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(s).unwrap();
    c.queue.submit(s.clone(), request(Some("private text")), tx);
    let session = c.session_id();
    let events = finish(&mut c, &mut rx, s).await;
    assert!(matches!(
        events.last(),
        Some(Display::Failed(id, "selection-confirm", false)) if *id == session
    ));
    let operate = |c: &mut Coordinator, op| c.operation(op, s, &|_| {});
    assert!(!operate(&mut c, Operation::Retry(session, Some("de".into()), None)).unwrap());
    assert!(matches!(
        finish(&mut c, &mut rx, s).await.last(),
        Some(Display::Failed(_, "selection-confirm", false))
    ));
    assert!(
        !operate(
            &mut c,
            Operation::Retry(
                session.wrapping_sub(1),
                None,
                Some("openai-compatible".into())
            )
        )
        .unwrap()
    );
    assert!(
        operate(
            &mut c,
            Operation::Retry(session, None, Some("rapidocr-default".into()))
        )
        .is_err()
    );
    assert!(
        operate(
            &mut c,
            Operation::Retry(session, None, Some("deepl".into()))
        )
        .is_err()
    );
    assert!(s.current_network().is_none());
    assert!(s.settings.pool_for_translation(MODULE).is_err());

    // Only a persisted model choice asks the controller to publish a fresh snapshot.
    let old_input = SelectionSample {
        time: Instant::now(),
        input: SelectionInput::Hotkey,
        ..request(None).sample
    };
    c.gesture_target = Some(old_input.target);
    c.hover = Some(request(None));
    assert!(
        operate(
            &mut c,
            Operation::Retry(session, None, Some("openai-compatible".into()))
        )
        .unwrap()
    );
    assert!(c.origin > old_input.time && c.gesture_target.is_none() && c.hover.is_none());
    c.update(Update::Input(c.epoch, old_input), s, &|_| {
        panic!("stale input reached the new model")
    })
    .unwrap();
    assert_eq!(c.session_id(), session);
    let snapshot = s.snapshot().unwrap();
    assert!(!snapshot.unconfirmed_translation_modules.contains(&MODULE));
    assert!(
        snapshot
            .unconfirmed_translation_modules
            .contains(&ModuleId::Capture)
    );
    assert_eq!(
        snapshot.pool.bindings()[&MODULE]
            .translation_model_id
            .as_deref(),
        Some("openai-compatible")
    );
    let binding = crate::view_model::binding(&snapshot, Some(MODULE), true);
    assert!(!binding.unconfirmed);
    assert_eq!(
        binding.translation,
        crate::labels::model_name(snapshot.pool.asset("openai-compatible").unwrap(), true)
    );
    let reopened = open(&f.paths);
    assert_eq!(
        reopened
            .binding(MODULE)
            .unwrap()
            .translation_model_id
            .as_deref(),
        Some("openai-compatible")
    );
    assert!(reopened.settings.pool_for_translation(MODULE).is_ok());
    let (mut socket, body) = crate::tests::mock::accept_request_body(&server).await;
    assert!(body.contains("private text") && body.contains("to de."));
    reply(&mut socket, "translated").await;
    let events = finish(&mut c, &mut rx, s).await;
    assert!(matches!(
        events.as_slice(),
        [Display::Busy(busy_id, _, text, target, _), Display::Done(done_id, out)]
        if *busy_id == session && *done_id == session && text == "private text" && target == "de"
            && out.entry.translated_text == "translated" && out.entry.target_language == "de"
    ));
    c.shutdown().await;
}
#[test]
fn legacy_disabled_selection_stays_off_until_explicit_resume() {
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let legacy = SelectionSettings {
        enabled: false,
        is_paused: false,
        ..Default::default()
    };
    service.settings.save_selection(&legacy).unwrap();
    let mut coordinator = Coordinator::new(mpsc::unbounded_channel().0, false);
    assert!(!settings::listening(&legacy));
    for change in [Change::Modifier(HoldModifier::Alt), Change::Pause(true)] {
        change.save(service).unwrap();
        let saved = service.settings.selection().unwrap();
        assert!(!saved.enabled && !settings::listening(&saved));
        assert_eq!(
            coordinator.sync(service).unwrap(),
            Status::Notice("selection-paused")
        );
    }
    Change::Pause(false).save(service).unwrap();
    let saved = open(&fixture.paths).settings.selection().unwrap();
    assert!(saved.enabled && !saved.is_paused && settings::listening(&saved));
    assert_eq!(saved.hold_modifier, HoldModifier::Alt);
    assert_eq!(
        coordinator.sync(service).unwrap(),
        Status::Notice("selection-both")
    );
}

#[tokio::test]
async fn selection_labs_pause_recording_and_settings_roundtrip() {
    let f = Fixture::new(false);
    let s = &f.service;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx, cfg!(windows));
    let key = "Ctrl+Alt+Shift+F18";
    let change = |c: &mut Coordinator, v| c.operation(Operation::Change(v), s, &|_| {}).unwrap();
    let mut capture = GlobalHotkeyHost::default();
    let capture_key = "Ctrl+Alt+Shift+F19";
    if cfg!(windows) {
        capture.register(1, capture_key, Arc::new(|_| {})).unwrap();
    }
    change(&mut c, Change::Modifier(HoldModifier::Alt));
    change(&mut c, Change::Hotkey(key.into()));
    change(&mut c, Change::Add("WeChat.exe".into()));
    change(&mut c, Change::Add("dummy".into()));
    change(&mut c, Change::Remove("dummy".into()));
    if cfg!(windows) {
        assert!(c.hook.is_keyboard_hook_installed() && c.hook.is_mouse_hook_installed());
    }
    change(&mut c, Change::Pause(true));
    assert!(!c.hook.is_keyboard_hook_installed() && !c.hook.is_mouse_hook_installed());
    let saved = open(&f.paths).settings.selection().unwrap();
    assert!(saved.is_paused);
    assert_eq!(saved.hold_modifier, HoldModifier::Alt);
    assert_eq!(saved.hotkey, key);
    assert_eq!(saved.blacklisted_processes, ["wechat"]);
    change(&mut c, Change::Pause(false));
    if cfg!(windows) {
        assert!(c.hook.is_mouse_hook_installed());
    }
    change(&mut c, Change::Mode(SelectionTriggerMode::SelectThenHotkey));
    assert_eq!(
        open(&f.paths).settings.selection().unwrap().mode,
        SelectionTriggerMode::SelectThenHotkey
    );
    let claimed = |key: &str| {
        GlobalHotkeyHost::default()
            .register(12, key, Arc::new(|_| {}))
            .is_err()
    };
    for recording in [true, false] {
        c.operation(Operation::Recording(recording), s, &|_| {})
            .unwrap();
        assert_eq!(c.settings.is_some(), !recording);
        if cfg!(windows) {
            if recording {
                change(&mut c, Change::Hotkey(capture_key.into()));
                assert_eq!(s.settings.selection().unwrap().hotkey, key);
            }
            assert_eq!(claimed(key), !recording);
            assert!(claimed(capture_key));
        }
    }
    if cfg!(windows) {
        Change::Hotkey(capture_key.into()).save(s).unwrap();
        assert_eq!(
            c.sync(s).unwrap(),
            Status::HotkeyConflict {
                shortcut: capture_key.into(),
                retained: false,
            }
        );
        change(&mut c, Change::Hotkey(key.into()));
    }
    for enabled in [false, true] {
        s.set_lab(MODULE, enabled).unwrap();
        c.sync(s).unwrap();
        assert_eq!(c.settings.is_some(), enabled);
        if cfg!(windows) {
            assert_eq!(claimed(key), enabled);
            assert!(claimed(capture_key));
        }
    }
    change(&mut c, Change::Pause(true));
    if cfg!(windows) {
        assert!(!claimed(key));
        assert!(claimed(capture_key));
    }
    change(&mut c, Change::Pause(false));
    if cfg!(windows) {
        assert!(claimed(key));
    }
    change(&mut c, Change::Mode(SelectionTriggerMode::HoldModifierDrag));
    s.set_lab(MODULE, false).unwrap();
    c.sync(s).unwrap();
    assert!(!c.hook.is_keyboard_hook_installed() && !c.hook.is_mouse_hook_installed());
    c.shutdown().await;
}

mod soak;

#[cfg(windows)]
#[tokio::test]
async fn blocked_or_unchanged_copy_retires_the_hint_and_rejects_late_popup_updates() {
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    let (tx, _) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx, false);
    c.sync(service).unwrap();
    let mut req = request(None);
    req.sample.input = SelectionInput::Up { held: true };
    c.queue.request = Some(req);
    let id = c.queue.generation;
    let events = RefCell::new(Vec::new());
    for update in [
        Update::WaitingForCtrl(id, true),
        Update::Finished(id, Err(AppError::Message("selection-copy-missed"))),
        Update::WaitingForCtrl(id, true),
        Update::Acquired(id, "stale".into()),
        Update::Finished(id, Err(AppError::Message("selection-empty"))),
    ] {
        c.update(update, service, &|event| events.borrow_mut().push(event))
            .unwrap();
    }
    assert!(matches!(events.borrow().as_slice(), [
        Display::WaitingForCtrl(start, Some(_)), Display::WaitingForCtrl(end, None)
    ] if *start == id && *end == id));
    assert!(c.queue.request.is_none());
    assert_ne!(c.queue.generation, id);
    c.operation(Operation::Retry(id, None, None), service, &|_| {
        panic!("stale retry")
    })
    .unwrap();
    assert!(c.queue.request.is_none());
}

#[cfg(windows)]
#[tokio::test]
async fn failed_replacement_closes_the_previous_busy_popup_including_when_pinned() {
    let f = Fixture::new(false);
    let (tx, _) = mpsc::unbounded_channel();
    let mut c = Coordinator::new(tx.clone(), false);
    c.sync(&f.service).unwrap();
    let old = c.queue.generation;
    c.queue.request = Some(request(None));
    c.update(
        Update::Acquired(old, "first".into()),
        &f.service,
        &|event| assert!(matches!(event, Display::Busy(id, ..) if id == old)),
    )
    .unwrap();
    c.queue.submit(f.service.clone(), request(None), tx);
    let replacement = c.queue.generation;
    assert_ne!(old, replacement);
    let events = RefCell::new(Vec::new());
    c.update(
        Update::Finished(replacement, Err(AppError::Message("selection-copy-missed"))),
        &f.service,
        &|event| events.borrow_mut().push(event),
    )
    .unwrap();
    assert!(matches!(
        events.borrow().as_slice(),
        [Display::Close, Display::WaitingForCtrl(_, None)]
    ));
    assert!(c.queue.request.is_none() && c.popup_session.is_none());
    c.update(
        Update::Acquired(old, "obsolete".into()),
        &f.service,
        &|_| panic!("obsolete popup"),
    )
    .unwrap();
    c.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn copy_miss_notifies_only_explicit_modes_and_retires_every_session() {
    use SelectionTriggerMode::*;
    let f = Fixture::new(false);
    for mode in [
        AutoOnSelect,
        HoldModifierDrag,
        SelectThenHotkey,
        SelectionHoverIcon,
    ] {
        let (tx, _) = mpsc::unbounded_channel();
        let mut c = Coordinator::new(tx, false);
        Change::Mode(mode).save(&f.service).unwrap();
        c.sync(&f.service).unwrap();
        let mut req = request(None);
        req.sample.input = match mode {
            SelectThenHotkey => SelectionInput::Hotkey,
            _ => SelectionInput::Up {
                held: mode == HoldModifierDrag,
            },
        };
        c.queue.request = Some(req);
        let id = c.queue.generation;
        let session = c.session_id();
        let events = RefCell::new(Vec::new());
        c.update(
            Update::Finished(id, Err(AppError::Message("selection-copy-missed"))),
            &f.service,
            &|event| events.borrow_mut().push(event),
        )
        .unwrap();
        let events = events.into_inner();
        assert!(
            matches!(events.first(), Some(Display::WaitingForCtrl(active, None)) if *active == id)
        );
        if matches!(mode, SelectThenHotkey | SelectionHoverIcon) {
            assert!(
                matches!(&events[1..], [Display::Failed(active, "selection-clipboard", true)] if *active == session)
            );
        } else {
            assert_eq!(events.len(), 1);
        }
        assert!(c.queue.request.is_none() && c.popup_session.is_none());
        assert_ne!(c.queue.generation, id);
        c.update(Update::Acquired(id, "late".into()), &f.service, &|_| {
            panic!("stale popup")
        })
        .unwrap();
    }
}

#[cfg(windows)]
#[tokio::test(flavor = "current_thread")]
async fn physical_repress_beats_every_pending_update_in_both_release_orders() {
    use SelectionInput::{Down, Modifier, Up};
    let fixture = Fixture::new(false);
    let service = &fixture.service;
    for mouse_first in [true, false] {
        for kind in 0..3 {
            let (tx, _rx) = mpsc::unbounded_channel();
            let mut c = Coordinator::new(tx, false);
            c.sync(service).unwrap();
            let mut sample = request(None).sample;
            sample.focus = Some(Default::default());
            let release = Modifier {
                key: HoldModifier::Ctrl,
                pressed: false,
            };
            let up = Up { held: mouse_first };
            let mut gesture = |c: &mut Coordinator| {
                let order = if mouse_first {
                    [up, release]
                } else {
                    [release, up]
                };
                for (input, x) in [(Down { held: true }, 0), (order[0], 8), (order[1], 8)] {
                    sample.time += Duration::from_millis(2);
                    sample.input = input;
                    sample.point = IntPoint::new(x, 10);
                    c.trigger(service, sample, request(None).app, || None, &|_| {
                        panic!("early display")
                    })
                    .unwrap();
                }
                assert!(c.queue.request.as_ref().unwrap().sample.focus.is_some());
                c.queue.generation
            };
            let old = gesture(&mut c);
            c.focus_current = |s, mode| {
                assert!(s.focus.is_some());
                assert_eq!(mode, SelectionTriggerMode::HoldModifierDrag);
                true
            };
            let events = RefCell::new(Vec::new());
            let emit = |e| events.borrow_mut().push(e);
            c.update(Update::WaitingForCtrl(old, true), service, &emit)
                .unwrap();
            assert!(
                matches!(events.take().as_slice(),[Display::WaitingForCtrl(id,Some(_))] if *id==old)
            );
            c.focus_current = |s, mode| {
                assert!(s.focus.is_some());
                assert_eq!(mode, SelectionTriggerMode::HoldModifierDrag);
                false
            };
            let late = match kind {
                0 => Update::Acquired(old, "stale".into()),
                1 => Update::Finished(old, Err(AppError::Message("selection-empty"))),
                _ => Update::WaitingForCtrl(old, true),
            };
            c.update(late, service, &emit).unwrap();
            assert!(
                matches!(events.take().as_slice(),[Display::WaitingForCtrl(id,None)] if *id==old)
            );
            assert!(c.queue.request.is_none());
            let new = gesture(&mut c);
            assert_ne!(new, old);
            c.focus_current = |_, _| true;
            c.update(Update::Acquired(new, "new".into()), service, &emit)
                .unwrap();
            assert!(
                matches!(events.take().as_slice(), [Display::Busy(id,_,text,_,_)] if *id==new && text=="new")
            );
            c.shutdown().await;
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn read_timeout_notifies_once_while_cleanup_keeps_the_worker_alive() {
    let (tx, mut updates) = mpsc::unbounded_channel();
    let (start, deadline) = tokio::sync::oneshot::channel();
    let (unlock, cleanup) = tokio::sync::oneshot::channel();
    let token = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(async move {
        cleanup.await.unwrap();
        Err(AppError::Message("selection-copy-missed"))
    });
    start.send(Instant::now()).unwrap();
    let wait = queue::await_acquisition(worker, deadline, &token, &tx, 19, Default::default());
    tokio::pin!(wait);
    tokio::select! {
        _ = &mut wait => panic!("lost the cleanup worker"),
        event = updates.recv() => assert!(matches!(event, Some(Update::Finished(19, Err(AppError::Message("selection-copy-missed")))))),
        _ = tokio::time::sleep(Duration::from_secs(2)) => panic!("UI was held up by cleanup"),
    }
    assert!(token.is_cancelled());
    unlock.send(()).unwrap();
    assert!(wait.await.unwrap().is_err());
    assert!(updates.try_recv().is_err());
}
