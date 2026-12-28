use super::*;

#[test]
fn archive_flushes_rotates_recovers_and_detaches_the_panic_hook() {
    // Run the real process singleton in isolation from other platform tests.
    const CHILD: &str = "BABELSNAP_ARCHIVE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "diagnostics::archive::tests::archive_flushes_rotates_recovers_and_detaches_the_panic_hook"])
                .env(CHILD, "1").env_remove("BABELSNAP_DIAG_LOG").env_remove("BABELSNAP_SELECTION_LOG")
                .status().unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _session = start(root).unwrap();
    let sink = SINK.get().unwrap();
    assert!(!enabled() && !sink.directory().exists());
    std::panic::set_hook(Box::new(|_| {}));
    set_developer(root, true).unwrap();
    assert!(archive().unwrap().logs.contains("stage=Diagnostics"));
    assert!(is_log_file(&sink.path));
    assert!(is_log_file(
        &sink.directory().join("../logs/DIAGNOSTICS.LOG.2")
    ));
    assert!(!is_log_file(&root.join("diagnostics.log")));
    assert!(!is_log_file(&sink.directory().join("report.txt")));
    fs::remove_file(&sink.path).unwrap();
    fs::create_dir(&sink.path).unwrap();
    let unreadable = archive().unwrap();
    assert_eq!(unreadable.unreadable, 1);
    assert_eq!(unreadable.recovered, 1);
    assert_eq!(unreadable.logs.matches("stage=Diagnostics").count(), 1);
    fs::remove_dir(&sink.path).unwrap();
    clear().unwrap();
    // A pending send from another thread must not cost a concurrent failure record.
    let concurrent = sink.worker.read().unwrap();
    std::thread::spawn(|| Trace::start().outcome(Stage::HistoryWrite, ErrorCode::Storage))
        .join()
        .unwrap();
    drop(concurrent);
    let snapshot = archive().unwrap();
    assert_eq!(snapshot.dropped, 0);
    assert!(snapshot.errors.contains("stage=HistoryWrite"));
    let trace = Trace::start();
    trace.report(
        Stage::NativeOcr,
        ErrorCode::Failed,
        Detail::Hresult(0x80070005u32 as i32),
    );
    let _ = std::panic::catch_unwind(|| panic!("private-clipboard-and-path"));
    let errors = archive().unwrap().errors;
    assert!(errors.contains("stage=Panic") && errors.contains("component=Platform"));
    assert!(errors.contains("hresult=0x80070005"));
    assert!(!errors.contains("private-") && !errors.contains(".rs"));

    for n in 1..=BACKUPS + 1 {
        let mut file = fs::File::create(&sink.path).unwrap();
        writeln!(
            file,
            "capture unix_ms=1 stage=enumerate_windows count={n} elapsed_ms=0"
        )
        .unwrap();
        file.set_len(MAX_BYTES).unwrap();
        drop(file);
        trace.step(Stage::HistoryWrite);
        let snapshot = archive().unwrap();
        assert!(snapshot.logs.contains("stage=HistoryWrite"));
        assert!(snapshot.logs.contains(&format!("count={n} ")));
        assert!(snapshot.errors.contains("stage=Panic"));
    }
    let snapshot = archive().unwrap();
    assert_eq!(snapshot.skipped, BACKUPS);
    assert!(!snapshot.logs.contains("count=1 "));
    assert!(snapshot.logs.contains("count=2 "));
    assert_eq!(fs::read_dir(sink.directory()).unwrap().count(), BACKUPS + 1);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        OpenOptions::new()
            .write(true)
            .open(&sink.path)
            .unwrap()
            .set_len(MAX_BYTES)
            .unwrap();
        let _viewer = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&sink.path)
            .unwrap();
        for _ in 0..=BACKUPS {
            assert!(append(sink, "attempt\n").is_err());
        }
        for n in 1..=BACKUPS {
            assert!(
                fs::read_to_string(segment(sink, n))
                    .unwrap()
                    .contains(&format!("count={} ", BACKUPS + 2 - n))
            );
        }
    }
    clear().unwrap();
    assert_eq!(fs::read_dir(sink.directory()).unwrap().count(), 1);
    assert!(archive().unwrap().errors.is_empty());
    fs::remove_file(&sink.path).unwrap();
    fs::remove_dir(sink.directory()).unwrap();
    fs::File::create(sink.directory()).unwrap();
    trace.report(Stage::ModelExit, ErrorCode::Exited, Detail::Exit(Some(47)));
    for _ in 0..MAX_LINES + 2 {
        trace.step(Stage::WindowReady);
    }
    let failed = archive().unwrap();
    assert_eq!(failed.unsaved, MAX_LINES + 3);
    assert!(failed.logs.contains("exit=47"));
    assert!(!recent().contains("exit=47"));
    fs::remove_file(sink.directory()).unwrap();
    trace.outcome(Stage::ExportLogs, ErrorCode::Ok);
    let recovered = archive().unwrap();
    assert!(recovered.logs.contains("exit=47") && recovered.logs.contains("stage=ExportLogs"));
    assert!(recovered.write_error.is_some());
    clear().unwrap();
    trace.step(Stage::Shutdown);
    set_developer(root, false).unwrap();
    let bytes = fs::read_to_string(&sink.path).unwrap();
    assert!(bytes.contains("stage=Shutdown"));
    assert!(!bytes.contains("exit=47"));
    let _ = std::panic::catch_unwind(|| panic!("disabled"));
    record(|| panic!("disabled event evaluated"));
    trace.step(Stage::WindowReady);
    assert_eq!(fs::read_to_string(&sink.path).unwrap(), bytes);
    assert!(sink.worker.read().unwrap().is_none());
}

#[test]
fn selection_disk_fields_accept_legacy_and_traced_lines_only() {
    let line = "selection unix_ms=1 stage=uia_selection elapsed_ms=2 outcome=found";
    assert!(valid(&format!("{line}\n")));
    assert!(valid(&format!("{line} id=4\n")));
    for field in [
        "id=private",
        "id>4",
        "id=0",
        "id=+4",
        "id=18446744073709551616",
        "id=4 id=5",
        "dpi=144",
        "count=1",
        "stage=WindowReady",
        "device=private",
    ] {
        assert!(!valid(&format!("{line} {field}\n")), "{field}");
    }
}

#[test]
fn disk_input_has_only_fixed_labels_and_bounded_numeric_fields() {
    for field in [
        "engine=unknown?token=private",
        "stage=private",
        "outcome=private",
        "url=https://private",
        "stage=WindowReady\ncredentials=private",
        "hresult=private",
        "id=C:\\Users\\private",
        "component=private",
    ] {
        assert!(!valid(&format!(
            "diagnostic unix_ms=4 stage=WindowReady {field}\n"
        )));
    }
    let mut history = History::default();
    for _ in 0..UNSAVED + 2 {
        history.missed("event", &io::Error::other("private"));
    }
    assert_eq!(history.unsaved.len(), UNSAVED);
    assert_eq!(history.evicted, 2);
}
