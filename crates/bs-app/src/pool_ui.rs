use std::rc::Rc;

use bs_core::{
    CaptureTranslationMode, ModelKind, ModelSource, ModuleBinding, ModuleId, ProviderRegistry,
};
use slint::{ComponentHandle, SharedString};
use zeroize::Zeroizing;

use crate::{
    EditValues, EditorMode, EditorState, MainWindow, PoolKind, PresetItem,
    commands::{BindingChange, Command},
    model_view,
    models::ModelDraft,
    ui_bridge::{Bridge, UiState, english, path_from_input, pool_feedback},
    view_model::{self as vm, tr},
};

impl Bridge {
    pub(crate) fn bind_pool(self: &Rc<Self>, ui: &MainWindow) {
        ui.global::<crate::I18n>()
            .on_model_preview(|editor, endpoint, remote, english| {
                model_view::preview(&editor, &endpoint, &remote, english)
            });
        let open = self.listen(|b, ui, (kind, contextual)| {
            let module = if contextual {
                vm::module(ui.get_active_page())
            } else {
                None
            };
            b.open_pool(ui, kind, module);
        });
        ui.on_open_pool(move |kind, contextual| open((kind, contextual)));
        ui.on_capture_vision(self.listen(|b, ui, vision| {
            let mode = if vision {
                CaptureTranslationMode::Vision
            } else {
                CaptureTranslationMode::Ocr
            };
            b.send(
                ui,
                Command::Bind(ModuleId::Capture, BindingChange::CaptureMode(mode)),
            );
        }));
        ui.on_open_silent_ocr_pool(self.listen0(|bridge, ui| {
            bridge.open_pool(ui, PoolKind::Ocr, Some(ModuleId::SilentOcr));
        }));
        ui.on_recover(self.listen0(|b, ui| {
            let module = b
                .state
                .lock()
                .expect("UI state poisoned")
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.unconfirmed_translation_modules.first().copied());
            if module.is_some() {
                b.open_pool(ui, PoolKind::Translation, module);
            }
        }));
        ui.on_close_pool(self.listen0(Self::close_pool));
        ui.on_pool_back(
            self.listen0(|b, ui| b.set_mode(ui, EditorMode::List, EditorState::default())),
        );
        ui.on_pool_tab(self.listen(|b, ui, kind| {
            if !ui.get_pool_saving() && ui.get_pool_kind() != kind {
                ui.set_pool_kind(kind);
                b.set_mode(ui, EditorMode::List, EditorState::default());
            }
        }));
        ui.on_create_model(self.listen0(|b, ui| {
            let kind = vm::kind(ui.get_pool_kind());
            if let Some(provider) = ProviderRegistry::all()
                .iter()
                .find(|d| ProviderRegistry::allows_custom_instance(kind, d.key))
            {
                b.edit_provider(ui, provider.key, None);
            }
        }));
        ui.on_discover_models(
            self.listen0(|b, ui| b.set_mode(ui, EditorMode::Discover, EditorState::default())),
        );
        ui.on_configure_model(
            self.listen(|b, ui, id: SharedString| b.edit_asset(ui, &id, EditorMode::Configure)),
        );
        ui.on_model_files(
            self.listen(|b, ui, id: SharedString| b.edit_asset(ui, &id, EditorMode::File)),
        );
        ui.on_import_local(self.listen0(|b, ui| {
            let name = tr(english(ui), "导入本地模型", "Import local model");
            b.set_mode(
                ui,
                EditorMode::File,
                EditorState {
                    name: name.into(),
                    ..EditorState::default()
                },
            );
        }));
        ui.on_change_provider(
            self.listen(|b, ui, key: SharedString| b.edit_provider(ui, &key, None)),
        );
        ui.on_apply_preset(self.listen(|b, ui, preset: PresetItem| {
            let provider = preset.provider.clone();
            b.edit_provider(ui, &provider, Some(preset));
        }));
        ui.on_invalidate_lookup(self.listen0(Self::invalidate_lookup));
        ui.on_fetch_models(self.listen(|b, ui, values| {
            let ticket = b.begin_lookup(ui);
            b.send(ui, Command::Fetch(ticket, draft(ui, values)));
        }));
        ui.on_save_model(self.listen(|b, ui, values| {
            b.invalidate_lookup(ui);
            ui.set_pool_saving(true);
            b.send(ui, Command::SaveModel(draft(ui, values)));
        }));
        let find = self.listen(|b, ui, (base, key): (SharedString, SharedString)| {
            let ticket = b.begin_lookup(ui);
            b.send(
                ui,
                Command::Discover(ticket, base.to_string(), Zeroizing::new(key.to_string())),
            );
        });
        ui.on_find_local(move |base, key| find((base, key)));
        let register = self.listen(
            |b, ui, (base, model, key, image): (SharedString, SharedString, SharedString, bool)| {
                ui.set_pool_saving(true);
                b.send(
                    ui,
                    Command::RegisterLocal(
                        base.to_string(),
                        model.to_string(),
                        Zeroizing::new(key.to_string()),
                        vm::kind(ui.get_pool_kind()),
                        image,
                    ),
                );
            },
        );
        ui.on_register_local(move |base, model, key, image| register((base, model, key, image)));
        ui.on_test_model(self.listen(|b, ui, id: SharedString| {
            let mut state = b.state.lock().expect("UI state poisoned");
            state.test_ticket = state.test_ticket.wrapping_add(1);
            let image = ui.get_editor_mode() == EditorMode::List
                && ui.get_pool_kind() == PoolKind::Translation
                && vision_pool(&state);
            state.testing_image = image;
            ui.set_testing_model(id.clone());
            pool_feedback(
                ui,
                if image {
                    tr(
                        english(ui),
                        "正在用内置样图验证…",
                        "Checking a sample image…",
                    )
                } else {
                    tr(english(ui), "正在测试连接…", "Testing connection…")
                }
                .into(),
                false,
            );
            let command = if image {
                Command::TestImage
            } else {
                Command::Test
            };
            b.send(ui, command(state.test_ticket, id.to_string()));
        }));
        ui.on_cancel_test(self.listen0(|b, ui| {
            b.cancel_test(ui);
            pool_feedback(
                ui,
                tr(english(ui), "已取消测试", "Test cancelled").into(),
                false,
            );
        }));
        ui.on_choose_model(self.listen(|b, ui, id: SharedString| {
            if ui.get_pool_saving() {
                return;
            }
            let state = b.state.lock().expect("UI state poisoned");
            if state.choosing_model {
                return;
            }
            let module = state.pool_module;
            let vision = vision_pool(&state);
            let kind = vm::kind(ui.get_pool_kind());
            drop(state);
            if let Some(module) = module
                && !id.is_empty()
            {
                let change = if kind == ModelKind::Translation && vision {
                    BindingChange::VisionModel(id.to_string())
                } else {
                    BindingChange::Model(kind, Some(id.to_string()))
                };
                // The picker is still authoritative until durable storage confirms
                // this choice. A failed save must not reveal the old send action.
                b.cancel_test(ui);
                b.invalidate_lookup(ui);
                ui.set_pool_saving(true);
                b.state.lock().expect("UI state poisoned").choosing_model = true;
                if b.sender.send(Command::Bind(module, change)).is_err() {
                    b.state.lock().expect("UI state poisoned").choosing_model = false;
                    ui.set_pool_saving(false);
                    pool_feedback(
                        ui,
                        tr(
                            english(ui),
                            "模型服务已关闭，请重启应用",
                            "The service stopped. Restart the app.",
                        )
                        .into(),
                        true,
                    );
                }
            }
        }));
        ui.on_remove_model(
            self.listen(|b, ui, id: SharedString| b.send(ui, Command::RemoveModel(id.to_string()))),
        );
        let download = self.listen(|b, ui, (id, mirror): (SharedString, bool)| {
            pool_feedback(ui, String::new(), false);
            b.send(ui, Command::Download(id.to_string(), mirror));
        });
        ui.on_download_model(move |id, mirror| download((id, mirror)));
        ui.on_cancel_download(self.listen0(|b, ui| b.send(ui, Command::CancelDownload)));
        let import = self.listen(|b, ui, (id, path): (SharedString, SharedString)| {
            let Some(path) = path_from_input(&path) else {
                return;
            };
            ui.set_pool_saving(true);
            let command = if id.is_empty() {
                Command::ImportModel(vm::kind(ui.get_pool_kind()), path)
            } else {
                Command::ModelFile(id.to_string(), Some(path))
            };
            b.send(ui, command);
        });
        ui.on_import_model(move |id, path| import((id, path)));
        ui.on_forget_file(self.listen(|b, ui, id: SharedString| {
            ui.set_pool_saving(true);
            b.send(ui, Command::ModelFile(id.to_string(), None))
        }));
    }

    fn open_pool(&self, ui: &MainWindow, kind: PoolKind, module: Option<ModuleId>) {
        if !ui.get_ready() || ui.get_pool_saving() {
            return;
        }
        self.state.lock().expect("UI state poisoned").pool_module =
            module.filter(|m| ModuleBinding::MODULES.contains(m) || *m == ModuleId::SilentOcr);
        ui.set_pool_kind(kind);
        ui.set_pool_open(true);
        self.set_mode(ui, EditorMode::List, EditorState::default());
    }

    pub(crate) fn close_pool(&self, ui: &MainWindow) {
        if ui.get_pool_saving() {
            return;
        }
        self.cancel_test(ui);
        self.invalidate_lookup(ui);
        close_picker(ui, &mut self.state.lock().expect("UI state poisoned"));
    }

    fn set_mode(&self, ui: &MainWindow, mode: EditorMode, editor: EditorState) {
        if ui.get_pool_saving() {
            return;
        }
        self.cancel_test(ui);
        self.invalidate_lookup(ui);
        ui.set_editor_state(editor);
        ui.set_editor_mode(mode);
        paint_pool(ui, &self.state.lock().expect("UI state poisoned"));
    }

    fn edit_asset(&self, ui: &MainWindow, id: &str, mode: EditorMode) {
        let state = self.state.lock().expect("UI state poisoned");
        let Some(snapshot) = &state.snapshot else {
            return;
        };
        let Ok(asset) = snapshot.pool.asset(id) else {
            return;
        };
        let editor = model_view::asset_editor(snapshot, asset, english(ui));
        drop(state);
        self.set_mode(ui, mode, editor);
    }

    fn edit_provider(&self, ui: &MainWindow, provider: &str, preset: Option<PresetItem>) {
        if !ProviderRegistry::allows_custom_instance(vm::kind(ui.get_pool_kind()), provider) {
            return;
        }
        let mut editor = model_view::editor(provider, None, false, english(ui));
        editor.name = editor.provider_label.clone();
        if let Some(preset) = preset.or_else(|| model_view::default_preset(&editor, english(ui))) {
            if !preset.label.is_empty() {
                editor.name = preset.label;
            }
            editor.endpoint = preset.endpoint;
            editor.remote = preset.remote;
        }
        self.set_mode(ui, EditorMode::Create, editor);
    }

    fn invalidate_lookup(&self, ui: &MainWindow) {
        let mut state = self.state.lock().expect("UI state poisoned");
        state.lookup_ticket = state.lookup_ticket.wrapping_add(1);
        if ui.get_pool_loading() {
            self.send(ui, Command::CancelLookup);
        }
        ui.set_pool_loading(false);
        ui.set_found_models(Default::default());
        if ui.get_testing_model().is_empty() {
            pool_feedback(ui, String::new(), false);
        }
    }

    fn begin_lookup(&self, ui: &MainWindow) -> i32 {
        self.invalidate_lookup(ui);
        ui.set_pool_loading(true);
        self.state.lock().expect("UI state poisoned").lookup_ticket
    }

    fn cancel_test(&self, ui: &MainWindow) {
        if !ui.get_testing_model().is_empty() {
            let mut state = self.state.lock().expect("UI state poisoned");
            state.test_ticket = state.test_ticket.wrapping_add(1);
            ui.set_testing_model("".into());
            self.send(ui, Command::CancelTest);
        }
    }
}

