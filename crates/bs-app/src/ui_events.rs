use bs_core::{HistoryEntry, ModuleId, UiLanguage};
use slint::ComponentHandle;

use crate::{
    EditorMode, I18n, MainWindow, UiPage, UpdateState,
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
            if let Some(f) = &mut state.floating {
                f.display(ui, display);
            }
        }
        Event::TriggerCapture => {
            // Let the activation callback borrow UI state after the event dispatch unlocks it.
            let weak = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_launch_capture();
                }
            });
        }
        Event::Snapshot(snapshot) => paint_snapshot(ui, state, snapshot),
        Event::Io(event) => crate::io_ui::on_io_event(ui, &mut state.files, event),
        Event::Translation(ticket, result) if ticket == state.translation_ticket => {
            ui.set_translation_busy(false);
            match result {
                Ok(result) => {
                    ui.set_translated_text(result.entry.translated_text.as_str().into());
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
                        tr(english, "连接成功", "Connection successful"),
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
        Event::ModelSaved => {
            ui.set_pool_saving(false);
            ui.set_found_models(Default::default());
            ui.set_editor_mode(EditorMode::List);
            pool_feedback(ui, feedback::notice("model-saved", english).into(), false);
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
            ui.set_pool_saving(false);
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
        Event::UpdateChecked(outcome) => {
            ui.set_update_checking(false);
            let (status, version, url) = match outcome {
                bs_providers::UpdateCheckOutcome::UpdateAvailable {
                    latest_version,
                    release_url,
                    ..
                } => {
                    let label = if english {
                        format!("Update available: {latest_version}")
                    } else {
                        format!("发现新版本 {latest_version}")
                    };
                    toast(ui, label, false);
                    (UpdateState::Available, latest_version, release_url)
                }
                bs_providers::UpdateCheckOutcome::UpToDate { .. } => {
                    (UpdateState::Current, String::new(), String::new())
                }
                bs_providers::UpdateCheckOutcome::NoReleasePublished => {
                    (UpdateState::NoRelease, String::new(), String::new())
                }
                bs_providers::UpdateCheckOutcome::Unavailable => {
                    (UpdateState::Unavailable, String::new(), String::new())
                }
            };
            ui.set_update_state(status);
            ui.set_update_version(version.into());
            ui.set_update_url(url.into());
        }
        Event::Error(error) => {
            let message = feedback::error(&error, english);
            if ui.get_pool_open() {
                ui.set_pool_saving(false);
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
    ui.global::<I18n>().set_english(new_english);
    let settings = vm::general(&snapshot.general);
    if !ui.get_ready() || ui.get_settings().results_directory != settings.results_directory {
        ui.set_results_draft(settings.results_directory.clone());
    }
    ui.set_settings(settings);
    crate::selection::paint_settings(ui, &snapshot.selection);
    if let Some(f) = &mut state.floating {
        f.paint_status(ui);
        f.refresh_models(ui, &snapshot);
    }
    crate::capture::paint_settings(ui, state, &snapshot);
    if let Some(module) = vm::module(ui.get_active_page())
        && !snapshot.labs.is_enabled(module)
    {
        ui.set_active_page(UiPage::Labs);
    }
    let binding = vm::binding(&snapshot, Some(ModuleId::IoTranslate), new_english);
    if state
        .snapshot
        .as_ref()
        .and_then(|old| old.pool.bindings().get(&ModuleId::IoTranslate))
        != snapshot.pool.bindings().get(&ModuleId::IoTranslate)
    {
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
    ui.set_navigation(nav);
    ui.set_lab_cards(cards);
}

pub(crate) fn paint_binding(ui: &MainWindow, snapshot: &AppSnapshot) {
    let page = ui.get_active_page();
    ui.set_binding(vm::binding(snapshot, vm::module(page), english(ui)));
    if page == UiPage::Developer {
        ui.set_diagnostic_rows(vm::list(crate::developer::environment_rows(
            &snapshot.labs,
            &snapshot.pool,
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
        format!(
            "{} {source} · {} ms",
            tr(english, "源语种", "Source"),
            entry.latency_ms
        )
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
