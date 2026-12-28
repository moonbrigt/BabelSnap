use std::{cell::Cell, path::PathBuf, rc::Rc};

use bs_core::{APP_NAME, APP_VERSION, LabsCatalog, ModuleId};
use bs_platform::diagnostics::{self, Detail, ErrorCode, Stage, Trace};
use slint::Model;

use crate::{
    DiagnosticRow, MainWindow,
    commands::Command,
    controller::AppSnapshot,
    ui_bridge::{Bridge, english, show_notice},
    view_model::tr,
};

impl Bridge {
    pub(crate) fn bind_developer(
        self: &Rc<Self>,
        window: &MainWindow,
        log_path: PathBuf,
        copy: impl Fn(&Self, &MainWindow, &str) -> bool + 'static,
    ) {
        self.bind_export(window, choose_destination);
        window.set_diagnostic_path(log_path.to_string_lossy().as_ref().into());
        let revision = Rc::new(Cell::new(u64::MAX));
        let polling = revision.clone();
        window.on_poll_diagnostics(self.listen0(move |_, ui| {
            refresh_logs(ui, &polling);
        }));
        let refresh = revision.clone();
        window.on_refresh_diagnostics(self.listen0(move |_, ui| {
            ui.set_diagnostic_rss(crate::rss_label());
            refresh_logs(ui, &refresh);
        }));
        window.on_copy_diagnostics(self.listen0(move |bridge, ui| {
            let rss = crate::rss_label();
            let summary = summary(
                ui.get_is_isolated(),
                &rss,
                ui.get_diagnostic_rows().iter(),
                &diagnostics::recent(),
            );
            copy(bridge, ui, &summary)
        }));
        window.on_open_diagnostics(self.listen0(move |bridge, ui| {
            if let Some(directory) = log_path.parent() {
                if std::fs::create_dir_all(directory).is_ok() {
                    bridge.send(ui, Command::OpenPath(directory.to_path_buf()));
                } else {
                    show_notice(ui, "open-path", true);
                }
            }
        }));
        window.on_clear_diagnostics(self.listen0(move |_, ui| {
            if diagnostics::clear().is_ok() {
                refresh_logs(ui, &revision);
            } else {
                show_notice(ui, "diagnostics-clear", true);
            }
        }));
    }

    pub(crate) fn bind_export(
        self: &Rc<Self>,
        window: &MainWindow,
        picker: impl Fn(&std::path::Path, bool) -> Result<Option<PathBuf>, u32> + 'static,
    ) {
        window.on_export_diagnostics(self.listen0(move |bridge, ui| {
            if ui.get_exporting_diagnostics() || !diagnostics::enabled() {
                return;
            }
            let Some(directory) = bridge
                .state
                .lock()
                .expect("UI state poisoned")
                .snapshot
                .as_ref()
                .filter(|s| s.labs.is_enabled(ModuleId::Developer))
                .map(|s| s.general.results_directory.clone())
            else {
                show_notice(ui, "diagnostics-unavailable", true);
                return;
            };
            // The native modal loop may dispatch UI events. Hold no state lock across it.
            let trace = Trace::start();
            let destination = match picker(&directory, english(ui)) {
                Ok(Some(path)) => path,
                Ok(None) => {
                    trace.outcome(Stage::ExportLogs, ErrorCode::Cancelled);
                    show_notice(ui, "diagnostics-cancelled", false);
                    return;
                }
                Err(code) => {
                    trace.report(
                        Stage::SaveDialog,
                        ErrorCode::Failed,
                        Detail::Os(code as i32),
                    );
                    show_notice(ui, "diagnostics-dialog", true);
                    return;
                }
            };
            let displays = diagnostics::display_summary();
            let header = {
                let state = bridge.state.lock().expect("UI state poisoned");
                let Some(snapshot) = state
                    .snapshot
                    .as_deref()
                    .filter(|s| s.labs.is_enabled(ModuleId::Developer))
                else {
                    show_notice(ui, "diagnostics-unavailable", true);
                    return;
                };
                report_header(
                    ui,
                    snapshot,
                    state.runtime_model.is_some(),
                    state.rapid_model.is_some(),
                    &displays,
                )
            };
            ui.set_exporting_diagnostics(true);
            if bridge
                .sender
                .send(Command::ExportDiagnostics(Export {
                    header,
                    destination,
                    trace,
                }))
                .is_err()
            {
                ui.set_exporting_diagnostics(false);
                show_notice(ui, "diagnostics-export-failed", true);
            }
        }));
    }
}