pub(crate) fn close_picker(ui: &MainWindow, state: &mut UiState) {
    ui.set_pool_open(false);
    ui.set_editor_mode(EditorMode::List);
    ui.set_editor_state(EditorState::default());
    ui.set_pool_groups(Default::default());
    ui.set_pool_saving(false);
    state.pool_module = None;
}

fn vision_pool(state: &UiState) -> bool {
    state.pool_module == Some(ModuleId::Capture)
        && state.snapshot.as_ref().is_some_and(|s| {
            s.pool.bindings()[&ModuleId::Capture].capture_mode == CaptureTranslationMode::Vision
                && !s
                    .unconfirmed_translation_modules
                    .contains(&ModuleId::Capture)
        })
}

pub(crate) fn paint_pool(ui: &MainWindow, state: &UiState) {
    let Some(snapshot) = &state.snapshot else {
        return;
    };
    let english = english(ui);
    let kind = vm::kind(ui.get_pool_kind());
    let module = state.pool_module;
    let vision = vision_pool(state) && kind == ModelKind::Translation;
    ui.set_pool_module(
        if vision {
            tr(
                english,
                "视觉翻译 · 仅本机图片输入，验证只使用内置样图",
                "Vision · Local image input. Test uses a sample image only.",
            )
        } else {
            module.map_or("", |id| vm::module_title(id, english))
        }
        .into(),
    );
    ui.set_pool_can_bind(module.is_some());
    ui.set_pool_vision(vision);
    ui.set_pool_show_translation(
        module != Some(ModuleId::SilentOcr) && (!vision_pool(state) || vision),
    );
    ui.set_pool_show_ocr(module != Some(ModuleId::SelectionTranslate) && !vision);

    let mode = ui.get_editor_mode();
    if mode == EditorMode::List {
        ui.set_pool_groups(vm::pool_groups(snapshot, kind, module, english));
    }
    let editor = ui.get_editor_state();
    let local = snapshot
        .pool
        .asset(&editor.id)
        .is_ok_and(|asset| asset.source == ModelSource::LocalExternal);
    if mode == EditorMode::Create {
        let choices = model_view::provider_choices(kind, english);
        ui.set_provider_index(
            choices
                .iter()
                .position(|choice| choice.key == editor.provider)
                .unwrap_or_default() as i32,
        );
        ui.set_provider_names(vm::list(choices.iter().map(|choice| choice.label.clone())));
        ui.set_providers(vm::list(choices));
    }
    ui.set_preset_groups(model_view::presets(kind, mode, &editor, local, english));
}

pub(crate) fn repaint_editor(ui: &MainWindow, state: &UiState) {
    let editor = ui.get_editor_state();
    if let Some(snapshot) = &state.snapshot
        && let Ok(asset) = snapshot.pool.asset(&editor.id)
    {
        ui.set_editor_state(model_view::asset_editor(snapshot, asset, english(ui)));
    }
}

fn draft(ui: &MainWindow, values: EditValues) -> ModelDraft {
    ModelDraft {
        id: values.id.to_string(),
        provider: values.provider.to_string(),
        kind: vm::kind(ui.get_pool_kind()),
        name: values.name.to_string(),
        endpoint: values.endpoint.to_string(),
        model_or_region: values.remote.to_string(),
        image_input: values.image_known.then_some(values.image_input),
        first: Zeroizing::new(values.first.to_string()),
        second: Zeroizing::new(values.second.to_string()),
    }
}
