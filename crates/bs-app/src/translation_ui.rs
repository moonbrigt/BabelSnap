use std::rc::Rc;

use bs_core::{HistoryQuery, ModuleId};
use bs_providers::TranslationRequest;
use slint::SharedString;

use crate::{
    MainWindow,
    commands::{BindingChange, Command},
    io_work::IoCommand,
    ui_bridge::{Bridge, UiState, english, toast},
    ui_events::{paint_history, selected_history},
    view_model::{self as vm, tr},
};

const HISTORY_PAGE: usize = 50;

impl Bridge {
    pub(crate) fn bind_translation_history(self: &Rc<Self>, ui: &MainWindow) {
        self.bind_translation_with_copy(ui, Self::copy_text);
    }

    pub(crate) fn bind_translation_with_copy(
        self: &Rc<Self>,
        ui: &MainWindow,
        copy: impl Fn(&Self, &MainWindow, &str) -> bool + 'static,
    ) {
        ui.on_source_edited(self.listen(|b, ui, text: SharedString| {
            b.invalidate_translation(ui);
            set_count(ui, &text);
        }));
        ui.on_io_source(self.listen(|b, ui, index| {
            b.set_languages(ui, index, ui.get_target_index(), false);
        }));
        ui.on_io_target(self.listen(|b, ui, index| {
            b.set_languages(ui, ui.get_source_index(), index, false);
        }));
        ui.on_io_leave_text(self.listen0(|b, ui| {
            if ui.get_translation_busy() {
                b.invalidate_translation(ui);
            }
        }));
        ui.on_io_swap(self.listen0(Self::swap));
        ui.on_io_clear(self.listen0(|b, ui| {
            b.invalidate_translation(ui);
            ui.set_source_text("".into());
            set_count(ui, "");
        }));
        ui.on_io_translate(self.listen0(Self::translate));
        ui.on_io_copy(self.listen0(move |b, ui| copy(b, ui, &ui.get_translated_text())));
        ui.on_io_save(self.listen0(|b, ui| {
            if let Some(result) = b.state.lock().expect("UI state poisoned").result.clone() {
                b.send(ui, Command::SaveText(result));
            }
        }));
        ui.on_module_target(self.listen(|b, ui, index: i32| {
            if ui.get_inspecting_disabled() || !vm::valid_languages(0, index) {
                return;
            }
            let Some(module) = vm::module(ui.get_active_page()) else {
                return;
            };
            let state = b.state.lock().expect("UI state poisoned");
            if let Some(binding) = state
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.pool.bindings().get(&module))
            {
                b.send(
                    ui,
                    Command::Bind(
                        module,
                        BindingChange::Languages(
                            binding.source_language.clone(),
                            vm::language(index + 1).into(),
                        ),
                    ),
                );
            }
        }));

