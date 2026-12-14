use std::{cell::Cell, path::PathBuf, rc::Rc};

use bs_core::{APP_NAME, APP_VERSION, LabsCatalog, ModuleId};
use bs_platform::diagnostics;
use slint::Model;

use crate::{
    DiagnosticRow, MainWindow,
    commands::Command,
    controller::AppSnapshot,
    ui_bridge::{Bridge, show_notice},
    view_model::tr,
};

impl Bridge {
    pub(crate) fn bind_developer(
        self: &Rc<Self>,
        window: &MainWindow,
        log_path: PathBuf,
        copy: impl Fn(&Self, &MainWindow, &str) -> bool + 'static,
    ) {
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
    let mode = if isolated { "Isolated" } else { "Standard" };
    let logs = if recent.is_empty() {
        "(no events)\n"
    } else {
        recent
    };
    use std::fmt::Write;
    let mut result = format!(
        "{APP_NAME} diagnostics\nVersion: v{APP_VERSION}\nPlatform: {} · {}\nMode: {mode}\nRSS: {}\n",
        bs_platform::platform_label(),
        std::env::consts::ARCH,
        if rss.is_empty() { "unavailable" } else { rss },
    );
    for row in rows {
        let _ = writeln!(result, "{}: {}", row.label, row.value);
    }
    result.push_str("\nRecent sanitized events\n");
    result.push_str(logs);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::LabsState;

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
