use super::{CaptureWork, Result, coordinator::receive, work::RecognizedText};
use crate::commands::Command;
use crate::view_model::tr;
use bs_platform::{
    CapturedFrame,
    diagnostics::{self, ErrorCode, Event},
};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub(super) const READY: u32 = WM_APP + 43;
#[derive(Clone)]
pub(super) struct ReadyText {
    pub text: Arc<RecognizedText>,
    pub submitted: super::work::Submission,
    pub omitted_blocks: Option<usize>,
}
impl ReadyText {
    fn new(text: RecognizedText, submitted: super::work::Submission) -> Self {
        Self {
            text: Arc::new(text),
            submitted,
            omitted_blocks: None,
        }
    }

    pub fn from_image(
        mut image: bs_docs::ImageTranslationResult,
        submitted: super::work::Submission,
    ) -> (CapturedFrame, Self) {
        let frame = CapturedFrame {
            width: image.translated_width,
            height: image.translated_height,
            rgba: std::mem::take(&mut image.translated_rgba),
        };
        let review = Self {
            omitted_blocks: Some(image.omitted_blocks),
            text: Arc::new(RecognizedText::from_image(image, submitted.trace)),
            submitted,
        };
        (frame, review)
    }

    pub fn hint(&self, english: bool) -> &'static str {
        if self.omitted_blocks.unwrap_or_default() == 0 {
            return "";
        }
        tr(
            english,
            "部分保留原文，点「提取文字」看全文",
            "Some text unchanged. Extract text for full translation.",
        )
    }

    #[cfg(test)]
    pub fn sample(omitted_blocks: usize) -> Self {
        Self {
            text: Arc::new(RecognizedText {
                trace: Default::default(),
                text: "Alpha Beta".into(),
                translation: Some("甲 乙".into()),
                partial: None,
                lines: vec![bs_core::OcrLine {
                    text: "Beta".into(),
                    bounds: bs_core::OcrQuad::from_rect(1., 0., 1., 1.),
                    confidence: None,
                }],
                engine: "test".into(),
            }),
            submitted: Default::default(),
            omitted_blocks: Some(omitted_blocks),
        }
    }
}
pub(super) enum Outcome {
    Text(ReadyText),
    Image(CapturedFrame, ReadyText),
}
pub(super) type Reply = (u64, super::work::Submission, bool, Result<Outcome>);

/// Dropping the ticket wakes the waiting worker, which drops the service reply receiver.
pub(super) struct Jobs {
    service: UnboundedSender<Command>,
    tx: mpsc::Sender<Reply>,
    rx: mpsc::Receiver<Reply>,
    ticket: Option<oneshot::Sender<()>>,
    serial: u64,
}
impl Jobs {
    pub fn new(service: UnboundedSender<Command>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            service,
            tx,
            rx,
            ticket: None,
            serial: 0,
        }
    }
    pub fn cancel(&mut self) {
        self.ticket.take();
        self.serial += 1;
    }
    pub fn start(
        &mut self,
        hwnd: HWND,
        frame: Arc<CapturedFrame>,
        translate: bool,
        english: bool,
        submitted: super::work::Submission,
    ) -> Result<()> {
        let trace = submitted.trace;
        self.cancel();
        let serial = self.serial;
        let service = self.service.clone();
        let tx = self.tx.clone();
        let window = hwnd as usize;
        let (stop, cancelled) = oneshot::channel();
        self.ticket = Some(stop);
        let ocr_started = if translate {
            None
        } else {
            diagnostics::enabled().then(Instant::now)
        };
        if ocr_started.is_some() {
            diagnostics::record(|| Event::capture_ocr(ErrorCode::Started, Duration::ZERO));
        }
        let spawned = std::thread::Builder::new()
            .name("capture-action".into())
            .spawn(move || {
                let work = async {
                    if translate {
                        let dimensions = (frame.width, frame.height);
                        let (reply, rx) = oneshot::channel();
                        service
                            .send(Command::CaptureWork(CaptureWork::translate_overlay(
                                bs_core::ModuleId::Capture,
                                frame.clone(),
                                reply,
                                submitted.clone(),
                            )))
                            .map_err(|_| {
                                tr(
                                    english,
                                    "翻译服务已关闭，请重启应用",
                                    "Translation service stopped. Restart the app.",
                                )
                            })?;
                        let r = match receive(rx, english).await?.for_display(trace, &frame) {
                            super::CaptureTranslation::Image(r) => r,
                            super::CaptureTranslation::Text(text) => {
                                return Ok(Outcome::Text(ReadyText::new(text, submitted.clone())));
                            }
                        };
                        if (r.translated_width, r.translated_height) != dimensions {
                            return Err(tr(
                                english,
                                "译图尺寸与选区不符",
                                "The translated image does not match the selection.",
                            )
                            .into());
                        }
                        let (frame, review) = ReadyText::from_image(*r, submitted.clone());
                        Ok(Outcome::Image(frame, review))
                    } else {
                        let (reply, rx) = oneshot::channel();
                        service
                            .send(Command::CaptureWork(CaptureWork::Recognize(
                                bs_core::ModuleId::Capture,
                                frame,
                                reply,
                                submitted.clone(),
                            )))
                            .map_err(|_| {
                                tr(
                                    english,
                                    "识别服务已关闭，请重启应用",
                                    "OCR service stopped. Restart the app.",
                                )
                            })?;
                        receive(rx, english)
                            .await
                            .map(|text| Outcome::Text(ReadyText::new(text, submitted.clone())))
                    }
                };
                let result = match tokio::runtime::Builder::new_current_thread().build() {
                    Ok(rt) => rt.block_on(async {
                        tokio::select! { biased; _ = cancelled => None, r = work => Some(r) }
                    }),
                    Err(_) => Some(Err("无法启动截图工作线程".into())),
                };
                if let Some(started) = ocr_started {
                    diagnostics::record(|| {
                        Event::capture_ocr(
                            match &result {
                                Some(Ok(_)) => ErrorCode::Ok,
                                Some(Err(_)) => ErrorCode::Failed,
                                None => ErrorCode::Cancelled,
                            },
                            started.elapsed(),
                        )
                    });
                }
                if let Some(result) = result
                    && tx
                        .send((serial, submitted.clone(), english, result))
                        .is_ok()
                {
                    unsafe {
                        PostMessageW(window as HWND, READY, 0, 0);
                    }
                }
            });
        if spawned.is_err()
            && let Some(started) = ocr_started
        {
            diagnostics::record(|| Event::capture_ocr(ErrorCode::Failed, started.elapsed()));
        }
        spawned.map_err(|_| "无法启动截图工作线程")?;
        Ok(())
    }
    pub fn take(&mut self) -> Option<Result<Outcome>> {
        self.rx
            .try_iter()
            .find_map(|(serial, submitted, english, result)| {
                (serial == self.serial).then(|| submitted.verify(english).and(result))
            })
    }
}
