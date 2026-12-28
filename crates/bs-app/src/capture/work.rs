use super::CaptureTranslation;
use crate::controller::{AppError, AppResult, AppService};
use bs_core::{HistorySourceKind, ModuleId, NewHistoryEntry};
use bs_platform::{
    CapturedFrame,
    diagnostics::{Stage, Trace},
};
use bs_providers::TranslationRequest;
use std::{cell::Cell, rc::Rc, sync::Arc};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Only the window owns the job. Dropping it closes the service reply *now*,
/// even if the event loop will not poll its cancellation branch until later.
#[derive(Clone, Default)]
pub(super) struct WindowTask(Rc<Cell<Option<Rc<Pending>>>>);

type WindowFuture = std::pin::Pin<Box<dyn Future<Output = ()>>>;

struct Pending {
    job: Cell<Option<WindowFuture>>,
    _wake_on_drop: oneshot::Sender<()>,
}

impl WindowTask {
    pub fn cancel(&self) {
        self.0.take();
    }

    pub fn start(
        &self,
        job: impl Future<Output = ()> + 'static,
    ) -> Result<(), slint::EventLoopError> {
        self.cancel();
        let (cancel, cancelled) = oneshot::channel();
        let owner = Rc::new(Pending {
            job: Cell::new(Some(Box::pin(job))),
            _wake_on_drop: cancel,
        });
        let weak = Rc::downgrade(&owner);
        let job = std::future::poll_fn(move |cx| {
            let Some(owner) = weak.upgrade() else {
                return std::task::Poll::Ready(());
            };
            let mut job = owner.job.take().expect("polling an unfinished window task");
            let result = job.as_mut().poll(cx);
            if result.is_pending() {
                owner.job.set(Some(job));
            }
            result
        });
        slint::spawn_local(async move {
            tokio::select! {
                biased;
                _ = cancelled => {}
                _ = job => {}
            }
        })?;
        self.0.set(Some(owner));
        Ok(())
    }
}

pub struct RecognizedText {
    pub trace: Trace,
    pub text: String,
    pub translation: Option<String>,
    #[cfg(windows)]
    pub partial: Option<Box<CapturedFrame>>,
    pub lines: Vec<bs_core::OcrLine>,
    #[cfg(windows)]
    pub engine: String,
}

/// Snapshot the click before pixels are prepared or a window task is polled.
/// The controller attaches its cancellation scope so the receiving UI can
/// discard a ready response even if it was waiting in a window message queue.
#[derive(Clone)]
pub(crate) struct Submission {
    pub(super) trace: Trace,
    at: std::time::Instant,
    frame_output: bs_docs::FrameOutput,
    scope: Arc<std::sync::OnceLock<CancellationToken>>,
}
impl Default for Submission {
    fn default() -> Self {
        Self {
            at: std::time::Instant::now(),
            frame_output: bs_docs::FrameOutput::Export,
            trace: Trace::start(),
            scope: Default::default(),
        }
    }
}
impl Submission {
    #[cfg(all(test, windows))]
    pub(super) fn cancel_for_test(&self) {
        self.scope.get_or_init(CancellationToken::new).cancel();
    }

    pub(super) fn verify(&self, english: bool) -> super::Result<()> {
        if self
            .scope
            .get()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(crate::feedback::notice("capture-changed", english).into());
        }
        Ok(())
    }
}

pub enum CaptureWork {
    Recognize(
        ModuleId,
        Arc<CapturedFrame>,
        oneshot::Sender<AppResult<RecognizedText>>,
        Submission,
    ),
    SilentOcr(
        CapturedFrame,
        oneshot::Sender<AppResult<bs_core::OcrResult>>,
        super::silent_ocr::ConfirmedClipboard,
    ),
    Translate(
        ModuleId,
        Arc<CapturedFrame>,
        oneshot::Sender<AppResult<CaptureTranslation>>,
        Submission,
    ),
    Text(
        ModuleId,
        String,
        oneshot::Sender<AppResult<(String, Trace)>>,
        Submission,
    ),
}

pub(super) fn history_kind(module: ModuleId) -> HistorySourceKind {
    match module {
        ModuleId::IoTranslate => HistorySourceKind::IoImage,
        _ => HistorySourceKind::Capture,
    }
}