#[cfg(windows)]
pub(crate) fn choose_destination(
    directory: &std::path::Path,
    english: bool,
) -> Result<Option<PathBuf>, u32> {
    let owner = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow() };
    let name = format!("BabelSnap-diagnostics-{}.txt", crate::controller::now_ms());
    crate::save_dialog::choose(
        owner,
        directory,
        &name,
        tr(english, "文本文件\0*.txt\0", "Text files\0*.txt\0"),
        "txt",
    )
}

#[cfg(not(windows))]
fn choose_destination(directory: &std::path::Path, _: bool) -> Result<Option<PathBuf>, u32> {
    Ok(Some(directory.to_owned()))
}

fn report_header(
    ui: &MainWindow,
    snapshot: &AppSnapshot,
    llama: bool,
    rapid: bool,
    displays: &str,
) -> String {
    use std::fmt::Write;
    let mut header = environment(ui.get_is_isolated(), &crate::rss_label());
    let settings = &snapshot.general;
    let generated =
        chrono::DateTime::from_timestamp_millis(crate::controller::now_ms()).unwrap_or_default();
    let _ = writeln!(
        header,
        "Generated UTC: {generated}\nBuild: {}\nUI: {}\nLogical CPUs: {}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        if english(ui) { "en" } else { "zh" },
        std::thread::available_parallelism().map_or(0, usize::from)
    );
    let _ = writeln!(
        header,
        "llama-server loaded={llama} idle_secs={}\nRapidOCR loaded={rapid} idle_secs={}\nDownload active={}",
        settings.local_model_idle_unload_secs,
        settings.rapidocr_idle_unload_secs,
        !ui.get_downloading_model().is_empty()
    );
    let _ = writeln!(
        header,
        "Shortcuts: capture={} silent_ocr={} selection={} selection_error={}",
        ui.get_capture_registered(),
        ui.get_silent_ocr_registered(),
        ui.get_selection_registered(),
        ui.get_selection_registration_error()
    );
    header.push('\n');
    header.push_str(displays);
    header.push_str("\nFeatures and bindings\n");
    for feature in LabsCatalog::all() {
        let id = feature.id;
        let _ = write!(
            header,
            "{} enabled={}",
            diagnostics::module_key(id),
            snapshot.labs.is_enabled(id)
        );
        if snapshot.unconfirmed_translation_modules.contains(&id) {
            header.push_str(" confirmation_required=true");
        } else if id == ModuleId::Capture
            && snapshot.pool.bindings()[&id].capture_mode == bs_core::CaptureTranslationMode::Vision
        {
            if let Some(model) = snapshot.pool.capture_vision_model() {
                let _ = write!(
                    header,
                    " vision={} ready={}",
                    diagnostics::model_key(model),
                    snapshot.model_ready(model)
                );
            } else {
                header.push_str(" vision=unassigned");
            }
        } else if let Some(model) = snapshot.pool.resolve_module_translation(id) {
            let _ = write!(
                header,
                " translation={} ready={}",
                diagnostics::model_key(model.asset),
                snapshot.model_ready(model.asset)
            );
        }
        if let Some(ocr) = snapshot.ocr_engine(id) {
            let _ = write!(
                header,
                " ocr={} ocr_ready={} fallback={}",
                diagnostics::model_key(ocr.binding.asset),
                snapshot.model_ready(ocr.binding.asset),
                ocr.fallback.is_some()
            );
        }
        header.push('\n');
    }
    header
}

pub(crate) struct Export {
    header: String,
    destination: PathBuf,
    trace: Trace,
}