        let history_query = self.listen(|b, ui, (text, filter): (SharedString, i32)| {
            b.query_history(ui, text.to_string(), filter, false);
        });
        ui.on_search_history(move |text, filter| history_query((text, filter)));
        ui.on_more_history(self.listen0(|b, ui| {
            b.query_history(
                ui,
                ui.get_history_search().to_string(),
                ui.get_history_filter(),
                true,
            );
        }));
        ui.on_select_history(self.listen(|b, ui, id: SharedString| {
            let mut state = b.state.lock().expect("UI state poisoned");
            state.history_id = id.to_string();
            ui.set_history_detail(vm::history_detail(selected_history(&state), english(ui)));
        }));
        ui.on_clear_history(self.listen0(|b, ui| b.send(ui, Command::ClearHistory)));
        ui.on_delete_history(self.listen0(|b, ui| {
            let id = ui.get_history_detail().id;
            if !id.is_empty() {
                b.send(ui, Command::DeleteHistory(id.to_string()));
            }
        }));
        ui.on_copy_history(
            self.listen0(|b, ui| b.copy_text(ui, &ui.get_history_detail().translation)),
        );
        ui.on_open_history_file(self.listen0(|b, ui| {
            let state = b.state.lock().expect("UI state poisoned");
            if let Some(path) =
                selected_history(&state).and_then(|entry| entry.content.result_file_path.clone())
            {
                b.send(ui, Command::OpenPath(path));
            }
        }));
    }

    fn cancel_text_request(&self, ui: &MainWindow, state: &mut UiState) {
        state.translation_ticket = state.translation_ticket.wrapping_add(1);
        if ui.get_translation_busy() {
            ui.set_translation_busy(false);
            self.send(ui, Command::CancelTranslation);
        }
    }

    pub(crate) fn invalidate_translation(&self, ui: &MainWindow) {
        let mut state = self.state.lock().expect("UI state poisoned");
        self.cancel_text_request(ui, &mut state);
        state.result = None;
        ui.set_swap_text_pending(false);
        ui.set_translated_text("".into());
        ui.set_result_summary("".into());
    }

    fn translate(&self, ui: &MainWindow) {
        let busy = ui.get_translation_busy();
        if !busy
            && (ui.get_pool_saving()
                || self
                    .state
                    .lock()
                    .expect("UI state poisoned")
                    .pending_languages
                    .is_some())
        {
            show_pending(ui);
            return;
        }
        self.invalidate_translation(ui);
        if busy {
            toast(ui, tr(english(ui), "已取消", "Cancelled").into(), false);
            return;
        }
        if ui.get_binding().unconfirmed
            || !ui.get_ready()
            || !vm::valid_languages(ui.get_source_index(), ui.get_target_index())
        {
            return;
        }
        let text = ui.get_source_text().to_string();
        if text.trim().is_empty() {
            toast(
                ui,
                tr(english(ui), "请输入要翻译的文字", "Enter text to translate").into(),
                true,
            );
            return;
        }
        ui.set_translation_busy(true);
        let ticket = self
            .state
            .lock()
            .expect("UI state poisoned")
            .translation_ticket;
        self.send(
            ui,
            Command::Translate(
                ticket,
                TranslationRequest {
                    text,
                    source_language: vm::language(ui.get_source_index()).into(),
                    target_language: vm::language(ui.get_target_index() + 1).into(),
                    model_id: None,
                    module_id: Some(ModuleId::IoTranslate),
                },
            ),
        );
    }

    fn set_languages(&self, ui: &MainWindow, source: i32, target: i32, swap_text: bool) {
        if !vm::valid_languages(source, target) {
            return;
        }
        let mut state = self.state.lock().expect("UI state poisoned");
        let previous = state.pending_languages.or_else(|| {
            let binding = vm::binding(
                state.snapshot.as_deref()?,
                Some(ModuleId::IoTranslate),
                english(ui),
            );
            Some((binding.source_index, binding.target_index))
        });
        if previous == Some((source, target)) {
            return;
        }
        // A second picker action may supersede a save before its reply. The
        // visible result still belongs to the previously persisted pair.
        let move_result = swap_text && state.pending_languages.is_none() && state.result.is_some();
        state.pending_languages = Some((source, target));
        // Retire in-flight requests now. Only a persisted route change (paint_snapshot)
        // can discard a completed translation, its OCR data or its export handle.
        if state.files.cancel_pending_image(ui) {
            self.send(ui, Command::Io(IoCommand::CancelImage));
        }
        self.cancel_text_request(ui, &mut state);
        ui.set_swap_text_pending(move_result);
        drop(state);
        ui.set_source_index(source);
        ui.set_target_index(target);
        self.send(
            ui,
            Command::Bind(
                ModuleId::IoTranslate,
                BindingChange::Languages(
                    vm::language(source).into(),
                    vm::language(target + 1).into(),
                ),
            ),
        );
    }

    fn swap(&self, ui: &MainWindow) {
        let source = ui.get_source_index();
        let target = ui.get_target_index() + 1;
        let state = self.state.lock().expect("UI state poisoned");
        let detected = match ui.get_io_tab() {
            0 => state
                .result
                .as_ref()
                .map_or(0, |r| vm::source_index(&r.entry.source_language)),
            1 => vm::source_index(&state.files.detected_source_language),
            _ => 0,
        };
        drop(state);
        let next_target = if source == 0 { detected } else { source };
        if next_target == 0 || next_target == target {
            toast(
                ui,
                tr(
                    english(ui),
                    "请先选择与目标语言不同的源语言",
                    "Choose a different source language before swapping.",
                )
                .into(),
                false,
            );
            return;
        }
        self.set_languages(ui, target, next_target - 1, ui.get_io_tab() == 0);
    }

    pub(crate) fn query_history(&self, ui: &MainWindow, text: String, filter: i32, more: bool) {
        let mut state = self.state.lock().expect("UI state poisoned");
        state.history_ticket = state.history_ticket.wrapping_add(1);
        state.history_limit = if more {
            state.history_limit.saturating_add(HISTORY_PAGE)
        } else {
            HISTORY_PAGE
        };
        if !more {
            state.history.clear();
            paint_history(ui, &state);
            ui.set_history_more(false);
        }
        self.send(
            ui,
            Command::History(
                state.history_ticket,
                HistoryQuery {
                    search: Some(text),
                    source_kind: vm::history_kind(filter),
                    limit: state.history_limit.saturating_add(1),
                    offset: 0,
                },
            ),
        );
    }
}

pub(crate) fn show_pending(ui: &MainWindow) {
    toast(
        ui,
        tr(
            english(ui),
            "正在保存语言设置，请稍后重试",
            "Saving languages. Try again shortly.",
        )
        .into(),
        false,
    );
}

pub(crate) fn finish_language_save(ui: &MainWindow, source: &str, target: &str, saved: bool) {
    if (ui.get_source_index(), ui.get_target_index())
        != (vm::source_index(source), vm::target_index(target))
    {
        return;
    }
    // Every source edit/clear and every new language selection revokes the swap.
    let translated = ui.get_translated_text();
    if saved && ui.get_swap_text_pending() && !translated.is_empty() {
        set_count(ui, &translated);
        ui.set_source_text(translated);
    }
    ui.set_swap_text_pending(false);
}

fn set_count(ui: &MainWindow, text: &str) {
    ui.set_char_count(text.chars().count().try_into().unwrap_or(i32::MAX));
}

#[test]
fn every_dropdown_language_round_trips() {
    for (index, language) in vm::LANGUAGE_CODES.into_iter().enumerate() {
        assert_eq!(vm::source_index(language), index as i32);
        assert_eq!(vm::language(index as i32), language);
        if index > 0 {
            assert_eq!(vm::target_index(language), index as i32 - 1);
        }
    }
}
