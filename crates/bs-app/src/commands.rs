use std::{path::PathBuf, sync::Arc, time::Duration};

use bs_core::{
    HistoryEntry, HistoryQuery, HistorySourceKind, ModelInstallState, ModelKind, ModuleId,
    NewHistoryEntry,
};
use bs_ocr::RapidOcrStatus;
use bs_providers::{
    LocalRuntimeStatus, ModelDownloadError, ModelTestResult, RemoteModelsResult,
    TranslationRequest, UpdateCheckOutcome,
};
use bs_storage::AppDataPaths;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use zeroize::Zeroizing;

use crate::{
    controller::{AppError, AppResult, AppService, AppSnapshot, GeneralChange, ModelFiles},
    io_work::{IoCommand, IoEvent, IoUpdate, IoWork},
    jobs::LatestJob,
    models::ModelDraft,
};

use crate::selection::{Coordinator, Display, MODULE as SELECTION, Operation, Status};

pub enum Command {
    Selection(Operation),
    Stop,
    Capture(crate::capture::CaptureChange),
    CaptureWork(crate::capture::CaptureWork),
    Lab(ModuleId, bool),
    General(GeneralChange),
    Bind(ModuleId, BindingChange),
    Translate(i32, TranslationRequest),
    CancelTranslation,
    Io(IoCommand),
    Test(i32, String),
    CancelTest,
    Fetch(i32, ModelDraft),
    Discover(i32, String, Zeroizing<String>),
    CancelLookup,
    SaveModel(ModelDraft),
    RegisterLocal(String, String, Zeroizing<String>, ModelKind),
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
    CheckUpdate,
    OpenUpdateUrl(String),
}

pub enum BindingChange {
    Languages(String, String),
    Model(ModelKind, String),
}

#[derive(Clone)]
pub struct TranslationOutcome {
    pub entry: NewHistoryEntry,
    pub history_id: Option<String>,
}

