use bs_core::{HistoryEntry, ModuleId, UiLanguage};
use slint::ComponentHandle;

use crate::{
    EditorMode, I18n, MainWindow, UiPage,
    commands::Event,
    controller::AppSnapshot,
    feedback, labels,
    ui_bridge::{UiState, english, pool_feedback, show_notice, toast},
    view_model::{self as vm, tr},
};

pub(crate) fn on_event(ui: &MainWindow, state: &mut UiState, event: Event) {
    let english = english(ui);
    match event {
        Event::Selection(display) => {
            if let crate::selection::Display::Status(status) = &display {
                let failed = !matches!(
                    status,
                    crate::selection::Status::Notice(
                        "selection-hotkey"
                            | "selection-keyboard"
                            | "selection-both"
                            | "selection-mouse"
                            | "selection-paused"
                            | "selection-recording"
                    )
                );
                ui.set_selection_registration_error(failed);
                if !failed {
                    ui.set_selection_warning("".into());
                }
                ui.set_selection_registered(matches!(
                    status,
                    crate::selection::Status::Notice("selection-hotkey")
                        | crate::selection::Status::HotkeyConflict { retained: true, .. }
                ));
            }
            crate::selection::Floating::with(|f| f.display(ui, display));
        }
        Event::TriggerCapture(mode, trace) => {
            // Let the activation callback borrow UI state after the event dispatch unlocks it.
            let weak = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade() {
                    crate::capture::trigger(&ui, mode, trace);
                }
            });
        }
        Event::ShortcutStatus(shortcut, registered, warning) => {
            crate::shortcuts::paint_status(ui, shortcut, registered, warning.as_ref());
        }
        Event::SnapshotUnavailable => {
            ui.set_ready(false);
            state.pending_languages = None;
            state.translation_ticket = state.translation_ticket.wrapping_add(1);
            ui.set_translation_busy(false);
            state.files.cancel_pending_image(ui);
            toast(
                ui,
                feedback::notice("settings-unavailable", english).into(),
                true,
            );
        }
        Event::Snapshot(snapshot) => paint_snapshot(ui, state, snapshot),
        Event::RestoreIoLanguages(source, target) => {
            if state.pending_languages
                == Some((vm::source_index(&source), vm::target_index(&target)))
                && let Some(snapshot) = &state.snapshot
            {
                state.pending_languages = None;
                let binding = vm::binding(snapshot, Some(ModuleId::IoTranslate), english);
                ui.set_source_index(binding.source_index);
                ui.set_target_index(binding.target_index);
            }
        }
        Event::Io(event) => crate::io_ui::on_io_event(ui, &mut state.files, event),
        Event::Translation(ticket, result) if ticket == state.translation_ticket => {
            ui.set_translation_busy(false);
            match result {
                Ok(result) => {
                    ui.set_translated_text(result.entry.translated_text.as_str().into());
                    result
                        .trace
                        .step(bs_platform::diagnostics::Stage::WindowDelivered);
                    state.result = Some(result);
                    paint_result(ui, state);
                }
                Err(error) => toast(ui, feedback::error(&error, english), true),
            }
        }
        Event::History(ticket, result) if ticket == state.history_ticket => match result {
            Ok(entries) => {
                ui.set_history_more(entries.len() > state.history_limit);
                state.history = entries.into_iter().take(state.history_limit).collect();
                if !state
                    .history
                    .iter()
                    .any(|entry| entry.id == state.history_id)
                {
                    state.history_id = state
                        .history
                        .first()
                        .map_or_else(String::new, |entry| entry.id.clone());
                }
                paint_history(ui, state);
            }
            Err(error) => toast(ui, feedback::error(&error, english), true),
        },
        Event::Test(ticket, result) if ticket == state.test_ticket => {
            ui.set_testing_model("".into());
            match result {
                Ok(result) if result.ok => pool_feedback(
                    ui,
                    format!(
                        "{} · {} ms",
                        if state.testing_image {
                            tr(
                                english,
                                "已读对样图文字，译文质量尚未验证",
                                "Sample text matched. Translation quality is unverified.",
                            )
                        } else {
                            tr(english, "连接成功", "Connection successful")
                        },
                        result.latency_ms
                    ),
                    false,
                ),
                Ok(result) => pool_feedback(
                    ui,
                    if english {
                        "Connection failed. Check this model's settings and availability.".into()
                    } else {
                        result
                            .error_message
                            .unwrap_or_else(|| "连接失败，请检查模型可用性。".into())
                    },
                    true,
                ),
                Err(error) => pool_feedback(ui, feedback::error(&error, english), true),
            }
        }
        Event::Models(ticket, result) if ticket == state.lookup_ticket => {
            ui.set_pool_loading(false);
            match result {
                Ok(result) if result.ok => {
                    let count = result.models.len();
                    ui.set_found_models(vm::list(
                        result.models.into_iter().map(slint::SharedString::from),
                    ));
                    pool_feedback(
                        ui,
                        if count == 0 {
                            tr(english, "未发现模型", "No models found").into()
                        } else if english {
                            format!("{count} models available")
                        } else {
                            format!("找到 {count} 个模型")
                        },
                        false,
                    );
                }
                Ok(result) => pool_feedback(
                    ui,
                    if english {
                        feedback::notice("lookup-failed", true).into()
                    } else {
                        result
                            .error
                            .unwrap_or_else(|| feedback::notice("lookup-failed", false).into())
                    },
                    true,
                ),
                Err(error) => pool_feedback(ui, feedback::error(&error, english), true),
            }
        }
        Event::ModelChosen(module, result) => {
            if state.choosing_model && state.pool_module == Some(module) {
                state.choosing_model = false;
                ui.set_pool_saving(false);
                match result {
                    Ok(()) => crate::pool_ui::close_picker(ui, state),
                    Err(error) => pool_feedback(ui, feedback::error(&error, english), true),
                }
            } else if let Err(error) = result {
                toast(ui, feedback::error(&error, english), true);
            }
        }
        Event::ModelSaved => {
            ui.set_pool_saving(false);
            ui.set_found_models(Default::default());
            ui.set_editor_mode(EditorMode::List);
            ui.set_editor_state(Default::default());
            crate::pool_ui::paint_pool(ui, state);
            pool_feedback(ui, feedback::notice("model-saved", english).into(), false);
        }
        Event::DiagnosticsExported(result) => {
            ui.set_exporting_diagnostics(false);
            match result {
                Ok(path) => toast(
                    ui,
                    format!(
                        "{} {}",
                        tr(english, "日志已保存到", "Logs saved to"),
                        path.display()
                    ),
                    false,
                ),
                Err(()) => show_notice(ui, "diagnostics-export-failed", true),
            }
        }
        Event::Exported(path) => toast(
            ui,
            format!("{} {}", tr(english, "已保存到", "Saved to"), path.display()),
            false,
        ),
        Event::Runtime(status) => {
            state.runtime_model = status.model_id;
            paint_runtime(ui, state);
        }
        Event::RapidRuntime(status) => {
            state.rapid_model = status.model_id;
            paint_runtime(ui, state);
        }
        Event::Download(id, percent) => {
            ui.set_downloading_model(id.into());
            ui.set_download_percent(percent.map_or(-1, i32::from));
        }
        Event::ModelFilesChanged(notice) => {
            ui.set_pool_saving(state.choosing_model);
            show_notice(ui, notice, false);
        }
        Event::Notice(code) => show_notice(ui, code, false),
        Event::LocalRuntimeUnloaded(result) => {
            if ui.window().is_visible() {
                match result {
                    Ok(()) => show_notice(ui, "model-unloaded", false),
                    Err(error) => toast(ui, feedback::error(&error, english), true),
                }
            }
        }
        Event::Update(event) => crate::update_ui::paint(ui, event),
        Event::Error(
            error @ crate::controller::AppError::Message("history-write" | "history-busy"),
        ) => {
            // History completion is independent of the active editor and model saves.
            toast(ui, feedback::error(&error, english), true);
            #[cfg(windows)]
            if !ui.window().is_visible() {
                crate::capture::win_toast::show(
                    tr(
                        english,
                        "未保存历史，请检查存储",
                        "History not saved. Check storage.",
                    ),
                    bs_core::IntRect::new(0, 0, 1, 1),
                );
            }
        }
        Event::Error(error) => {
            let message = feedback::error(&error, english);
            if ui.get_pool_open() {
                ui.set_pool_saving(state.choosing_model);
                pool_feedback(ui, message, true);
            } else {
                toast(ui, message, true);
            }
        }
        Event::Test(..) | Event::Models(..) | Event::Translation(..) | Event::History(..) => {}
    }
}

