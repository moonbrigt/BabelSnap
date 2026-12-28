use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

use crate::history_work::{Queue, Work};
use bs_core::{
    HistoryEntry, HistoryQuery, HistorySourceKind, ModelInstallState, ModelKind, ModuleId,
    NewHistoryEntry,
};
use bs_ocr::RapidOcrStatus;
use bs_platform::diagnostics::{Stage, Trace};
use bs_providers::{
    LocalRuntimeStatus, ModelDownloadError, ModelTestResult, RemoteModelsResult, TranslationRequest,
};
use bs_storage::AppDataPaths;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use zeroize::Zeroizing;

use crate::{
    controller::{AppError, AppResult, AppService, AppSnapshot, GeneralChange, ModelFiles},
    io_work::{IoCommand, IoEvent, IoUpdate, IoWork},
    jobs::LatestJob,
    models::ModelDraft,
    update::{Action as UpdateAction, UpdateEvent, Updates},
};

use crate::selection::{Coordinator, Display, MODULE as SELECTION, Operation, Status};
use crate::{
    capture::Mode as CaptureMode,
    shortcuts::{Config as ShortcutConfig, InputFocus, Registrations, Shortcut, Warning},
};

pub enum Command {
    Selection(Operation),
    Stop,
    Capture(crate::capture::CaptureChange),
    CaptureWork(crate::capture::CaptureWork),
    LaunchCapture(CaptureMode, crate::capture::Launch),
    SetShortcut(Shortcut, String),
    ResetOverlayShortcuts,
    InvalidShortcut(Shortcut),
    RecordShortcut(bool),
    #[cfg(windows)]
    AnnotationFocus(bool, std::sync::mpsc::Sender<bool>),
    Lab(ModuleId, bool),
    General(GeneralChange),
    Bind(ModuleId, BindingChange),
    TestImage(i32, String),
    Translate(i32, TranslationRequest),
    CancelTranslation,
    Io(IoCommand),
    Test(i32, String),
    CancelTest,
    Fetch(i32, ModelDraft),
    Discover(i32, String, Zeroizing<String>),
    CancelLookup,
    SaveModel(ModelDraft),
    RegisterLocal(String, String, Zeroizing<String>, ModelKind, bool),
    RemoveModel(String),
    Download(String, bool),
    CancelDownload,
    ModelFile(String, Option<PathBuf>),
    ImportModel(ModelKind, PathBuf),
    UnloadLocalRuntime,
    History(i32, HistoryQuery),
    DeleteHistory(String),
    ClearHistory,
    SaveText(TranslationOutcome),
    OpenResults,
    OpenPath(PathBuf),
    ExportDiagnostics(crate::developer::Export),
    Update(UpdateAction),
}

pub enum BindingChange {
    Languages(String, String),
    CaptureMode(bs_core::CaptureTranslationMode),
    VisionModel(String),
    Model(ModelKind, Option<String>),
}

#[derive(Clone)]
pub struct TranslationOutcome {
    pub trace: Trace,
    pub entry: NewHistoryEntry,
    pub history_id: Option<String>,
}

