use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bs_core::{
    APP_VERSION, UiLanguage,
    update::{InstallKind, show_background_update},
};
use bs_platform::diagnostics::{self, ErrorCode, Trace, UpdateStage};
use bs_providers::{
    DownloadProgress, Release, TranslationHttpClient, UpdateCheckOutcome, UpdateDownloadError,
    check_latest_release, download_update,
};
use tokio::{
    sync::mpsc::UnboundedSender,
    task::JoinHandle,
    time::{Interval, MissedTickBehavior},
};

use tokio_util::sync::CancellationToken;

use crate::{
    commands::Event,
    controller::{AppResult, AppService},
};

pub(crate) enum Action {
    Check,
    Show,
    Ignore,
    Download,
    Cancel,
    OpenRelease,
}

pub(crate) enum UpdateEvent {
    Checking,
    Checked(UpdateCheckOutcome),
    Badge(Option<String>),
    Show(Box<Release>, InstallKind),
    Progress(DownloadProgress),
    Applying,
    Error(String),
    Cancelled,
    Close,
    Exit,
}

pub(crate) enum Package {
    Verified(bs_providers::VerifiedUpdate),
    #[cfg(test)]
    Simulated(u64),
}

pub(crate) enum Message {
    Checked(UpdateCheckOutcome),
    Progress(DownloadProgress),
    Downloaded(Trace, Result<Package, UpdateDownloadError>),
    Applied(Result<(), String>),
}

enum Job {
    Download {
        task: JoinHandle<()>,
        cancel: CancellationToken,
    },
    Apply(JoinHandle<()>),
}

impl Message {
    fn downloaded(result: Result<Package, UpdateDownloadError>) -> Self {
        Self::Downloaded(bs_providers::current_trace(), result)
    }
}

pub(crate) struct Updates {
    tx: UnboundedSender<Message>,
    kind: InstallKind,
    release: Option<Box<Release>>,
    dialog_release: Option<Box<Release>>,
    check: Option<JoinHandle<()>>,
    manual: bool,
    job: Option<Job>,
}

impl Updates {
    pub fn new(tx: UnboundedSender<Message>) -> Self {
        #[cfg(windows)]
        let kind = std::env::current_exe().ok().as_deref().map_or(
            InstallKind::Portable,
            bs_platform::update::detect_install_kind,
        );
        #[cfg(not(windows))]
        let kind = InstallKind::Portable;
        Self {
            tx,
            kind,
            release: None,
            dialog_release: None,
            check: None,
            manual: false,
            job: None,
        }
    }

    pub fn recover(&self, service: &AppService, emit: &impl Fn(Event)) {
        #[cfg(windows)]
        if let Ok(cache) = bs_platform::update::UpdateCache::user() {
            if cache.take_rollback_notice(&service.paths.data_root) {
                emit(Event::Error(crate::controller::AppError::Message(
                    "update-rollback",
                )));
            }
            cache.cleanup_after_startup();
        }
        #[cfg(not(windows))]
        let _ = (service, emit);
    }

