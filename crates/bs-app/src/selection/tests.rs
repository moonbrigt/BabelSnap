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

fn request(text: Option<&str>) -> Request {
    Request {
        sample: SelectionSample {
            target: SelectionTarget { window: 0, pid: 0 },
            input: SelectionInput::Hotkey,
            point: IntPoint::default(),
            time: Instant::now(),
            clipboard_sequence: 0,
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
    let mut denied = accept_request(&server, "provider error").await;
    use tokio::io::AsyncWriteExt;
    denied.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 15\r\nConnection: close\r\n\r\nprivate fixture").await.unwrap();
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
        matches!(events.as_slice(),[Display::Busy(_,_,text,_),Display::Done(_,out)] if text=="new selection" && out.entry.translated_text=="latest")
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
        .save_text_markdown(out.entry.clone(), out.history_id.as_deref())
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
                },
                ForegroundAppInfo {
                    pid,
                    process_name: "fixture-editor".into(),
                    window_title: title.into(),
                    ..Default::default()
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
    assert_eq!(send(1, 10, "main", down, 0, 300), None);
    assert_eq!(send(2, 10, "popup", release, 30, 365), None);
    assert_eq!(
        send(2, 10, "popup", up, 40, 375),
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
                .trigger(service, sample, request(None).app, &|event| {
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
    assert!(
        operate(
            &mut c,
            Operation::Retry(session, None, Some("openai-compatible".into()))
        )
        .unwrap()
    );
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
        [Display::Busy(busy_id, _, text, target), Display::Done(done_id, out)]
        if *busy_id == session && *done_id == session && text == "private text" && target == "de"
            && out.entry.translated_text == "translated" && out.entry.target_language == "de"
    ));
    c.shutdown().await;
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