pub enum Event {
    Selection(Display),
    TriggerCapture,
    Snapshot(Box<AppSnapshot>),
    Translation(i32, AppResult<TranslationOutcome>),
    Io(IoEvent),
    Test(i32, AppResult<ModelTestResult>),
    Models(i32, AppResult<RemoteModelsResult>),
    History(i32, AppResult<Vec<HistoryEntry>>),
    Runtime(LocalRuntimeStatus),
    RapidRuntime(RapidOcrStatus),
    Download(String, Option<u8>),
    ModelFilesChanged(&'static str),
    ModelSaved,
    Exported(PathBuf),
    Notice(&'static str),
    LocalRuntimeUnloaded(AppResult<()>),
    UpdateChecked(UpdateCheckOutcome),
    Error(AppError),
}

enum Completion {
    Translation(u64, i32, AppResult<NewHistoryEntry>),
    Test(u64, i32, AppResult<ModelTestResult>),
    Models(u64, i32, AppResult<RemoteModelsResult>),
    DownloadDone(AppResult<PathBuf>),
    Unloaded(AppResult<()>),
    UpdateChecked(UpdateCheckOutcome),
}

pub struct AppController<F> {
    service: Arc<AppService>,
    publish: F,
    completed: UnboundedSender<Completion>,
    io_completed: UnboundedSender<IoUpdate>,
    io: IoWork,
    selection: Coordinator,
    translation: LatestJob,
    test: LatestJob,
    lookup: LatestJob,
    downloading: Option<String>,
    download_percent: Option<u8>,
    history: Option<(i32, HistoryQuery)>,
    last_runtime: Option<LocalRuntimeStatus>,
    last_model_files: Option<ModelFiles>,
    checking_update: bool,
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
                    Err(error) => publish(Event::Error(error)),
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
        let mut controller = Self {
            selection: Coordinator::new(selection_tx, listen),
            service,
            publish,
            completed,
            io_completed,
            io: IoWork::default(),
            translation: LatestJob::default(),
            test: LatestJob::default(),
            lookup: LatestJob::default(),
            downloading: None,
            download_percent: None,
            history: None,
            last_runtime: None,
            last_model_files: None,
            checking_update: false,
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
        controller.sync_selection();
        let mut progress = controller.service.downloads.subscribe();
        let mut rapid = controller.service.rapid_ocr.subscribe();
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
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
                Some(update) = selection_rx.recv() => {
                    let emit=|d|(controller.publish)(Event::Selection(d));
                    match controller.selection.update(update,&controller.service,&emit){
                        Ok(true)=>controller.refresh_history(),
                        Err(_)=>emit(Display::Failed(controller.selection.session_id(),"selection-service-failed",false)),
                        _=>{}
                    }
                }
                Some(completion) = completions.recv() => controller.complete(completion),
                Some(completion) = io_updates.recv() => controller.complete_io(completion),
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
                    if let Ok(current) = controller.service.model_files()
                        && controller.last_model_files.as_ref() != Some(&current)
                    {
                        controller.refresh();
                    }
                }
            }
        }
        controller.selection.shutdown().await;
        controller.translation.cancel();
        controller.io.shutdown().await;
        controller.test.cancel();
        if let Some(id) = &controller.downloading {
            controller.service.downloads.cancel_and_wait(id).await;
        }
        controller.lookup.cancel();
        controller.service.rapid_ocr.unload().await;
        if let Some(network) = controller.service.current_network() {
            let _ = network.runtime.unload().await;
        }
    }

    fn sync_selection(&mut self) {
        (self.publish)(Event::Selection(Display::Close));
        let status = self
            .selection
            .sync(&self.service)
            .unwrap_or(Status::Notice("selection-service-failed"));
        (self.publish)(Event::Selection(Display::Status(status)));
    }
    async fn handle(&mut self, command: Command) -> AppResult<()> {
        let service = &self.service;
        match command {
            Command::Stop => unreachable!("stop commands are handled by the command loop"),
            Command::Selection(op) => {
                if self
                    .selection
                    .operation(op, service, &|d| (self.publish)(Event::Selection(d)))?
                {
                    self.refresh();
                }
            }
            Command::Capture(crate::capture::CaptureChange::TriggerNow) => {
                if service.settings.labs()?.is_enabled(ModuleId::Capture) {
                    (self.publish)(Event::TriggerCapture);
                }
            }
            Command::Capture(change) => {
                service.update_capture(change)?;
                self.refresh();
            }
            Command::CaptureWork(work) => work.start(service.clone()),
            Command::Lab(module, enabled) => {
                let result = service.set_lab(module, enabled);
                if module == SELECTION && result.is_ok() {
                    self.sync_selection();
                }
                self.refresh();
                result?;
            }
            Command::General(change) => {
                let retention = matches!(change, GeneralChange::Retention(_));
                let result = service.update_general(change).await;
                self.refresh();
                if retention {
                    self.refresh_history();
                }
                result?;
            }
            Command::Bind(module, change) => {
                let mut binding = service.binding(module)?;
                let confirm = matches!(change, BindingChange::Model(ModelKind::Translation, _));
                match change {
                    BindingChange::Languages(source, target) => {
                        binding.source_language = source;
                        binding.target_language = target;
                    }
                    BindingChange::Model(ModelKind::Translation, id) => {
                        binding.translation_model_id = id
                    }
                    BindingChange::Model(ModelKind::Ocr, id) => binding.ocr_model_id = Some(id),
                }
                service.select_module_binding(binding, confirm)?;
                self.refresh();
            }
            Command::Translate(ticket, request) => self.translate(ticket, request),
            Command::CancelTranslation => self.translation.cancel(),
            Command::Io(command) => self.io.handle(command, service, self.io_completed.clone()),
            Command::Test(ticket, id) => self.test(ticket, id),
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
            Command::RegisterLocal(base, name, key, kind) => {
                service.register_local_model(&base, &name, key, kind)?;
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
                    service.set_model_file(&id, &path).await.map(|switched| {
                        if switched {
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
                let switched = service.import_model_file(kind, &path).await?;
                self.refresh();
                (self.publish)(Event::ModelSaved);
                if switched {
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
            Command::DeleteHistory(id) => {
                service.delete_history(&id)?;
                self.refresh_history();
            }
            Command::ClearHistory => {
                service.clear_history()?;
                self.refresh_history();
                (self.publish)(Event::Notice("history-cleared"));
            }
            Command::SaveText(outcome) => {
                let path =
                    service.save_text_markdown(outcome.entry, outcome.history_id.as_deref())?;
                self.refresh_history();
                (self.publish)(Event::Exported(path));
            }
            Command::OpenResults => service.open_results_directory()?,
            Command::OpenPath(path) => AppService::open_path_in_os(&path)?,
            Command::CheckUpdate => {
                if !self.checking_update {
                    self.checking_update = true;
                    let service = self.service.clone();
                    let completed = self.completed.clone();
                    tokio::spawn(async move {
                        let outcome = match service.network() {
                            Ok(net) => {
                                bs_providers::check_latest_release(&net.http, bs_core::APP_VERSION)
                                    .await
                            }
                            Err(_) => UpdateCheckOutcome::Unavailable,
                        };
                        let _ = completed.send(Completion::UpdateChecked(outcome));
                    });
                }
            }
            Command::OpenUpdateUrl(url) => AppService::open_external_url(&url)?,
        }
        Ok(())
    }

    fn translate(&self, ticket: i32, request: TranslationRequest) {
        let service = self.service.clone();
        let completed = self.completed.clone();
        self.translation.start(move |generation| async move {
            let result = translate(&service, request).await;
            let _ = completed.send(Completion::Translation(generation, ticket, result));
        });
    }

    fn test(&self, ticket: i32, id: String) {
        let service = self.service.clone();
        let completed = self.completed.clone();
        self.test.start(move |generation| async move {
            let result = service.test_connection(&id).await;
            let _ = completed.send(Completion::Test(generation, ticket, result));
        });
    }

    fn download(&mut self, id: String, mirror: bool) -> AppResult<()> {
        if self.downloading.is_some() {
            return Err(AppError::Message("download-busy"));
        }
        let job = self.service.downloads.start_download(&id, mirror)?;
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
            Completion::Translation(generation, ticket, result)
                if self.translation.accepts(generation) =>
            {
                let result = result.map(|entry| {
                    let history_id = match self.service.record_translation(&entry) {
                        Ok(id) => id,
                        Err(error) => {
                            (self.publish)(Event::Error(error));
                            None
                        }
                    };
                    TranslationOutcome { entry, history_id }
                });
                (self.publish)(Event::Translation(ticket, result));
                self.refresh_history();
                return;
            }
            Completion::Test(generation, ticket, result) if self.test.accepts(generation) => {
                Event::Test(ticket, result)
            }
            Completion::Models(generation, ticket, result) if self.lookup.accepts(generation) => {
                Event::Models(ticket, result)
            }
            Completion::DownloadDone(result) => {
                let switched = result.and_then(|_| {
                    self.service
                        .activate_installed_rapid(self.downloading.as_deref().unwrap_or_default())
                });
                self.downloading = None;
                (self.publish)(Event::Download(String::new(), None));
                self.refresh();
                match switched {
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
            Completion::UpdateChecked(outcome) => {
                self.checking_update = false;
                Event::UpdateChecked(outcome)
            }
            _ => return,
        };
        (self.publish)(event);
    }

    fn refresh(&mut self) {
        (self.publish)(match self.service.snapshot() {
            Ok(snapshot) => {
                self.last_model_files = Some(snapshot.model_files.clone());
                Event::Snapshot(Box::new(snapshot))
            }
            Err(error) => Event::Error(error),
        });
    }

    fn complete_io(&mut self, update: IoUpdate) {
        match update {
            IoUpdate::Image(ticket, target, stem, result) if self.io.finish_image(ticket) => {
                let result =
                    result.map(|result| Box::new(self.service.finish_image(*result, target, stem)));
                (self.publish)(Event::Io(IoEvent::Image(ticket, result)));
                self.refresh_history();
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
        if let Some((ticket, query)) = &self.history {
            (self.publish)(Event::History(*ticket, self.service.search_history(query)));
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
) -> AppResult<NewHistoryEntry> {
    let module = request.module_id.unwrap_or(ModuleId::IoTranslate);
    if !service.settings.labs()?.is_enabled(module) {
        return Err(AppError::Message("module-disabled"));
    }
    // Fail locally on recovery before initializing a network client, then let the router check again.
    service.settings.pool_for_translation(module)?;
    let result = service.network()?.router.translate(&request).await?;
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
