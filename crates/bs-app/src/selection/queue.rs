use super::MODULE;
use crate::{
    commands::TranslationOutcome,
    controller::{AppError, AppResult, AppService},
};
use bs_core::{HistorySourceKind, IntPoint, NewHistoryEntry, selection::ForegroundAppInfo};
use bs_platform::{PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, selection_diag};
use bs_providers::TranslationRequest;
use std::sync::Arc;
use tokio::sync::{Semaphore, mpsc::UnboundedSender};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(crate) struct Request {
    pub sample: SelectionSample,
    pub app: ForegroundAppInfo,
    pub direct: bool,
    pub text: Option<String>,
    pub target: String,
    pub model_id: Option<String>,
}
pub(crate) enum Update {
    Input(u64, SelectionSample),
    Acquired(u64, String),
    Finished(u64, AppResult<NewHistoryEntry>),
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Notice(&'static str),
    HotkeyConflict { shortcut: String, retained: bool },
}
pub(crate) enum Display {
    Status(Status),
    Apps(Vec<ForegroundAppInfo>),
    Close,
    Outside(IntPoint),
    Hover(u64, IntPoint),
    Busy(u64, IntPoint, String, String),
    Done(u64, TranslationOutcome),
    #[cfg(windows)]
    DragMiss(IntPoint, &'static str),
    Failed(u64, &'static str, bool),
}
impl Display {
    pub fn notice(code: &'static str) -> Self {
        Self::Status(Status::Notice(code))
    }
}
pub(crate) struct Queue {
    pub generation: u64,
    pub session_id: u64,
    pub request: Option<Request>,
    token: CancellationToken,
    serial: Arc<Semaphore>,
}
impl Default for Queue {
    fn default() -> Self {
        Self {
            generation: 0,
            session_id: 0,
            request: None,
            token: CancellationToken::new(),
            serial: Arc::new(Semaphore::new(1)),
        }
    }
}
impl Queue {
    pub fn cancel(&mut self) {
        self.token.cancel();
        self.generation = self.generation.wrapping_add(1);
        self.session_id = self.generation;
        self.request = None;
    }
    pub async fn drain(&self) {
        let _permit = self.serial.acquire().await;
    }
    pub fn retry(
        &mut self,
        service: Arc<AppService>,
        request: Request,
        updates: UnboundedSender<Update>,
    ) {
        let session = self.session_id;
        self.submit(service, request, updates);
        self.session_id = session;
    }
    pub fn submit(
        &mut self,
        service: Arc<AppService>,
        request: Request,
        updates: UnboundedSender<Update>,
    ) {
        self.cancel();
        self.request = Some(request.clone());
        self.token = CancellationToken::new();
        let token = self.token.clone();
        let generation = self.generation;
        let serial = self.serial.clone();
        let queued = selection_diag::Timer::start();
        tokio::spawn(async move {
            let Ok(_permit) = serial.acquire().await else {
                return;
            };
            if token.is_cancelled() {
                queued.finish("worker_queue", "cancelled");
                return;
            }
            queued.finish("worker_queue", "ready");
            // Keep the serial permit through the blocking clipboard transaction, including restoration.
            let tx = updates.clone();
            let cancel = token.clone();
            let result =
                tokio::spawn(async move { run(service, request, &tx, generation, &cancel).await })
                    .await
                    .unwrap_or(Err(AppError::Message("selection-service-failed")));
            if !token.is_cancelled() {
                let _ = updates.send(Update::Finished(generation, result));
            }
        });
    }
}
async fn run(
    service: Arc<AppService>,
    request: Request,
    updates: &UnboundedSender<Update>,
    generation: u64,
    token: &CancellationToken,
) -> AppResult<NewHistoryEntry> {
    let settings = service.settings.selection()?;
    if !request.app.allowed(&settings) || !service.settings.labs()?.is_enabled(MODULE) {
        selection_diag::record("acquire", "paused_or_blocked", request.sample.time);
        return Err(AppError::Message("selection-paused"));
    }
    let text = match request.text {
        Some(s) => s,
        None => {
            let cancel = token.clone();
            let sample = request.sample;
            tokio::task::spawn_blocking(move || {
                let check = selection_diag::Timer::start();
                let Some(app) = bs_platform::app_info(sample.target) else {
                    check.finish("acquire_target", "target_unavailable");
                    return Err(AppError::Message("selection-target"));
                };
                if !app.allowed(&settings) {
                    check.finish("acquire_target", "blocked");
                    return Err(AppError::Message("selection-target"));
                }
                check.finish("acquire_target", "allowed");
                bs_platform::acquire_selected_text(
                    sample,
                    request.direct,
                    #[cfg(windows)]
                    settings.mode,
                    &|| cancel.is_cancelled(),
                )
                .map_err(|error| {
                    AppError::Message(match error {
                        PlatformError::SelectionProtected => "selection-protected",
                        PlatformError::SelectionKeysHeld => "selection-release",
                        PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE) => {
                            "selection-clipboard-too-large"
                        }
                        _ => "selection-clipboard",
                    })
                })?
                .ok_or(AppError::Message("selection-empty"))
            })
            .await
            .map_err(|_| AppError::Message("selection-clipboard"))??
        }
    };
    if token.is_cancelled() {
        return Err(AppError::Message("selection-paused"));
    }
    let _ = updates.send(Update::Acquired(generation, text.clone()));
    let translate = translate_selection(
        service,
        text,
        request.app.process_name,
        request.target,
        request.model_id,
    );
    let timing = selection_diag::Timer::start();
    tokio::select! {
        biased;
        _ = token.cancelled() => {
            timing.finish("translation", "cancelled");
            Err(AppError::Message("selection-paused"))
        }
        result = translate => {
            timing.finish("translation", if result.is_ok() { "ok" } else { "failed" });
            result
        }
    }
}
pub(crate) async fn translate_selection(
    service: Arc<AppService>,
    text: String,
    process: String,
    target: String,
    model_id: Option<String>,
) -> AppResult<NewHistoryEntry> {
    service.settings.pool_for_translation(MODULE)?;
    let binding = service.binding(MODULE)?;
    let request = TranslationRequest {
        text,
        source_language: binding.source_language,
        target_language: target,
        model_id,
        module_id: Some(MODULE),
    };
    let timing = selection_diag::Timer::start();
    let network = if let Some(network) = service.current_network() {
        Ok(network.clone())
    } else {
        tokio::task::spawn_blocking(move || service.network())
            .await
            .unwrap_or(Err(AppError::Message("selection-service-failed")))
    };
    timing.finish(
        "client_ready",
        if network.is_ok() { "ready" } else { "failed" },
    );
    let network = network?;
    let timing = selection_diag::Timer::start();
    let result = network.router.translate(&request).await;
    timing.finish("provider", if result.is_ok() { "ok" } else { "failed" });
    let result = result?;
    Ok(NewHistoryEntry {
        source_kind: HistorySourceKind::Selection,
        source_app: Some(process),
        source_language: result.detected_source_language,
        target_language: result.target_language,
        source_text: request.text,
        translated_text: result.translated_text,
        translation_model: result.model_name,
        latency_ms: result.latency_ms.try_into().unwrap_or(i64::MAX),
        ocr_engine_name: None,
        result_file_path: None,
    })
}