pub enum Event {
    Selection(Display),
    TriggerCapture(CaptureMode, crate::capture::Launch),
    ShortcutStatus(Shortcut, Option<bool>, Option<Warning>),
    Snapshot(Box<AppSnapshot>),
    SnapshotUnavailable,
    Translation(i32, AppResult<TranslationOutcome>),
    RestoreIoLanguages(String, String),
    Io(IoEvent),
    Test(i32, AppResult<ModelTestResult>),
    Models(i32, AppResult<RemoteModelsResult>),
    History(i32, AppResult<Vec<HistoryEntry>>),
    Runtime(LocalRuntimeStatus),
    RapidRuntime(RapidOcrStatus),
    Download(String, Option<u8>),
    ModelFilesChanged(&'static str),
    ModelSaved,
    ModelChosen(ModuleId, AppResult<()>),
    Exported(PathBuf),
    DiagnosticsExported(Result<PathBuf, ()>),
    Notice(&'static str),
    LocalRuntimeUnloaded(AppResult<()>),
    Update(UpdateEvent),
    Error(AppError),
}

enum Completion {
    Translation(u64, i32, Trace, AppResult<NewHistoryEntry>),
    Test(u64, i32, AppResult<ModelTestResult>),
    Models(u64, i32, AppResult<RemoteModelsResult>),
    DownloadDone(AppResult<PathBuf>),
    Unloaded(AppResult<()>),
}

pub struct AppController<F> {
    service: Arc<AppService>,
    publish: F,
    completed: UnboundedSender<Completion>,
    io_completed: UnboundedSender<IoUpdate>,
    io: IoWork,
    diagnostics_export: Option<tokio::task::JoinHandle<Result<PathBuf, ()>>>,
    capture_scopes: BTreeMap<ModuleId, CancellationToken>,
    capture_changed: BTreeMap<ModuleId, std::time::Instant>,
    selection: Coordinator,
    shortcuts: Registrations,
    shortcut_sender: UnboundedSender<Command>,
    rejected_shortcut: Option<(Shortcut, Warning)>,
    translation: LatestJob,
    test: LatestJob,
    lookup: LatestJob,
    downloading: Option<String>,
    download_percent: Option<u8>,
    history: Option<(i32, HistoryQuery)>,
    last_runtime: Option<LocalRuntimeStatus>,
    last_model_files: Option<ModelFiles>,
    snapshot_revision: u64,
    snapshot_unavailable: bool,
    routes: BTreeMap<ModuleId, crate::controller::ModuleRoute>,
    updates: Updates,
}

impl<F: Fn(Event) + Send + 'static> AppController<F> {
    pub fn spawn(
        paths: AppDataPaths,
        publish: F,
    ) -> std::io::Result<(UnboundedSender<Command>, std::thread::JoinHandle<()>)> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let thread = std::thread::Builder::new()
            .name("babelsnap-controller".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    publish(Event::Error(AppError::Message("runtime-init")));
                    return;
                };
                match AppService::open(paths) {
                    Ok(service) => {
                        runtime.block_on(Self::run(Arc::new(service), receiver, true, publish))
                    }
                    Err(error) => {
                        error.diagnose(Trace::start(), Stage::Configuration);
                        publish(Event::Error(error));
                    }
                }
                runtime.shutdown_timeout(Duration::from_millis(250));
            })?;
        Ok((sender, thread))
    }

    pub(crate) async fn run(
        service: Arc<AppService>,
        mut receiver: UnboundedReceiver<Command>,
        listen: bool,
        publish: F,
    ) {
        let (completed, mut completions) = mpsc::unbounded_channel();
        let (io_completed, mut io_updates) = mpsc::unbounded_channel();
        let (selection_tx, mut selection_rx) = mpsc::unbounded_channel();
        let (shortcut_sender, mut shortcut_rx) = mpsc::unbounded_channel();
        let (update_tx, mut update_rx) = mpsc::unbounded_channel();
        let (mut history_updates, writer) = Queue::start(&service);
        let mut controller = Self {
            selection: Coordinator::new(selection_tx, listen),
            shortcuts: Registrations::new(listen),
            shortcut_sender,
            rejected_shortcut: None,
            service,
            publish,
            completed,
            io_completed,
            io: IoWork::default(),
            diagnostics_export: None,
            capture_scopes: BTreeMap::new(),
            capture_changed: BTreeMap::new(),
            translation: LatestJob::default(),
            test: LatestJob::default(),
            lookup: LatestJob::default(),
            downloading: None,
            download_percent: None,
            history: None,
            last_runtime: None,
            last_model_files: None,
            snapshot_revision: 0,
            snapshot_unavailable: false,
            routes: BTreeMap::new(),
            updates: Updates::new(update_tx),
        };
        if let Err(error) = controller
            .service
            .settings
            .labs()
            .map_err(AppError::from)
            .and_then(|labs| {
                controller
                    .service
                    .configure_diagnostics(labs.is_enabled(ModuleId::Developer))
            })
        {
            (controller.publish)(Event::Error(error));
        }
        controller.refresh();
        if let Err(error) = controller.sync_shortcuts() {
            (controller.publish)(Event::Error(error));
        }
        if listen {
            let service = controller.service.clone();
            // Construct the shared clients off the controller and UI threads.
            // Client construction does not connect to any provider.
            tokio::task::spawn_blocking(move || {
                let _ = service.translation_http();
            });
            controller
                .updates
                .recover(&controller.service, &controller.publish);
        }
        controller.sync_selection();
        let mut progress = controller.service.downloads.subscribe();
        let mut rapid = controller.service.rapid_ocr.subscribe();
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        // Startup already inspected the files. Never replay missed disk polls.
        ticker.reset();
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        controller.publish_runtime();
        let mut file_poll = tokio::task::JoinSet::new();
        let mut update_schedule = Updates::schedule();
        loop {
            tokio::select! {
                biased;
                command = receiver.recv() => {
                    let Some(command) = command else { break; };
                    if matches!(command, Command::Stop) { break; }
                    if let Err(error) = controller.handle(command).await {
                        (controller.publish)(Event::Error(error));
                    }
                }
                Some(command) = shortcut_rx.recv() => {
                    if let Err(error) = controller.handle(command).await {
                        (controller.publish)(Event::Error(error));
                    }
                }
                Some(update) = selection_rx.recv() => {
                    if controller.routes.is_empty() { continue; }
                    let emit=|d|(controller.publish)(Event::Selection(d));
                    if let Err(error) = controller.selection.update(update,&controller.service,&emit) {
                        error.diagnose(Trace::start(), Stage::SelectionUpdate);
                        emit(Display::Failed(controller.selection.session_id(),"selection-service-failed",false));
                    }
                }
                Some(update) = history_updates.recv() => {
                    match update {
                        Ok(event) => {
                            if !matches!(event, Some(Event::History(..))) {
                                controller.refresh_history();
                            }
                            if let Some(event) = event { (controller.publish)(event); }
                        }
                        Err(error) => (controller.publish)(Event::Error(error)),
                    }
                }
                Some(completion) = completions.recv() => controller.complete(completion),
                result = async { controller.diagnostics_export.as_mut().expect("active export").await },
                    if controller.diagnostics_export.is_some() => {
                    controller.diagnostics_export = None;
                    (controller.publish)(Event::DiagnosticsExported(result.unwrap_or(Err(()))));
                }
                Some(completion) = io_updates.recv() => controller.complete_io(completion),
                Some(message) = update_rx.recv() => {
                    controller.updates.complete(message, &controller.service, &controller.publish);
                }
                _ = update_schedule.tick() => {
                    controller.updates.check(false, &controller.service, &controller.publish);
                }
                Ok(progress) = progress.recv() => {
                    if controller.downloading.as_ref() == Some(&progress.model_id)
                        && progress.state == ModelInstallState::Downloading
                        && controller.download_percent != progress.percent
                    {
                        controller.download_percent = progress.percent;
                        (controller.publish)(Event::Download(progress.model_id, progress.percent));
                    }
                }
                Ok(()) = rapid.changed() => (controller.publish)(Event::RapidRuntime(rapid.borrow_and_update().clone())),
                _ = ticker.tick() => {
                    controller.publish_runtime();
                    if controller.routes.is_empty() {
                        controller.refresh();
                    } else if file_poll.is_empty() {
                        let service = controller.service.clone();
                        let revision = controller.snapshot_revision;
                        file_poll.spawn_blocking(move || (revision, service.model_files()));
                    }
                }
                Some(result) = file_poll.join_next(), if !file_poll.is_empty() => {
                    let (revision, scan) = result.expect("model file inspection failed");
                    // A command may have published a newer snapshot during the scan.
                    if revision == controller.snapshot_revision {
                        controller.finish_file_poll(scan);
                    }
                }
            }
        }
        let shutdown = Trace::start();
        shutdown.outcome(
            Stage::Shutdown,
            bs_platform::diagnostics::ErrorCode::Started,
        );
        controller.updates.shutdown().await;
        crate::capture::invalidate_silent_ocr();
        #[cfg(windows)]
        for module in [ModuleId::Capture, ModuleId::SilentOcr] {
            crate::capture::cancel_session(module);
        }
        for scope in controller.capture_scopes.values() {
            scope.cancel();
        }
        controller.selection.shutdown().await;
        controller.translation.cancel();
        controller.io.shutdown().await;
        controller.service.history_queue().shutdown(writer).await;
        controller.test.cancel();
        if let Some(id) = &controller.downloading {
            controller.service.downloads.cancel_and_wait(id).await;
        }
        controller.lookup.cancel();
        controller.service.rapid_ocr.unload().await;
        if let Some(network) = controller.service.current_network() {
            let _ = network
                .runtime
                .unload()
                .await
                .inspect_err(|e| shutdown.outcome(Stage::ModelStop, e.diagnostic_code()));
        }
        // A confirmed Save As must finish publishing before the runtime shuts down.
        if let Some(export) = controller.diagnostics_export {
            let _ = export.await;
        }
        shutdown.outcome(Stage::Shutdown, bs_platform::diagnostics::ErrorCode::Ok);
    }

    fn sync_selection(&mut self) {
        (self.publish)(Event::Selection(Display::Close));
        let status = self
            .selection
            .sync(&self.service)
            .unwrap_or(Status::Notice("selection-service-failed"));
        (self.publish)(Event::Selection(Display::Status(status)));
    }
    fn sync_shortcuts(&mut self) -> AppResult<()> {
        let config = ShortcutConfig::load(&self.service.settings)?;
        self.shortcuts.sync(
            &config,
            &self.shortcut_sender,
            |shortcut, registered, warning| {
                (self.publish)(Event::ShortcutStatus(shortcut, Some(registered), warning));
            },
        );
        Ok(())
    }

    fn shortcut_focus(&mut self, focus: InputFocus) -> AppResult<()> {
        if !self.shortcuts.set_focus(focus) {
            return Ok(());
        }
        let recording = self.shortcuts.suspended();
        let config = ShortcutConfig::load(&self.service.settings)?;
        if recording {
            self.sync_shortcuts()?;
        } else {
            self.shortcuts
                .restore_registered(&config, &self.shortcut_sender);
        }
        let selection =
            if (recording && config.selection_active()) || self.shortcuts.selection_suspended {
                self.shortcuts.selection_suspended = recording;
                self.selection
                    .operation(Operation::Recording(recording), &self.service, &|d| {
                        (self.publish)(Event::Selection(d))
                    })
                    .map(|_| ())
            } else {
                Ok(())
            };
        if !recording {
            self.sync_shortcuts()?;
        }
        selection?;
        if !recording && let Some((shortcut, warning)) = self.rejected_shortcut.take() {
            (self.publish)(Event::ShortcutStatus(shortcut, None, Some(warning)));
        }
        Ok(())
    }

    fn set_shortcut(&mut self, shortcut: Shortcut, key: String) -> AppResult<()> {
        let mut config = ShortcutConfig::load(&self.service.settings)?;
        if let Err(warning) = self.shortcuts.probe(&config, shortcut, &key) {
            self.reject_shortcut(shortcut, warning);
            return Ok(());
        }
        let store = &self.service.settings;
        match shortcut {
            Shortcut::Capture => {
                config.capture.hotkey = key;
                store.save_capture(&config.capture)?;
            }
            Shortcut::Overlay(i) => {
                config
                    .capture
                    .overlay_shortcuts
                    .insert(bs_capture::overlay_ui::COMMANDS[i].id.into(), key);
                store.save_capture(&config.capture)?;
                (self.publish)(Event::ShortcutStatus(shortcut, None, None));
                self.refresh();
                return Ok(());
            }
            Shortcut::SilentOcr => {
                config.general.silent_ocr_hotkey = (!key.is_empty()).then_some(key);
                store.save_general(&config.general)?;
            }
            Shortcut::Selection => {
                self.selection.operation(
                    Operation::Change(crate::selection::Change::Hotkey(key)),
                    &self.service,
                    &|d| (self.publish)(Event::Selection(d)),
                )?;
            }
        }
        self.sync_shortcuts()?;
        self.refresh();
        Ok(())
    }

    fn reject_shortcut(&mut self, shortcut: Shortcut, warning: Warning) {
        use bs_platform::diagnostics::ErrorCode;
        Trace::start().outcome(
            Stage::ShortcutProbe,
            match &warning {
                Warning::Duplicate(_)
                | Warning::Registration(_, bs_platform::PlatformError::HotkeyConflict) => {
                    ErrorCode::Conflict
                }
                Warning::Invalid => ErrorCode::Validation,
                Warning::Registration(..) => ErrorCode::Unavailable,
            },
        );
        if self.shortcuts.suspended() {
            self.rejected_shortcut = Some((shortcut, warning));
        } else {
            (self.publish)(Event::ShortcutStatus(shortcut, None, Some(warning)));
        }
    }
    async fn handle(&mut self, command: Command) -> AppResult<()> {
        let service = &self.service;
        match command {
            Command::Stop => unreachable!("stop commands are handled by the command loop"),
            Command::Selection(_) if self.routes.is_empty() => {
                return Err(AppError::Message("settings-unavailable"));
            }
            Command::Selection(op) => {
                let popup_switch = matches!(op, Operation::Retry(_, _, Some(_)));
                if self
                    .selection
                    .operation(op, service, &|d| (self.publish)(Event::Selection(d)))?
                {
                    // A successful explicit popup switch already started a new
                    // generation of this session against the requested model.
                    if popup_switch {
                        self.routes.remove(&ModuleId::SelectionTranslate);
                    }
                    self.refresh();
                }
            }
            Command::Capture(crate::capture::CaptureChange::TriggerNow) => {
                if service.settings.labs()?.is_enabled(ModuleId::Capture) {
                    (self.publish)(Event::TriggerCapture(
                        CaptureMode::Normal,
                        crate::capture::Launch::default(),
                    ));
                }
            }
            Command::LaunchCapture(mode, trace) => {
                if !self.shortcuts.suspended() && service.settings.labs()?.is_enabled(mode.module())
                {
                    (self.publish)(Event::TriggerCapture(mode, trace));
                }
            }
            Command::SetShortcut(shortcut, key) => self.set_shortcut(shortcut, key)?,
            Command::ResetOverlayShortcuts => {
                let mut capture = service.settings.capture()?;
                for cmd in bs_capture::overlay_ui::COMMANDS.iter() {
                    capture.overlay_shortcuts.remove(cmd.id);
                }
                // Explicit default wins over the read-only legacy pin value on every restart.
                if capture.quick_pin_hotkey.is_some() {
                    let pin = bs_capture::overlay_ui::COMMANDS
                        .iter()
                        .find(|cmd| cmd.id == "pin")
                        .expect("pin action");
                    capture
                        .overlay_shortcuts
                        .insert(pin.id.into(), pin.default.into());
                }
                service.settings.save_capture(&capture)?;
                (self.publish)(Event::ShortcutStatus(Shortcut::Overlay(0), None, None));
                self.refresh();
            }
            Command::InvalidShortcut(shortcut) => self.reject_shortcut(shortcut, Warning::Invalid),
            Command::RecordShortcut(recording) => {
                self.shortcut_focus(InputFocus::Recorder(recording))?
            }
            #[cfg(windows)]
            Command::AnnotationFocus(active, reply) => {
                let result = self.shortcut_focus(InputFocus::Annotation(active));
                let _ = reply.send(result.is_ok());
                result?;
            }
            Command::Capture(change) => {
                service.update_capture(change)?;
                self.refresh();
            }
            Command::CaptureWork(work) => {
                if !work.is_current() {
                    return Ok(());
                }
                let module = work.module();
                if self.routes.is_empty() {
                    work.changed();
                } else if !service.settings.labs()?.is_enabled(module) {
                    work.disabled();
                } else if work.expired(self.capture_changed.get(&module)) {
                    work.changed();
                } else {
                    // All silent captures share the clipboard. Other windows can
                    // operate independently until their parent feature is disabled.
                    if module == ModuleId::SilentOcr
                        && let Some(previous) = self.capture_scopes.remove(&module)
                    {
                        previous.cancel();
                    }
                    let scope = self.capture_scopes.entry(module).or_default();
                    work.start(service.clone(), scope.clone());
                }
            }
            Command::Lab(module, enabled) => {
                let result = service.set_lab(module, enabled);
                if result.is_ok() && !enabled {
                    #[cfg(windows)]
                    crate::capture::cancel_session(module);
                    self.invalidate_capture(module);
                }
                if matches!(module, ModuleId::Capture | ModuleId::SilentOcr) && result.is_ok() {
                    self.sync_shortcuts()?;
                }
                if module == ModuleId::IoTranslate && !enabled && result.is_ok() {
                    self.translation.cancel();
                    self.io.cancel_all();
                }
                if module == SELECTION && result.is_ok() {
                    self.sync_selection();
                }
                self.refresh();
                result?;
            }
            Command::General(change) => {
                let update_preference = matches!(change, GeneralChange::AutoCheckUpdates(_));
                let result = service.update_general(change).await;
                self.refresh();
                result?;
                if update_preference {
                    self.updates.badge(&self.service, &self.publish);
                }
            }
            Command::Bind(module, change) => {
                let choosing = matches!(
                    change,
                    BindingChange::Model(..) | BindingChange::VisionModel(_)
                );
                let result = self.bind(module, change).and_then(|_| {
                    if self.routes.is_empty() {
                        Err(AppError::Message("settings-unavailable"))
                    } else {
                        Ok(())
                    }
                });
                if choosing {
                    (self.publish)(Event::ModelChosen(module, result));
                } else {
                    result?;
                }
            }
            Command::Translate(ticket, request) => self.translate(ticket, request),
            Command::CancelTranslation => self.translation.cancel(),
            Command::Io(command) => {
                let submission = match command {
                    IoCommand::TranslateImage(..) => Some(Stage::ImagePipeline),
                    IoCommand::SubmitDocument(..) => Some(Stage::DocumentSubmit),
                    _ => None,
                };
                if let Some(stage) = submission
                    && (self.routes.is_empty()
                        || !service
                            .settings
                            .labs()
                            .map_err(AppError::from)
                            .inspect_err(|error| error.diagnose(Trace::start(), stage))?
                            .is_enabled(ModuleId::IoTranslate))
                {
                    let error = AppError::Message(if self.routes.is_empty() {
                        "settings-unavailable"
                    } else {
                        "module-disabled"
                    });
                    // A rejected submission never reaches the worker's trace.
                    error.diagnose(Trace::start(), stage);
                    let event = match command {
                        IoCommand::TranslateImage(ticket, ..) => IoEvent::Image(ticket, Err(error)),
                        IoCommand::SubmitDocument(ticket, ..) => {
                            IoEvent::Document(ticket, Err(error))
                        }
                        _ => unreachable!(),
                    };
                    (self.publish)(Event::Io(event));
                } else {
                    self.io.handle(command, service, self.io_completed.clone());
                }
            }
            Command::Test(ticket, id) => self.test(ticket, id, false),
            Command::TestImage(ticket, id) => self.test(ticket, id, true),
            Command::CancelTest => self.test.cancel(),
            Command::Fetch(ticket, draft) => {
                let service = service.clone();
                let completed = self.completed.clone();
                self.lookup.start(move |generation| async move {
                    let result = service.fetch_remote_models(draft).await;
                    let _ = completed.send(Completion::Models(generation, ticket, result));
                });
            }
            Command::Discover(ticket, base, key) => {
                let service = service.clone();
                let completed = self.completed.clone();
                self.lookup.start(move |generation| async move {
                    let result = service.discover_local_models(&base, &key).await;
                    let _ = completed.send(Completion::Models(generation, ticket, result));
                });
            }
            Command::CancelLookup => self.lookup.cancel(),
            Command::SaveModel(draft) => {
                service.save_model(draft)?;
                self.refresh();
                (self.publish)(Event::ModelSaved);
            }
            Command::RegisterLocal(base, name, key, kind, image) => {
                service.register_local_model(&base, &name, key, kind, image)?;
                self.refresh();
                (self.publish)(Event::ModelSaved);
            }
            Command::RemoveModel(id) => {
                service.delete_model(&id).await?;
                self.refresh();
                (self.publish)(Event::Notice("model-removed"));
            }
            Command::Download(id, mirror) => self.download(id, mirror)?,
            Command::CancelDownload => {
                if let Some(id) = &self.downloading {
                    service.downloads.cancel(id);
                }
            }
            Command::ModelFile(id, path) => {
                if self.downloading.as_ref() == Some(&id) {
                    return Err(AppError::Message("download-busy"));
                }
                let result = if let Some(path) = path {
                    service.set_model_file(&id, &path).await.map(|ready| {
                        if ready {
                            "rapid-activated"
                        } else {
                            "model-saved"
                        }
                    })
                } else {
                    service.delete_model(&id).await.map(|()| "model-removed")
                };
                self.refresh();
                (self.publish)(Event::ModelFilesChanged(result?));
            }
            Command::ImportModel(kind, path) => {
                let ready = service.import_model_file(kind, &path).await?;
                self.refresh();
                (self.publish)(Event::ModelSaved);
                if ready {
                    (self.publish)(Event::Notice("rapid-activated"));
                }
            }
            Command::UnloadLocalRuntime => {
                let service = service.clone();
                let completed = self.completed.clone();
                tokio::spawn(async move {
                    let result = if let Some(network) = service.current_network() {
                        let (result, ()) =
                            tokio::join!(network.runtime.unload(), network.ocr.unload_local());
                        result.map_err(Into::into)
                    } else {
                        service.rapid_ocr.unload().await;
                        Ok(())
                    };
                    let _ = completed.send(Completion::Unloaded(result));
                });
            }
            Command::History(ticket, query) => {
                self.history = Some((ticket, query));
                self.refresh_history();
            }
            Command::DeleteHistory(id) => service.history_queue().submit(Work::Delete(id))?,
            Command::ClearHistory => service.history_queue().submit(Work::Clear)?,
            Command::SaveText(outcome) => service.history_queue().submit(Work::Export(
                outcome,
                service.settings.general()?.results_directory,
            ))?,
            Command::OpenResults => service.open_results_directory()?,
            Command::OpenPath(path) => AppService::open_path_in_os(&path)?,
            Command::ExportDiagnostics(export) => {
                self.diagnostics_export
                    .get_or_insert_with(|| tokio::task::spawn_blocking(move || export.save()));
            }
            Command::Update(action) => self.updates.action(action, service, &self.publish)?,
        }
        Ok(())
    }

    fn bind(&mut self, module: ModuleId, change: BindingChange) -> AppResult<()> {
        let service = &self.service;
        let mut binding = service.binding(module)?;
        let confirm = match change {
            BindingChange::Languages(source, target) => {
                binding.source_language = source;
                binding.target_language = target;
                None
            }
            BindingChange::CaptureMode(mode) if module == ModuleId::Capture => {
                binding.capture_mode = mode;
                None
            }
            BindingChange::VisionModel(id)
                if module == ModuleId::Capture
                    && binding.capture_mode == bs_core::CaptureTranslationMode::Vision =>
            {
                let snapshot = service.snapshot()?;
                let asset = snapshot.pool.asset(&id)?;
                if !snapshot.model_ready(asset)
                    || bs_core::ProviderRegistry::vision_support(asset).is_err()
                    || snapshot.unconfirmed_translation_modules.contains(&module)
                {
                    return Err(AppError::Message("vision-unavailable"));
                }
                binding.vision_model_id = Some(id);
                None
            }
            BindingChange::CaptureMode(_)
            | BindingChange::VisionModel(_)
            | BindingChange::Model(_, None) => {
                return Err(bs_core::CoreError::InvalidBinding.into());
            }
            BindingChange::Model(ModelKind::Translation, id) => {
                if binding.capture_mode == bs_core::CaptureTranslationMode::Vision {
                    return Err(bs_core::CoreError::InvalidBinding.into());
                }
                binding.translation_model_id = id;
                Some(ModelKind::Translation)
            }
            BindingChange::Model(ModelKind::Ocr, id) => {
                binding.ocr_model_id = id;
                binding.allow_native_fallback = false;
                Some(ModelKind::Ocr)
            }
        };
        let languages = (module == ModuleId::IoTranslate && confirm.is_none()).then(|| {
            (
                binding.source_language.clone(),
                binding.target_language.clone(),
            )
        });
        let result = service.select_module_binding_confirming(binding, confirm);
        // Commit a pending text swap before the new snapshot clears the old result.
        if let Some((source, target)) = &languages {
            (self.publish)(Event::Io(IoEvent::LanguagesSaved(
                source.clone(),
                target.clone(),
                result.is_ok(),
            )));
        }
        self.refresh();
        if result.is_err()
            && let Some((source, target)) = languages
        {
            (self.publish)(Event::RestoreIoLanguages(source, target));
        }
        result
    }

    fn translate(&self, ticket: i32, request: TranslationRequest) {
        let service = self.service.clone();
        let completed = self.completed.clone();
        let module = request.module_id.unwrap_or(ModuleId::IoTranslate);
        let submitted = if self.routes.is_empty() {
            Err(AppError::Message("settings-unavailable"))
        } else {
            service.submitted_text(module, request.model_id.as_deref())
        };
        self.translation.start(move |generation| async move {
            let trace = Trace::start();
            let result = match submitted {
                Ok((model, _)) => translate(&service, request, trace, &model).await,
                Err(error) => Err(error),
            };
            if let Err(error) = &result {
                error.diagnose(trace, Stage::WindowResponse);
            }
            let _ = completed.send(Completion::Translation(generation, ticket, trace, result));
        });
    }

    fn test(&self, ticket: i32, id: String, image: bool) {
        let service = self.service.clone();
        let completed = self.completed.clone();
        self.test.start(move |generation| async move {
            let result = if image {
                service.test_image_input(&id).await
            } else {
                service.test_connection(&id).await
            };
            let _ = completed.send(Completion::Test(generation, ticket, result));
        });
    }

    fn download(&mut self, id: String, mirror: bool) -> AppResult<()> {
        if self.downloading.is_some() {
            return Err(AppError::Message("download-busy"));
        }
        let job = self
            .service
            .downloads
            .start_download(&id, mirror)
            .inspect_err(|e| {
                Trace::start().outcome(Stage::ModelDownload, e.diagnostic_code());
            })?;
        let completed = self.completed.clone();
        self.downloading = Some(id.clone());
        self.download_percent = None;
        (self.publish)(Event::Download(id, None));
        self.refresh();
        tokio::spawn(async move {
            let result = job
                .await
                .map_err(|_| AppError::Message("download-network"))
                .and_then(|result| result.map_err(AppError::from));
            let _ = completed.send(Completion::DownloadDone(result));
        });
        Ok(())
    }

    fn complete(&mut self, completion: Completion) {
        let event = match completion {
            Completion::Translation(generation, ticket, trace, result)
                if self.translation.accepts(generation) =>
            {
                let result = result.map(|entry| {
                    let history_id = self.service.enqueue_history_traced(entry.clone(), trace);
                    TranslationOutcome {
                        entry,
                        history_id,
                        trace,
                    }
                });
                (self.publish)(Event::Translation(ticket, result));
                return;
            }
            Completion::Test(generation, ticket, result) if self.test.accepts(generation) => {
                self.refresh();
                Event::Test(ticket, result)
            }
            Completion::Models(generation, ticket, result) if self.lookup.accepts(generation) => {
                Event::Models(ticket, result)
            }
            Completion::DownloadDone(result) => {
                let id = self.downloading.take();
                let ready = result.map(|_| {
                    id.as_deref()
                        .is_some_and(|id| self.service.rapid_package_ready(id))
                });
                (self.publish)(Event::Download(String::new(), None));
                self.refresh();
                match ready {
                    Ok(true) => Event::Notice("rapid-activated"),
                    Ok(false) => Event::Notice("model-downloaded"),
                    Err(AppError::Download(ModelDownloadError::Cancelled)) => {
                        Event::Notice("download-cancelled")
                    }
                    Err(error) => Event::Error(error),
                }
            }
            Completion::Unloaded(result) => {
                self.publish_runtime();
                Event::LocalRuntimeUnloaded(result)
            }
            _ => return,
        };
        (self.publish)(event);
    }

    fn invalidate_capture(&mut self, module: ModuleId) {
        self.capture_changed
            .insert(module, std::time::Instant::now());
        // The crop may still be materializing or its response may already
        // be in the UI queue. Cancelling a running worker alone misses both.
        if module == ModuleId::SilentOcr {
            crate::capture::invalidate_silent_ocr();
        }
        if let Some(scope) = self.capture_scopes.remove(&module) {
            scope.cancel();
        }
    }

    fn refresh(&mut self) {
        self.apply_snapshot(self.service.snapshot());
    }

    fn finish_file_poll(&mut self, scan: AppResult<(bs_core::ModelPoolState, ModelFiles)>) {
        let snapshot = scan.and_then(|(pool, files)| {
            if self.last_model_files.as_ref() == Some(&files) {
                return Ok(None);
            }
            // Downloads can change the pool independently of the command loop.
            if self.service.settings.pool()? != pool {
                return Ok(None);
            }
            self.service.snapshot_with_files(pool, files).map(Some)
        });
        if let Some(snapshot) = snapshot.transpose() {
            self.apply_snapshot(snapshot);
        }
    }

    fn apply_snapshot(&mut self, snapshot: AppResult<AppSnapshot>) {
        self.snapshot_revision = self.snapshot_revision.wrapping_add(1);
        let event = match snapshot {
            Ok(snapshot) => {
                if std::mem::take(&mut self.snapshot_unavailable) {
                    // A pin or overlay may have started preparing pixels during
                    // the outage, before the restored recipient became known.
                    self.invalidate_pending_routes();
                }
                for module in [
                    ModuleId::IoTranslate,
                    ModuleId::Capture,
                    ModuleId::SilentOcr,
                    ModuleId::SelectionTranslate,
                ] {
                    let route = snapshot.module_route(module);
                    if let Some(old) = self.routes.get(&module)
                        && *old != route
                    {
                        let text_changed = old.text != route.text;
                        self.invalidate_capture(module);
                        if module == ModuleId::SelectionTranslate && text_changed {
                            self.selection.route_changed();
                            (self.publish)(Event::Selection(Display::Close));
                        }
                        if module == ModuleId::IoTranslate {
                            if text_changed {
                                self.translation.cancel();
                            }
                            self.io.route_changed();
                        }
                    }
                    self.routes.insert(module, route);
                }
                self.last_model_files = Some(snapshot.model_files.clone());
                Event::Snapshot(Box::new(snapshot))
            }
            Err(error) => {
                if std::mem::replace(&mut self.snapshot_unavailable, true) {
                    return;
                }
                error.diagnose(Trace::start(), Stage::Configuration);
                self.routes.clear();
                (self.publish)(Event::SnapshotUnavailable);
                self.invalidate_pending_routes();
                Event::Error(error)
            }
        };
        (self.publish)(event);
    }

    fn invalidate_pending_routes(&mut self) {
        for module in [
            ModuleId::Capture,
            ModuleId::IoTranslate,
            ModuleId::SilentOcr,
        ] {
            self.invalidate_capture(module);
        }
        self.translation.cancel();
        self.io.route_changed();
        self.selection.route_changed();
        (self.publish)(Event::Selection(Display::Close));
    }

    fn complete_io(&mut self, update: IoUpdate) {
        match update {
            IoUpdate::Image(ticket, target, stem, trace, result)
                if self.io.finish_image(ticket) =>
            {
                let result = result.map(|result| {
                    Box::new(self.service.finish_image(*result, target, stem, trace))
                });
                (self.publish)(Event::Io(IoEvent::Image(ticket, result)));
            }
            IoUpdate::Image(..) => {}
            IoUpdate::Document(ticket, state) => {
                if !state.as_ref().is_ok_and(|state| !state.stage.is_terminal()) {
                    self.io.finish_document(ticket);
                    self.refresh_history();
                }
                (self.publish)(Event::Io(IoEvent::Document(ticket, state)));
            }
            IoUpdate::Saved(result) => {
                self.refresh_history();
                (self.publish)(match result {
                    Ok(path) => Event::Exported(path),
                    Err(error) => Event::Error(error),
                });
            }
        }
    }

    fn refresh_history(&self) {
        if let Some((ticket, query)) = &self.history
            && let Err(error) = self.service.enqueue_search(*ticket, query.clone())
        {
            (self.publish)(Event::History(*ticket, Err(error)));
        }
    }

    fn publish_runtime(&mut self) {
        if let Some(network) = self.service.current_network() {
            let status = network.runtime.subscribe().borrow().clone();
            if self.last_runtime.as_ref() != Some(&status) {
                self.last_runtime = Some(status.clone());
                (self.publish)(Event::Runtime(status));
            }
        }
    }
}

async fn translate(
    service: &AppService,
    request: TranslationRequest,
    trace: Trace,
    model: &bs_core::ModelAsset,
) -> AppResult<NewHistoryEntry> {
    let module = request.module_id.unwrap_or(ModuleId::IoTranslate);
    if !service.settings.labs()?.is_enabled(module) {
        return Err(AppError::Message("module-disabled"));
    }
    // Fail locally on recovery before initializing a network client, then let the router check again.
    service.settings.pool_for_translation(module)?;
    let network = service.network()?;
    trace.step(Stage::WindowRequest);
    let result =
        bs_providers::with_trace(trace, network.router.translate_with_model(&request, model)).await;
    trace.step(Stage::WindowResponse);
    let result = result?;
    Ok(NewHistoryEntry {
        source_kind: HistorySourceKind::IoText,
        source_app: None,
        source_language: result.detected_source_language,
        target_language: result.target_language,
        source_text: request.text,
        translated_text: result.translated_text,
        translation_model: result.model_name,
        ocr_engine_name: None,
        latency_ms: result.latency_ms.try_into().unwrap_or(i64::MAX),
        result_file_path: None,
    })
}