impl Export {
    pub(crate) fn save(self) -> Result<PathBuf, ()> {
        use std::fmt::Write;
        #[cfg(windows)]
        if diagnostics::is_log_file(&self.destination) {
            self.trace.outcome(Stage::ExportLogs, ErrorCode::Conflict);
            return Err(());
        }
        self.trace.outcome(Stage::ExportLogs, ErrorCode::Started);
        let archive =
            diagnostics::archive().map_err(|error| self.trace.io(Stage::ExportLogs, &error))?;
        let mut text = self.header;
        let _ = writeln!(
            text,
            "\nRetention: forced={} dropped={} unsaved={} evicted={} skipped={} unreadable={} recovered={} last_write_error={}",
            archive.forced,
            archive.dropped,
            archive.unsaved,
            archive.evicted,
            archive.skipped,
            archive.unreadable,
            archive.recovered,
            archive.write_error.as_deref().unwrap_or("none")
        );
        text.push_str("\nRecent errors\n");
        text.push_str(if archive.errors.is_empty() {
            "(none)\n"
        } else {
            &archive.errors
        });
        text.push_str("\nAll retained sanitized events\n");
        text.push_str(if archive.logs.is_empty() {
            "(no events)\n"
        } else {
            &archive.logs
        });
        #[cfg(windows)]
        let result =
            bs_storage::atomic_write(&self.destination, text.as_bytes()).map(|()| self.destination);
        #[cfg(not(windows))]
        let result = bs_storage::ResultExportService::save_binary(
            &self.destination,
            "BabelSnap-diagnostics",
            "txt",
            text.as_bytes(),
        );
        result
            .inspect(|_| self.trace.outcome(Stage::ExportLogs, ErrorCode::Ok))
            .map_err(|error| {
                let (code, detail) = error.diagnostic();
                self.trace.report(Stage::ExportLogs, code, detail);
            })
    }
}

fn refresh_logs(ui: &MainWindow, seen: &Cell<u64>) {
    let revision = diagnostics::revision();
    if seen.replace(revision) != revision {
        ui.set_diagnostic_logs(diagnostics::recent().into());
        ui.set_diagnostic_disk_write_failed(diagnostics::disk_write_failed());
    }
}

pub(crate) fn environment_rows(
    snapshot: &AppSnapshot,
    english: bool,
) -> impl Iterator<Item = DiagnosticRow> + '_ {
    LabsCatalog::all()
        .iter()
        .filter(move |feature| snapshot.labs.is_enabled(feature.id))
        .map(move |feature| {
            let module = feature.id;
            let ocr = snapshot.ocr_engine(module).map(|ocr| {
                ocr.fallback
                    .map_or_else(|| diagnostics::model_key(ocr.binding.asset), |(id, _)| id)
            });
            let value = if module == ModuleId::SilentOcr {
                format!("OCR {}", ocr.unwrap_or("unknown")).into()
            } else if snapshot.unconfirmed_translation_modules.contains(&module) {
                tr(english, "待确认", "Needs confirmation").into()
            } else if module == ModuleId::Capture
                && snapshot.pool.bindings()[&module].capture_mode
                    == bs_core::CaptureTranslationMode::Vision
            {
                let id = snapshot
                    .pool
                    .capture_vision_model()
                    .map(diagnostics::model_key)
                    .unwrap_or_else(|| tr(english, "未绑定", "Unassigned"));
                format!("{} {id}", tr(english, "视觉翻译", "Vision")).into()
            } else if let Some(binding) = snapshot.pool.resolve_module_translation(module) {
                let key = diagnostics::model_key(binding.asset);
                ocr.map_or_else(|| key.into(), |ocr| format!("{key} · OCR {ocr}").into())
            } else {
                tr(english, "已启用", "Enabled").into()
            };
            DiagnosticRow {
                label: tr(english, feature.title_zh, feature.title_en).into(),
                value,
            }
        })
}

fn summary(
    isolated: bool,
    rss: &str,
    rows: impl Iterator<Item = DiagnosticRow>,
    recent: &str,
) -> String {
    use std::fmt::Write;
    let mut result = environment(isolated, rss);
    for row in rows {
        let _ = writeln!(result, "{}: {}", row.label, row.value);
    }
    let logs = if recent.is_empty() {
        "(no events)\n"
    } else {
        recent
    };
    result.push_str("\nRecent sanitized events\n");
    result.push_str(logs);
    result
}

