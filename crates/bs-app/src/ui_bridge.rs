use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock, atomic::AtomicBool},
    thread::JoinHandle,
    time::Instant,
};

use bs_core::{HistoryEntry, ModuleId, UiLanguage};
use bs_storage::AppDataPaths;
use slint::{ComponentHandle, Model, Weak};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    I18n, MainWindow, ToastSource, UiPage,
    commands::{AppController, Command, Event, TranslationOutcome},
    controller::{AppSnapshot, GeneralChange},
    desktop::SharedTray,
    feedback,
    ui_events::{on_event, paint_binding, paint_labs},
    update::UpdateEvent,
    view_model as vm,
};

pub(crate) struct Connection {
    sender: UnboundedSender<Command>,
    thread: Option<JoinHandle<()>>,
    sink: Arc<Mutex<EventSink>>,
    diagnostic_path: PathBuf,
}

enum EventSink {
    Starting(Vec<Event>),
    Attached(Box<dyn Fn(Event) + Send>),
}

impl Drop for Connection {
    fn drop(&mut self) {
        crate::selection::Floating::uninstall();
        let _ = self.sender.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub(crate) struct UiState {
    pub snapshot: Option<Box<AppSnapshot>>,
    pub pool_module: Option<ModuleId>,
    pub choosing_model: bool,
    pub history: Vec<HistoryEntry>,
    pub history_id: String,
    pub history_ticket: i32,
    pub history_limit: usize,
    pub result: Option<TranslationOutcome>,
    pub translation_ticket: i32,
    pub pending_languages: Option<(i32, i32)>,
    pub lookup_ticket: i32,
    pub test_ticket: i32,
    pub testing_image: bool,
    pub runtime_model: Option<String>,
    pub rapid_model: Option<String>,
    pub files: crate::io_ui::FileUiState,
}

pub(crate) struct Bridge {
    pub state: Arc<Mutex<UiState>>,
    pub(crate) sender: UnboundedSender<Command>,
    window: Weak<MainWindow>,
}

impl Connection {
    pub fn start(paths: AppDataPaths) -> std::io::Result<Self> {
        let sink = Arc::new(Mutex::new(EventSink::Starting(Vec::new())));
        let controller_sink = sink.clone();
        let diagnostic_path = bs_platform::diagnostics::log_path(&paths.data_root);
        let (sender, thread) =
            AppController::spawn(paths, move |event| {
                match &mut *controller_sink.lock().expect("UI event sink poisoned") {
                    EventSink::Starting(queue) => queue.push(event),
                    EventSink::Attached(publish) => publish(event),
                }
            })?;
        Ok(Self {
            sender,
            thread: Some(thread),
            sink,
            diagnostic_path,
        })
    }

    pub fn sender(&self) -> UnboundedSender<Command> {
        self.sender.clone()
    }

    pub fn attach(
        &self,
        window: &MainWindow,
        started: Instant,
        ready_at: Arc<OnceLock<u128>>,
        tray: SharedTray,
        quitting: Arc<AtomicBool>,
    ) {
        let weak = window.as_weak();
        crate::selection::Floating::install(self.sender.clone());
        let state = Arc::new(Mutex::new(UiState::default()));
        let receiving_state = state.clone();
        let receiving_clock = ready_at.clone();
        let receiving_tray = tray.clone();
        let publish = move |event| {
            let state = receiving_state.clone();
            let weak = weak.clone();
            let ready_at = receiving_clock.clone();
            let tray = receiving_tray.clone();
            let quitting = quitting.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if matches!(event, Event::Update(UpdateEvent::Exit)) {
                    crate::desktop::quit(&quitting);
                    return;
                }
                if let Some(window) = weak.upgrade() {
                    apply_event(&window, &state, started, &ready_at, &tray, event);
                }
            });
        };
        let initial_events = std::mem::replace(
            &mut *self.sink.lock().expect("UI event sink poisoned"),
            EventSink::Attached(Box::new(publish)),
        );
        // If settings were loaded during native initialization, apply them before the first draw.
        if let EventSink::Starting(queue) = initial_events {
            for event in queue {
                apply_event(window, &state, started, &ready_at, &tray, event);
            }
        }
        let bridge = Bridge::new(window, self.sender.clone(), state);
        bridge.bind(window);
        bridge.bind_updates(window);
        bridge.bind_capture(window);
        bridge.bind_developer(window, self.diagnostic_path.clone(), Bridge::copy_text);
        bridge.bind_selection(window);
        bridge.bind_translation_history(window);
        bridge.bind_io_files(
            window,
            || with_clipboard(arboard::Clipboard::get_image),
            crate::capture::copy_image,
        );
        bridge.bind_pool(window);
    }
}