fn deliver<T>(
    service: &AppService,
    reply: oneshot::Sender<AppResult<T>>,
    value: T,
    entry: NewHistoryEntry,
    trace: Trace,
) {
    // The receiver may have been cancelled after the result won the select.
    if reply.send(Ok(value)).is_ok() {
        service.enqueue_history_traced(entry, trace);
    }
}

fn disabled<T>(reply: oneshot::Sender<AppResult<T>>) {
    let _ = reply.send(Err(AppError::Message("module-disabled")));
}

/// A module switch and a window close cancel the same future. Check the scope again after
/// polling the provider in case a different runtime thread disabled it during the last poll.
async fn run<T>(
    service: &AppService,
    scope: CancellationToken,
    trace: Trace,
    mut reply: oneshot::Sender<AppResult<T>>,
    request: impl Future<Output = AppResult<(T, Option<NewHistoryEntry>)>>,
) {
    let result = tokio::select! {
        biased;
        _ = scope.cancelled() => return disabled(reply),
        _ = reply.closed() => return,
        result = bs_providers::with_trace(trace, request) => result,
    };
    if scope.is_cancelled() {
        return disabled(reply);
    }
    if let Err(error) = &result {
        error.diagnose(trace, Stage::CaptureWork);
    }
    match result {
        Ok((value, Some(entry))) => deliver(service, reply, value, entry, trace),
        result => {
            let _ = reply.send(result.map(|(value, _)| value));
        }
    }
}

impl CaptureWork {
    /// Overlay and pin windows keep the original frame until delivery.
    #[cfg(any(windows, test))]
    pub(crate) fn translate_overlay(
        module: ModuleId,
        frame: Arc<CapturedFrame>,
        reply: oneshot::Sender<AppResult<CaptureTranslation>>,
        mut submitted: Submission,
    ) -> Self {
        submitted.frame_output = bs_docs::FrameOutput::Overlay;
        Self::Translate(module, frame, reply, submitted)
    }

    pub fn module(&self) -> ModuleId {
        match self {
            Self::SilentOcr(..) => ModuleId::SilentOcr,
            Self::Text(module, ..) | Self::Translate(module, ..) | Self::Recognize(module, ..) => {
                *module
            }
        }
    }

    // Check on the controller thread, before replacing a newer scope or
    // exposing the pixels to an OCR service chosen after confirmation.
    pub fn is_current(&self) -> bool {
        !matches!(self, Self::SilentOcr(_, _, crop) if !crop.is_current())
    }

    fn submission(&self) -> Option<&Submission> {
        match self {
            Self::SilentOcr(..) => None,
            Self::Text(_, _, _, s) | Self::Translate(_, _, _, s) | Self::Recognize(_, _, _, s) => {
                Some(s)
            }
        }
    }

    pub fn expired(&self, changed: Option<&std::time::Instant>) -> bool {
        self.submission()
            .zip(changed)
            .is_some_and(|(s, changed)| s.at <= *changed)
    }

    pub fn disabled(self) {
        self.reject("module-disabled");
    }

    pub fn changed(self) {
        self.reject("capture-changed");
    }