fn environment(isolated: bool, rss: &str) -> String {
    let mode = if isolated { "Isolated" } else { "Standard" };
    format!(
        "{APP_NAME} diagnostics\nVersion: v{APP_VERSION}\nPlatform: {} · {}\nMode: {mode}\nRSS: {}\n",
        bs_platform::platform_label(),
        std::env::consts::ARCH,
        if rss.is_empty() { "unavailable" } else { rss },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::LabsState;

    #[test]
    fn developer_shutdown_waits_for_confirmed_export_to_publish() {
        if !crate::tests::in_diagnostics_process() {
            return;
        }
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                use crate::commands::Event;
                use std::time::Duration;
                let fixture = crate::tests::Fixture::new(false);
                let root = &fixture.paths.data_root;
                let _session = diagnostics::start(root).unwrap();
                fixture.service.set_lab(ModuleId::Developer, true).unwrap();
                let (bus, mut events, mut controller) = fixture.start();
                crate::tests::next(&mut events, |event| matches!(event, Event::Snapshot(_))).await;
                let dir = root.join("reports");
                std::fs::create_dir(&dir).unwrap();
                // Hold the only blocking slot so Stop necessarily precedes publication.
                let (release, wait) = std::sync::mpsc::channel::<()>();
                let blocker = tokio::task::spawn_blocking(move || wait.recv().unwrap());
                bus.send(Command::ExportDiagnostics(Export {
                    header: "shutdown fixture\n".into(),
                    destination: if cfg!(windows) {
                        dir.join("report.txt")
                    } else {
                        dir.clone()
                    },
                    trace: Trace::start(),
                }))
                .unwrap();
                bus.send(Command::Stop).unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_millis(300), &mut controller)
                        .await
                        .is_err()
                );
                release.send(()).unwrap();
                blocker.await.unwrap();
                tokio::time::timeout(Duration::from_secs(5), controller)
                    .await
                    .unwrap()
                    .unwrap();
                let reports = std::fs::read_dir(dir)
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert_eq!(reports.len(), 1);
                let report = std::fs::read_to_string(reports[0].path()).unwrap();
                assert!(report.starts_with("shutdown fixture\n"));
                assert!(report.contains("All retained sanitized events"));
                let log = diagnostics::archive().unwrap().logs;
                let completed = |stage: &str| {
                    log.lines()
                        .position(|line| line.contains(stage) && line.contains("outcome=ok"))
                        .unwrap()
                };
                assert!(completed("stage=ExportLogs ") < completed("stage=Shutdown "));
            });
    }

    #[test]
    fn environment_rows_follow_every_labs_switch() {
        let fixture = crate::tests::Fixture::new(false);
        let mut snapshot = fixture.service.snapshot().unwrap();
        let features = LabsCatalog::all();
        for mask in 0..1usize << features.len() {
            let mut labs = LabsState::default();
            for (index, feature) in features.iter().enumerate() {
                labs = labs.with_toggle(feature.id, mask & (1 << index) != 0);
            }
            snapshot.labs = labs.clone();
            for english in [false, true] {
                let expected: Vec<_> = features
                    .iter()
                    .filter(|feature| labs.is_enabled(feature.id))
                    .map(|feature| tr(english, feature.title_zh, feature.title_en))
                    .collect();
                let rows: Vec<_> = environment_rows(&snapshot, english).collect();
                assert_eq!(
                    rows.iter()
                        .map(|row| row.label.as_str())
                        .collect::<Vec<_>>(),
                    expected
                );
                assert!(rows.iter().all(|row| !row.value.is_empty()));
                let copy = summary(true, "", rows.iter().cloned(), "");
                assert!(rows.iter().all(|row| {
                    copy.lines()
                        .any(|line| line == format!("{}: {}", row.label, row.value))
                }));
                for feature in features
                    .iter()
                    .filter(|feature| !labs.is_enabled(feature.id))
                {
                    assert!(!copy.lines().any(|line| line.starts_with(&format!(
                        "{}: ",
                        tr(english, feature.title_zh, feature.title_en)
                    ))));
                }
            }
        }
    }
}