fn apply_event(
    window: &MainWindow,
    state: &Mutex<UiState>,
    started: Instant,
    ready_at: &OnceLock<u128>,
    tray: &SharedTray,
    event: Event,
) {
    let language = match &event {
        Event::Snapshot(snapshot) => Some(snapshot.general.ui_language == UiLanguage::En),
        _ => None,
    };
    on_event(window, &mut state.lock().expect("UI state poisoned"), event);
    if let Some(english) = language {
        tray.lock()
            .expect("tray state poisoned")
            .set_language(english);
    }
    if window.get_ready() {
        ready_at.get_or_init(|| started.elapsed().as_millis());
    }
}

impl Bridge {
    pub(crate) fn new(
        window: &MainWindow,
        sender: UnboundedSender<Command>,
        state: Arc<Mutex<UiState>>,
    ) -> Rc<Self> {
        Rc::new(Self {
            sender,
            state,
            window: window.as_weak(),
        })
    }

    pub fn listen<Args, R: Default, F: Fn(&Self, &MainWindow, Args) -> R + 'static>(
        self: &Rc<Self>,
        f: F,
    ) -> impl Fn(Args) -> R + 'static {
        let bridge = self.clone();
        move |args| {
            bridge
                .window
                .upgrade()
                .map_or_else(R::default, |window| f(&bridge, &window, args))
        }
    }

    pub fn listen0<R: Default>(
        self: &Rc<Self>,
        f: impl Fn(&Self, &MainWindow) -> R + 'static,
    ) -> impl Fn() -> R + 'static {
        let listener = self.listen(move |bridge, ui, ()| f(bridge, ui));
        move || listener(())
    }

    pub(crate) fn bind(self: &Rc<Self>, window: &MainWindow) {
        window.on_inspect_module(self.listen(|_, ui, page| {
            let Some(id) = vm::module(page) else { return };
            if bs_core::LabsCatalog::all()
                .iter()
                .any(|f| f.id == id && f.has_settings())
            {
                ui.invoke_navigate(page);
            }
        }));
        window.on_navigate(self.listen(|bridge, ui, mut page| {
            let disabled = vm::module(page).is_some_and(|id| {
                bridge
                    .state
                    .lock()
                    .expect("UI state poisoned")
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| !s.labs.is_enabled(id))
            });
            let settings = bs_core::LabsCatalog::all()
                .iter()
                .any(|f| vm::page(f.id) == page && f.has_settings());
            if disabled && !settings {
                page = UiPage::Labs;
            }
            ui.set_inspecting_disabled(disabled && settings);
            if page == UiPage::Developer
                && !ui
                    .get_navigation()
                    .iter()
                    .any(|item| item.page == UiPage::Developer)
            {
                page = UiPage::Labs;
            }
            if ui.get_pool_open() {
                bridge.close_pool(ui);
            }
            if page != UiPage::Capture {
                ui.set_recording_hotkey(false);
                ui.set_overlay_recording(-1);
            }
            if page != UiPage::Labs {
                ui.set_silent_ocr_recording(false);
            }
            if page != UiPage::Selection {
                ui.set_selection_recording(false);
            }
            ui.set_active_page(page);
            if page == UiPage::Selection && !ui.get_inspecting_disabled() {
                ui.invoke_selection_refresh();
            }
            if page == UiPage::General {
                ui.set_rss_label(crate::rss_label());
            }
            if page == UiPage::Developer {
                ui.invoke_refresh_diagnostics();
            }
            if page == UiPage::History {
                bridge.query_history(
                    ui,
                    ui.get_history_search().to_string(),
                    ui.get_history_filter(),
                    false,
                );
            }
            if let Some(snapshot) = bridge
                .state
                .lock()
                .expect("UI state poisoned")
                .snapshot
                .as_deref()
            {
                paint_binding(ui, snapshot);
            }
        }));
        let filter = self.listen(|bridge, ui, ()| {
            if let Some(snapshot) = bridge
                .state
                .lock()
                .expect("UI state poisoned")
                .snapshot
                .as_deref()
            {
                paint_labs(ui, snapshot);
            }
        });
        window.on_filter_labs(move |_, _| filter(()));
        let toggle = self.listen(|bridge, ui, (page, value): (UiPage, bool)| {
            if let Some(module) = vm::module(page) {
                bridge.send(ui, Command::Lab(module, value));
            }
        });
        window.on_toggle_lab(move |page, value| toggle((page, value)));
        window.on_language(self.listen(|bridge, ui, english| {
            bridge.general(
                ui,
                GeneralChange::Language(if english {
                    UiLanguage::En
                } else {
                    UiLanguage::ZhHans
                }),
            );
        }));
        window.on_start_on_login(
            self.listen(|b, ui, value| b.general(ui, GeneralChange::StartOnLogin(value))),
        );
        window.on_close_to_tray(
            self.listen(|b, ui, value| b.general(ui, GeneralChange::CloseToTray(value))),
        );
        window.on_retention(
            self.listen(|b, ui, index| {
                b.general(ui, GeneralChange::Retention(vm::retention(index)))
            }),
        );
        window.on_save_directory(self.listen(|b, ui, path: slint::SharedString| {
            b.general(
                ui,
                GeneralChange::ResultsDirectory(path_from_input(&path).unwrap_or_default()),
            )
        }));
        window.on_open_directory(self.listen0(|b, ui| b.send(ui, Command::OpenResults)));
        window.on_unload(self.listen0(|b, ui| b.send(ui, Command::UnloadLocalRuntime)));
        window.on_dismiss_toast(self.listen0(|_, ui| clear_toast(ui)));
    }

    fn general(&self, ui: &MainWindow, change: GeneralChange) {
        self.send(ui, Command::General(change));
    }

    pub fn send(&self, ui: &MainWindow, command: Command) {
        if self.sender.send(command).is_err() {
            show_notice(ui, "runtime-init", true);
        }
    }

    pub fn copy_text(&self, ui: &MainWindow, text: &str) -> bool {
        let ok = write_clipboard_text(text).is_ok();
        if !ok {
            show_notice(ui, "clipboard", true);
        }
        ok
    }
}