fn paint_snapshot(ui: &MainWindow, state: &mut UiState, snapshot: Box<AppSnapshot>) {
    let new_english = snapshot.general.ui_language == UiLanguage::En;
    // Only invalidate in-flight work once the controller has persisted the switch.
    // Completed translations still belong to the current input when it is reopened.
    if !snapshot.labs.is_enabled(ModuleId::IoTranslate)
        && state
            .snapshot
            .as_ref()
            .is_some_and(|s| s.labs.is_enabled(ModuleId::IoTranslate))
    {
        state.translation_ticket = state.translation_ticket.wrapping_add(1);
        ui.set_translation_busy(false);
        state.files.cancel_pending_image(ui);
    }
    ui.global::<I18n>().set_english(new_english);
    let settings = vm::general(&snapshot.general);
    if !ui.get_ready() || ui.get_settings().results_directory != settings.results_directory {
        ui.set_results_draft(settings.results_directory.clone());
    }
    ui.set_settings(settings);
    crate::selection::paint_settings(ui, &snapshot.selection);
    crate::selection::Floating::with(|f| {
        f.paint_status(ui);
        f.refresh_models(ui, &snapshot);
    });
    crate::capture::paint_settings(ui, &snapshot);
    if let Some(module) = vm::module(ui.get_active_page()) {
        if snapshot.labs.is_enabled(module) {
            ui.set_inspecting_disabled(false);
        } else if !ui.get_inspecting_disabled() {
            ui.set_active_page(UiPage::Labs);
        }
    }
    let binding = vm::binding(&snapshot, Some(ModuleId::IoTranslate), new_english);
    if let Some(old) = &state.snapshot {
        let previous = old.io_route();
        let current = snapshot.io_route();
        if current.text != previous.text {
            state.translation_ticket = state.translation_ticket.wrapping_add(1);
            state.result = None;
            ui.set_translation_busy(false);
            ui.set_translated_text("".into());
        }
        if current != previous {
            state.files.invalidate_image(ui);
        }
    }
    if state.pending_languages == Some((binding.source_index, binding.target_index)) {
        state.pending_languages = None;
    }
    if state.pending_languages.is_none() {
        ui.set_source_index(binding.source_index);
        ui.set_target_index(binding.target_index);
    }
    ui.set_unconfirmed(!snapshot.unconfirmed_translation_modules.is_empty());
    paint_labs(ui, &snapshot);
    paint_binding(ui, &snapshot);
    state.snapshot = Some(snapshot);
    if ui.get_pool_open() {
        crate::pool_ui::paint_pool(ui, state);
        if ui.get_editor_mode() == EditorMode::File {
            crate::pool_ui::repaint_editor(ui, state);
        }
    }
    paint_history(ui, state);
    paint_result(ui, state);
    paint_runtime(ui, state);
    crate::io_ui::paint_documents(ui, &state.files);
    ui.set_ready(true);
}

