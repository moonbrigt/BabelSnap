use super::*;
use crate::history_work::Work;

#[tokio::test]
async fn slow_history_does_not_block_delivery_or_let_export_and_clear_overtake_it() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &server);
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    let (resume, pause) = std::sync::mpsc::channel();
    fixture
        .service
        .history_queue()
        .submit(Work::Pause(pause))
        .unwrap();
    bus.send(Command::Translate(1, request("Open file")))
        .unwrap();
    reply(&mut accept_request(&server, "Open file").await, "打开文件").await;
    let Event::Translation(_, Ok(outcome)) =
        next(&mut events, |e| matches!(e, Event::Translation(1, _))).await
    else {
        panic!()
    };
    assert_eq!(outcome.entry.translated_text, "打开文件");
    let id = outcome.history_id.clone().unwrap();
    assert!(!fixture.paths.history_db.exists());
    bus.send(Command::SaveText(outcome)).unwrap();
    let other = fixture.paths.data_root.join("next-export");
    fs::create_dir(&other).unwrap();
    bus.send(Command::General(GeneralChange::ResultsDirectory(
        other.clone(),
    )))
    .unwrap();
    next(
        &mut events,
        |e| matches!(e, Event::Snapshot(s) if s.general.results_directory == other),
    )
    .await;
    bus.send(Command::History(2, HistoryQuery::default()))
        .unwrap();
    bus.send(Command::ClearHistory).unwrap();
    resume.send(()).unwrap();
    let Event::Exported(path) = next(&mut events, |e| matches!(e, Event::Exported(_))).await else {
        panic!()
    };
    assert_eq!(path.parent(), Some(fixture.paths.results_dir.as_path()));
    assert!(fs::read_to_string(&path).unwrap().contains("打开文件"));
    let Event::History(_, Ok(entries)) =
        next(&mut events, |e| matches!(e, Event::History(2, _))).await
    else {
        panic!()
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, id);
    assert_eq!(entries[0].content.result_file_path.as_ref(), Some(&path));
    next(&mut events, |e| {
        matches!(e, Event::Notice("history-cleared"))
    })
    .await;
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
async fn failed_write_preserves_text_and_next_success_is_recorded_once() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &server);
    fs::create_dir_all(&fixture.paths.history_db).unwrap();
    let (bus, mut events, controller) = fixture.start();
    for ticket in 1..=2 {
        bus.send(Command::Translate(ticket, request("Close window")))
            .unwrap();
        reply(
            &mut accept_request(&server, "Close window").await,
            "关闭窗口",
        )
        .await;
        let Event::Translation(_, Ok(outcome)) = next(
            &mut events,
            |e| matches!(e, Event::Translation(t,_) if *t==ticket),
        )
        .await
        else {
            panic!()
        };
        assert_eq!(outcome.entry.translated_text, "关闭窗口");
        if ticket == 1 {
            next(&mut events, |e| {
                matches!(e, Event::Error(AppError::Message("history-write")))
            })
            .await;
            bus.send(Command::SaveText(outcome)).unwrap();
            let Event::Error(AppError::ExportHistoryLink(path, _)) =
                next(&mut events, |e| matches!(e, Event::Error(_))).await
            else {
                panic!()
            };
            assert!(fs::read_to_string(path).unwrap().contains("关闭窗口"));
            fs::remove_dir(&fixture.paths.history_db).unwrap();
        }
    }
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    assert_eq!(
        fixture
            .service
            .search_history(&HistoryQuery::default())
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn queued_writes_and_search_use_the_policy_at_submission() {
    let fixture = Fixture::new(false);
    let entry = NewHistoryEntry {
        source_kind: HistorySourceKind::IoText,
        source_app: None,
        source_language: "en".into(),
        target_language: "zh-Hans".into(),
        source_text: "before policy change".into(),
        translated_text: "更改前".into(),
        translation_model: "fixture".into(),
        ocr_engine_name: None,
        latency_ms: 1,
        result_file_path: None,
    };
    let store = SqliteHistoryStore::new(&fixture.paths);
    store.initialize().unwrap();
    store
        .record(&entry, HistoryRetention::Forever, now_ms() - 200_000_000)
        .unwrap();
    let service = &fixture.service;
    service
        .update_general(GeneralChange::Retention(HistoryRetention::Forever))
        .await
        .unwrap();
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    let (resume, pause) = std::sync::mpsc::channel();
    service.history_queue().submit(Work::Pause(pause)).unwrap();
    let bs_docs::HistoryWrite::Pending(receipt) =
        service.document_history(entry.clone(), HistoryRetention::Forever)
    else {
        panic!("expected a queued document")
    };
    bus.send(Command::History(23, HistoryQuery::default()))
        .unwrap();
    for retention in [HistoryRetention::Hours24, HistoryRetention::Off] {
        bus.send(Command::General(GeneralChange::Retention(retention)))
            .unwrap();
        next(
            &mut events,
            |event| matches!(event, Event::Snapshot(s) if s.general.history_retention == retention),
        )
        .await;
    }
    assert!(
        service
            .enqueue_history_traced(entry, Default::default())
            .is_none()
    );
    resume.send(()).unwrap();
    assert!(receipt.await.unwrap());
    let Event::History(23, Ok(earlier)) =
        next(&mut events, |event| matches!(event, Event::History(23, _))).await
    else {
        panic!("expected a history result");
    };
    assert_eq!(earlier.len(), 2);
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    assert_eq!(store.search(&HistoryQuery::default()).unwrap().len(), 1);
}

#[tokio::test]
async fn changing_retention_queues_cleanup_and_shutdown_drains_it() {
    let fixture = Fixture::new(false);
    let (bus, mut events, controller) = fixture.start();
    next(&mut events, |e| matches!(e, Event::Snapshot(_))).await;
    let (resume, pause) = std::sync::mpsc::channel();
    fixture
        .service
        .history_queue()
        .submit(Work::Pause(pause))
        .unwrap();
    bus.send(Command::General(GeneralChange::Retention(
        HistoryRetention::Days7,
    )))
    .unwrap();
    next(&mut events, |e| {
        matches!(e, Event::Snapshot(s) if s.general.history_retention == HistoryRetention::Days7)
    }).await;
    assert!(!fixture.paths.history_db.exists());
    bus.send(Command::Stop).unwrap();
    resume.send(()).unwrap();
    controller.await.unwrap();
    assert!(fixture.paths.history_db.is_file());
}

#[tokio::test]
async fn retention_off_never_opens_a_database_even_for_export() {
    let fixture = Fixture::new(false);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &server);
    let (bus, mut events, controller) = fixture.start();
    bus.send(Command::General(GeneralChange::Retention(
        HistoryRetention::Off,
    )))
    .unwrap();
    next(
        &mut events,
        |e| matches!(e, Event::Snapshot(s) if s.general.history_retention == HistoryRetention::Off),
    )
    .await;
    assert!(!fixture.paths.history_db.exists());
    bus.send(Command::Translate(1, request("Copy"))).unwrap();
    reply(&mut accept_request(&server, "Copy").await, "复制").await;
    let Event::Translation(_, Ok(outcome)) =
        next(&mut events, |e| matches!(e, Event::Translation(1, _))).await
    else {
        panic!()
    };
    assert!(outcome.history_id.is_none());
    bus.send(Command::SaveText(outcome)).unwrap();
    next(&mut events, |e| matches!(e, Event::Exported(_))).await;
    bus.send(Command::Stop).unwrap();
    controller.await.unwrap();
    assert!(!fixture.paths.history_db.exists());
}