pub(crate) fn path_from_input(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value);
    (!value.is_empty()).then(|| PathBuf::from(value))
}

pub(crate) fn english(ui: &MainWindow) -> bool {
    ui.global::<I18n>().get_english()
}

pub(crate) fn show_notice(ui: &MainWindow, code: &str, warning: bool) {
    toast(ui, feedback::notice(code, english(ui)).into(), warning);
}

pub(crate) fn toast(ui: &MainWindow, text: String, warning: bool) {
    ui.set_toast_source(ToastSource::General);
    ui.set_toast_warning(warning);
    ui.set_toast(text.into());
}

fn clear_toast(ui: &MainWindow) {
    ui.set_toast("".into());
    ui.set_toast_source(ToastSource::General);
    ui.set_toast_warning(false);
}

pub(crate) fn shortcut_warning(ui: &MainWindow, source: ToastSource, warning: Option<&str>) {
    if let Some(warning) = warning {
        ui.set_toast_source(source);
        ui.set_toast_warning(true);
        ui.set_toast(warning.into());
    } else if ui.get_toast_source() == source {
        clear_toast(ui);
    }
}

pub(crate) fn pool_feedback(ui: &MainWindow, text: String, warning: bool) {
    ui.set_pool_warning(warning);
    ui.set_pool_feedback(text.into());
}

/// Keep ownership of X11 selections after the initiating popup has closed.
pub(crate) fn with_clipboard<T>(
    f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
) -> Result<T, arboard::Error> {
    thread_local! {static CLIPBOARD:RefCell<Option<arboard::Clipboard>>=const{RefCell::new(None)};}
    CLIPBOARD.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(arboard::Clipboard::new()?);
        }
        f(slot.as_mut().expect("clipboard initialized"))
    })
}
pub(crate) fn write_clipboard_text(text: &str) -> Result<(), String> {
    let result = with_clipboard(|c| c.set_text(text.to_owned()));
    #[cfg(target_os = "linux")]
    if result.is_err() && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return bs_platform::write_wayland_clipboard("text/plain;charset=utf-8", text.as_bytes())
            .map_err(|e| e.to_string());
    }
    result.map_err(|_| "无法写入系统剪贴板".into())
}

#[cfg(test)]
#[path = "tests/file_workspace.rs"]
mod file_workspace;