pub(crate) fn paint_labs(ui: &MainWindow, snapshot: &AppSnapshot) {
    let (nav, cards) = vm::labs(
        snapshot,
        english(ui),
        &ui.get_lab_search(),
        ui.get_lab_category(),
    );
    ui.set_lab_categories(vm::lab_categories(english(ui)));
    ui.set_navigation(nav);
    ui.set_lab_cards(cards);
}

pub(crate) fn paint_binding(ui: &MainWindow, snapshot: &AppSnapshot) {
    let page = ui.get_active_page();
    ui.set_binding(vm::binding(snapshot, vm::module(page), english(ui)));
    if page == UiPage::Developer {
        ui.set_diagnostic_rows(vm::list(crate::developer::environment_rows(
            snapshot,
            english(ui),
        )));
    }
}

pub(crate) fn selected_history(state: &UiState) -> Option<&HistoryEntry> {
    state
        .history
        .iter()
        .find(|entry| entry.id == state.history_id)
}

pub(crate) fn paint_history(ui: &MainWindow, state: &UiState) {
    let english = english(ui);
    ui.set_history_rows(vm::history_rows(&state.history, english));
    ui.set_history_detail(vm::history_detail(selected_history(state), english));
}

fn paint_result(ui: &MainWindow, state: &UiState) {
    let english = english(ui);
    let summary = state.result.as_ref().map(|result| {
        let entry = &result.entry;
        let source = if entry.source_language == "auto" {
            tr(english, "未知", "Unknown")
        } else {
            &entry.source_language
        };
        let detail =
            if bs_providers::format_arguments_changed(&entry.source_text, &entry.translated_text) {
                feedback::notice("format-arguments", english).to_string()
            } else {
                format!("{} ms", entry.latency_ms)
            };
        format!("{} {source} · {detail}", tr(english, "源语种", "Source"))
    });
    ui.set_result_summary(summary.unwrap_or_default().into());
}

fn paint_runtime(ui: &MainWindow, state: &UiState) {
    let name = [state.runtime_model.as_deref(), state.rapid_model.as_deref()]
        .into_iter()
        .flatten()
        .map(|id| {
            state
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.pool.asset(id).ok())
                .map_or(id, |asset| labels::model_name(asset, english(ui)))
        })
        .collect::<Vec<_>>()
        .join(" · ");
    ui.set_runtime_model(name.into());
}