    pub fn schedule() -> Interval {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(20),
            Duration::from_secs(12 * 60 * 60),
        );
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        interval
    }

    pub fn check(&mut self, manual: bool, service: &AppService, emit: &impl Fn(Event)) {
        if self.job.is_some()
            || (!manual
                && !service
                    .settings
                    .general()
                    .is_ok_and(|s| s.auto_check_updates))
        {
            return;
        }
        if manual {
            self.manual = true;
            emit(Event::Update(UpdateEvent::Checking));
        }
        if self.check.is_some() {
            return;
        }
        let tx = self.tx.clone();
        let http = update_http(service);
        self.check = Some(tokio::spawn(bs_providers::with_trace(
            diagnostics::Trace::start(),
            async move {
                let start = Instant::now();
                let result = match http {
                    Ok(http) => check_latest_release(&http, APP_VERSION).await,
                    Err(_) => UpdateCheckOutcome::Unavailable,
                };
                let outcome = if result == UpdateCheckOutcome::Unavailable {
                    ErrorCode::Network
                } else {
                    ErrorCode::Ok
                };
                record(UpdateStage::Check, start, outcome, 0);
                let _ = tx.send(Message::Checked(result));
            },
        )));
    }

    pub fn action(
        &mut self,
        action: Action,
        service: &AppService,
        emit: &impl Fn(Event),
    ) -> AppResult<()> {
        match action {
            Action::Check => self.check(true, service, emit),
            Action::Show if self.job.is_none() => self.show(emit),
            Action::Ignore if self.job.is_none() => {
                if let Some(release) = self.dialog_release.as_ref() {
                    let mut settings = service.settings.general()?;
                    settings.ignored_update_version = Some(release.tag.clone());
                    service.settings.save_general(&settings)?;
                    self.badge(service, emit);
                    emit(Event::Update(UpdateEvent::Close));
                }
            }
            Action::Download if self.job.is_none() => self.download(service, emit),
            Action::Cancel => {
                if let Some(Job::Download { cancel, .. }) = &self.job {
                    cancel.cancel();
                }
            }
            Action::OpenRelease => {
                if let Some(release) = &self.dialog_release {
                    AppService::open_external_url(&release.page)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn badge(&self, service: &AppService, emit: &impl Fn(Event)) {
        let tag = self
            .release
            .as_ref()
            .filter(|release| {
                service
                    .settings
                    .general()
                    .is_ok_and(|s| show_background_update(&s, &release.tag))
            })
            .map(|release| release.tag.clone());
        emit(Event::Update(UpdateEvent::Badge(tag)));
    }

    fn show(&mut self, emit: &impl Fn(Event)) {
        if let Some(release) = &self.release {
            self.dialog_release = Some(release.clone());
            emit(Event::Update(UpdateEvent::Show(release.clone(), self.kind)));
        }
    }

    fn download(&mut self, service: &AppService, emit: &impl Fn(Event)) {
        let Some(release) = self.dialog_release.clone() else {
            return;
        };
        if !cfg!(all(windows, target_arch = "x86_64")) {
            emit(Event::Update(UpdateEvent::Error(
                "此平台请通过浏览器下载并手动更新。".into(),
            )));
            return;
        }
        let tx = self.tx.clone();
        let kind = self.kind;
        let http = update_http(service);
        let cancel = CancellationToken::new();
        let cancelled = cancel.clone();
        emit(Event::Update(UpdateEvent::Progress(
            DownloadProgress::Bytes(0, None),
        )));
        let task = tokio::spawn(bs_providers::with_trace(
            diagnostics::Trace::start(),
            async move {
                let started = Instant::now();
                let (mut bytes, mut last) = (0, started);
                let result = match http {
                    Ok(http) => {
                        download_update(&http, &release, kind, cancelled, |progress| {
                            match progress {
                                DownloadProgress::Bytes(done, total) => {
                                    bytes = done;
                                    if done != 0
                                        && Some(done) != total
                                        && last.elapsed() < Duration::from_millis(80)
                                    {
                                        return;
                                    }
                                    last = Instant::now();
                                }
                                DownloadProgress::Verifying(done) => {
                                    bytes = done;
                                    record(UpdateStage::Download, started, ErrorCode::Ok, done);
                                }
                            }
                            let _ = tx.send(Message::Progress(progress));
                        })
                        .await
                    }
                    Err(_) => Err(UpdateDownloadError::Network),
                };
                let (stage, outcome) = match &result {
                    Ok(_) => (UpdateStage::Verify, ErrorCode::Ok),
                    Err(UpdateDownloadError::Cancelled) => {
                        (UpdateStage::Download, ErrorCode::Cancelled)
                    }
                    Err(UpdateDownloadError::Checksum(_)) => {
                        (UpdateStage::Verify, ErrorCode::Checksum)
                    }
                    Err(UpdateDownloadError::Storage) => {
                        (UpdateStage::Download, ErrorCode::Storage)
                    }
                    Err(UpdateDownloadError::Network) => {
                        (UpdateStage::Download, ErrorCode::Network)
                    }
                    Err(UpdateDownloadError::TooLarge) => {
                        (UpdateStage::Download, ErrorCode::PayloadTooLarge)
                    }
                    Err(UpdateDownloadError::MissingAsset) => {
                        (UpdateStage::Download, ErrorCode::Unavailable)
                    }
                    Err(UpdateDownloadError::Untrusted) => {
                        (UpdateStage::Download, ErrorCode::Validation)
                    }
                };
                record(
                    stage,
                    if matches!(stage, UpdateStage::Verify) {
                        last
                    } else {
                        started
                    },
                    outcome,
                    bytes,
                );
                let _ = tx.send(Message::downloaded(result.map(Package::Verified)));
            },
        ));
        self.job = Some(Job::Download { task, cancel });
    }

    pub fn complete(&mut self, message: Message, service: &AppService, emit: &impl Fn(Event)) {
        let event = match message {
            Message::Checked(outcome) => {
                if self.check.take().is_none() {
                    return;
                }
                let manual = std::mem::take(&mut self.manual);
                if let UpdateCheckOutcome::Available(release) = &outcome {
                    self.release = Some(release.clone());
                    self.badge(service, emit);
                    if manual && self.job.is_none() {
                        self.show(emit);
                    }
                } else if matches!(
                    outcome,
                    UpdateCheckOutcome::UpToDate | UpdateCheckOutcome::NoReleasePublished
                ) {
                    self.release = None;
                    self.badge(service, emit);
                }
                if !manual {
                    return;
                }
                UpdateEvent::Checked(outcome)
            }
            Message::Progress(progress) => UpdateEvent::Progress(progress),
            Message::Downloaded(trace, result) => {
                let Some(Job::Download { cancel, .. }) = self.job.take() else {
                    return;
                };
                if cancel.is_cancelled() || matches!(result, Err(UpdateDownloadError::Cancelled)) {
                    UpdateEvent::Cancelled
                } else {
                    match result {
                        Ok(package) => {
                            self.apply(service, package, trace);
                            UpdateEvent::Applying
                        }
                        Err(error) => UpdateEvent::Error(error.to_string()),
                    }
                }
            }
            Message::Applied(result) => {
                self.job = None;
                match result {
                    Ok(()) => UpdateEvent::Exit,
                    Err(error) => UpdateEvent::Error(error),
                }
            }
        };
        emit(Event::Update(event));
    }

    fn apply(&mut self, service: &AppService, package: Package, trace: Trace) {
        let paths = service.paths.clone();
        let kind = self.kind;
        let language = service
            .settings
            .general()
            .map(|settings| settings.ui_language)
            .unwrap_or_default();
        let tx = self.tx.clone();
        self.job = Some(Job::Apply(tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let (bytes, result) = match package {
                Package::Verified(package) => {
                    let bytes = package.path().metadata().map_or(0, |m| m.len());
                    (bytes, launch(&paths, package, kind, language))
                }
                #[cfg(test)]
                Package::Simulated(bytes) => (bytes, Ok(())),
            };
            let outcome = if result.is_ok() {
                ErrorCode::Ok
            } else {
                ErrorCode::Failed
            };
            bs_providers::with_trace_sync(trace, || {
                record(UpdateStage::Apply, start, outcome, bytes)
            });
            let _ = tx.send(Message::Applied(result));
        })));
    }

    pub async fn shutdown(self) {
        if let Some(check) = self.check {
            check.abort();
        }
        match self.job {
            Some(Job::Download { task, cancel }) => {
                cancel.cancel();
                let _ = task.await;
            }
            Some(Job::Apply(task)) => {
                let _ = task.await;
            }
            None => {}
        }
    }
}

fn update_http(
    service: &AppService,
) -> Result<Arc<TranslationHttpClient>, bs_providers::ProviderError> {
    #[cfg(all(test, windows))]
    if let Some(http) = crate::update_review::mock_http(&service.paths.data_root) {
        return http.map(Arc::new);
    }
    if let Some(network) = service.current_network() {
        return Ok(network.http.clone());
    }
    TranslationHttpClient::new().map(Arc::new)
}

fn record(stage: UpdateStage, start: Instant, outcome: ErrorCode, bytes: u64) {
    diagnostics::record(|| {
        diagnostics::Event::update_traced(
            bs_providers::current_trace(),
            stage,
            outcome,
            start.elapsed(),
            bytes,
        )
    });
}

#[tokio::test]
async fn developer_update_apply_inherits_download_and_verify_trace() {
    if !crate::tests::in_diagnostics_process() {
        return;
    }
    let fixture = crate::tests::Fixture::new(false);
    let _session = diagnostics::start(&fixture.paths.data_root).unwrap();
    diagnostics::set_developer(&fixture.paths.data_root, true).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut updates = Updates::new(tx.clone());
    let task = tokio::spawn(bs_providers::with_trace(Trace::start(), async move {
        record(UpdateStage::Download, Instant::now(), ErrorCode::Ok, 123);
        record(UpdateStage::Verify, Instant::now(), ErrorCode::Ok, 123);
        tx.send(Message::downloaded(Ok(Package::Simulated(123))))
            .unwrap();
    }));
    updates.job = Some(Job::Download {
        task,
        cancel: CancellationToken::new(),
    });
    updates.complete(rx.recv().await.unwrap(), &fixture.service, &|event| {
        assert!(matches!(event, Event::Update(UpdateEvent::Applying)));
    });
    updates.shutdown().await;
    assert!(matches!(rx.recv().await, Some(Message::Applied(Ok(())))));
    let log = diagnostics::archive().unwrap().logs;
    let records = log
        .lines()
        .filter(|line| line.starts_with("update "))
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 3);
    let id = records[0]
        .split_ascii_whitespace()
        .find(|field| field.starts_with("id="))
        .unwrap();
    assert_ne!(id, "id=0");
    for (line, stage) in records.iter().zip(["download", "verify", "apply"]) {
        assert!(line.contains(&format!("stage={stage} ")));
        assert!(line.contains("bytes=123 ") && line.contains("outcome=ok"));
        assert!(line.split_ascii_whitespace().any(|field| field == id));
    }
}

#[cfg(windows)]
fn launch(
    paths: &bs_storage::AppDataPaths,
    package: bs_providers::VerifiedUpdate,
    kind: InstallKind,
    language: UiLanguage,
) -> Result<(), String> {
    let (attempt, digest) = package.into_parts();
    bs_platform::update::launch_verified_update(
        attempt,
        kind,
        digest,
        &paths.restart_options(),
        &paths.data_root,
        language,
    )
    .map_err(|error| error.message(language))
}

#[cfg(not(windows))]
fn launch(
    _: &bs_storage::AppDataPaths,
    _: bs_providers::VerifiedUpdate,
    _: InstallKind,
    _: UiLanguage,
) -> Result<(), String> {
    Err("此平台请通过浏览器下载并手动更新。".into())
}