    fn reject(self, code: &'static str) {
        let error = AppError::Message(code);
        match self {
            Self::SilentOcr(_, reply, _) => {
                let _ = reply.send(Err(error));
            }
            Self::Text(_, _, reply, _) => {
                let _ = reply.send(Err(error));
            }
            Self::Translate(_, _, reply, _) => {
                let _ = reply.send(Err(error));
            }
            Self::Recognize(_, _, reply, _) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub fn start(self, service: Arc<AppService>, scope: CancellationToken) {
        if let Some(s) = self.submission() {
            s.scope
                .set(scope.clone())
                .expect("capture dispatched twice");
        }
        // Freeze the selected services on the controller thread. A queued image
        // must not be sent to a newly selected model before cancellation runs.
        let submitted = match &self {
            Self::Translate(module, ..) => {
                Some(service.settings.pool_for_image_translation(*module))
            }
            Self::Text(module, ..) => Some(service.settings.pool_for_translation(*module)),
            Self::Recognize(..) | Self::SilentOcr(..) => Some(service.settings.pool()),
        };
        tokio::spawn(async move {
            match self {
                Self::SilentOcr(frame, reply, clipboard) => {
                    run(&service, scope, clipboard.trace, reply, async {
                        Ok((
                            super::silent_ocr::recognize(
                                &service,
                                frame,
                                &submitted.expect("silent OCR submission")?,
                            )
                            .await?,
                            None,
                        ))
                    })
                    .await;
                }
                Self::Recognize(module, frame, reply, submission) => {
                    let trace = submission.trace;
                    run(&service, scope, trace, reply, async {
                        trace.step(Stage::OcrQueue);
                        let ocr = service
                            .network()?
                            .ocr
                            .recognize_submitted_frame(
                                module,
                                frame,
                                &submitted.expect("OCR submission")?,
                            )
                            .await?;
                        trace.step(Stage::OcrRecognized);
                        Ok((
                            RecognizedText {
                                #[cfg(windows)]
                                partial: None,
                                translation: None,
                                trace,
                                text: ocr.full_text,
                                lines: ocr.lines,
                                #[cfg(windows)]
                                engine: ocr.engine_name,
                            },
                            None,
                        ))
                    })
                    .await;
                }
                Self::Translate(module, frame, reply, submission) => {
                    let trace = submission.trace;
                    trace.step(Stage::ImageQueue);
                    run(&service, scope, trace, reply, async {
                        let pool = submitted.expect("image submission")?;
                        let (image, entry) = service
                            .translate_bound_capture(module, frame, &pool, submission.frame_output)
                            .await?;
                        Ok((image, Some(entry)))
                    })
                    .await;
                }
                Self::Text(module, text, reply, submission) => {
                    let trace = submission.trace;
                    run(&service, scope, trace, reply, async {
                        let pool = submitted.expect("text submission")?;
                        let b = pool
                            .bindings()
                            .get(&module)
                            .ok_or(bs_core::CoreError::InvalidBinding)?;
                        if b.capture_mode == bs_core::CaptureTranslationMode::Vision {
                            return Err(AppError::Message("vision-text"));
                        }
                        let model = pool
                            .resolve_module_translation(module)
                            .ok_or(bs_core::CoreError::InvalidBinding)?
                            .asset;
                        let request = TranslationRequest {
                            text,
                            source_language: b.source_language.clone(),
                            target_language: b.target_language.clone(),
                            model_id: None,
                            module_id: Some(module),
                        };
                        trace.step(Stage::OcrTranslateRequest);
                        let result = service
                            .network()?
                            .router
                            .translate_with_model(&request, model)
                            .await?;
                        trace.step(Stage::OcrTranslateResponse);
                        let entry = NewHistoryEntry {
                            source_kind: history_kind(module),
                            source_app: Some("BabelSnap".into()),
                            source_language: result.detected_source_language,
                            target_language: result.target_language,
                            source_text: request.text,
                            translated_text: result.translated_text,
                            translation_model: result.model_name,
                            ocr_engine_name: None,
                            latency_ms: result.latency_ms.try_into().unwrap_or(i64::MAX),
                            result_file_path: None,
                        };
                        Ok(((entry.translated_text.clone(), trace), Some(entry)))
                    })
                    .await;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        Fixture, configure_mock,
        mock::{accept_request, assert_disconnected, reply},
    };
    use tokio::net::TcpListener;
    const MODULE: ModuleId = ModuleId::Capture;

    fn translate(
        service: &Arc<AppService>,
        text: &str,
    ) -> oneshot::Receiver<AppResult<(String, Trace)>> {
        let (tx, rx) = oneshot::channel();
        CaptureWork::Text(MODULE, text.to_owned(), tx, Default::default())
            .start(service.clone(), CancellationToken::new());
        rx
    }

    async fn configured() -> (Fixture, TcpListener) {
        let fixture = Fixture::new(false);
        let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        configure_mock(&fixture, &server);
        let mut binding = fixture.service.binding(MODULE).unwrap();
        binding.translation_model_id = Some("openai-compatible".into());
        fixture
            .service
            .select_module_binding(binding, true)
            .unwrap();
        (fixture, server)
    }

    #[tokio::test]
    async fn each_ocr_target_reaches_the_request_result_and_history() {
        let (fixture, server) = configured().await;
        let service = &fixture.service;
        for &target in &bs_core::TRANSLATION_LANGUAGES[1..] {
            let mut binding = service.binding(MODULE).unwrap();
            binding.target_language = target.into();
            service.select_module_binding(binding, false).unwrap();
            let result = translate(service, "recognized text");
            let (mut socket, body) = crate::tests::mock::accept_request_body(&server).await;
            assert!(body.contains(&format!("to {target}.")) && body.contains("recognized text"));
            let text = format!("capture {target}");
            reply(&mut socket, &text).await;
            assert_eq!(result.await.unwrap().unwrap().0, text);
            assert!(
                service
                    .search_history(&bs_core::HistoryQuery::default())
                    .unwrap()
                    .iter()
                    .any(|r| r.content.target_language == target
                        && r.content.translated_text == text
                        && r.content.source_kind == HistorySourceKind::Capture)
            );
        }
    }

    #[tokio::test]
    async fn disabling_a_module_aborts_transport_and_does_not_record_a_late_reply() {
        let (fixture, server) = configured().await;
        let (tx, result) = oneshot::channel();
        let scope = CancellationToken::new();
        CaptureWork::Text(MODULE, "disabled OCR".into(), tx, Default::default())
            .start(fixture.service.clone(), scope.clone());
        let mut request = accept_request(&server, "disabled OCR").await;
        scope.cancel();
        assert!(matches!(
            result.await,
            Ok(Err(AppError::Message("module-disabled")))
        ));
        assert_disconnected(&mut request).await;
        assert!(
            fixture
                .service
                .search_history(&Default::default())
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_reply_already_waiting_for_the_window_is_invalid_after_rebinding() {
        let (fixture, server) = configured().await;
        let (tx, mut rx) = oneshot::channel();
        let scope = CancellationToken::new();
        let submitted = Submission::default();
        CaptureWork::Text(MODULE, "queued result".into(), tx, submitted.clone())
            .start(fixture.service.clone(), scope.clone());
        reply(&mut accept_request(&server, "queued result").await, "ready").await;
        (&mut rx).await.unwrap().unwrap();
        assert!(submitted.verify(false).is_ok());
        scope.cancel();
        assert!(submitted.verify(false).is_err());
    }

    #[tokio::test]
    async fn a_scope_cancelled_during_the_provider_poll_discards_even_a_ready_reply() {
        let (fixture, _) = configured().await;
        let (tx, rx) = oneshot::channel();
        let scope = CancellationToken::new();
        run(
            &fixture.service,
            scope.clone(),
            Trace::default(),
            tx,
            async {
                scope.cancel();
                Ok(("ready", None))
            },
        )
        .await;
        assert!(matches!(
            rx.await,
            Ok(Err(AppError::Message("module-disabled")))
        ));
    }

    #[tokio::test]
    async fn a_closed_receiver_never_records_a_finished_result() {
        let (fixture, _) = configured().await;
        let (sender, receiver) = oneshot::channel();
        drop(receiver);
        deliver(
            &fixture.service,
            sender,
            (),
            NewHistoryEntry {
                source_kind: HistorySourceKind::Capture,
                source_app: Some("BabelSnap".into()),
                source_language: "en".into(),
                target_language: "zh".into(),
                source_text: "discarded".into(),
                translated_text: "过期".into(),
                translation_model: "fixture".into(),
                ocr_engine_name: None,
                latency_ms: 1,
                result_file_path: None,
            },
            Trace::default(),
        );
        assert!(
            fixture
                .service
                .search_history(&bs_core::HistoryQuery::default())
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn ocr_text_delivers_translation_even_when_history_cannot_open() {
        let (fixture, server) = configured().await;
        std::fs::create_dir_all(&fixture.paths.history_db).unwrap();
        let result = translate(&fixture.service, "edited text");
        reply(
            &mut accept_request(&server, "edited text").await,
            "delivered",
        )
        .await;
        assert_eq!(result.await.unwrap().unwrap().0, "delivered");
        assert!(
            fixture
                .service
                .search_history(&bs_core::HistoryQuery::default())
                .is_err()
        );
    }

    #[tokio::test]
    async fn ocr_text_drops_the_request_when_its_window_cancels() {
        let (fixture, server) = configured().await;
        let superseded = translate(&fixture.service, "first OCR");
        let mut first = accept_request(&server, "first OCR").await;
        drop(superseded);
        let current = translate(&fixture.service, "updated OCR");
        reply(&mut accept_request(&server, "updated OCR").await, "updated").await;
        assert_eq!(current.await.unwrap().unwrap().0, "updated");
        assert_disconnected(&mut first).await;
        let history = fixture
            .service
            .search_history(&bs_core::HistoryQuery::default())
            .unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].content.source_text, "updated OCR");
    }
}
