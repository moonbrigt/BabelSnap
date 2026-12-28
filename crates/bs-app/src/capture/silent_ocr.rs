use bs_core::{IntRect, ModuleId, OcrResult};
use bs_platform::CapturedFrame;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use crate::{
    MainWindow,
    commands::Command,
    controller::{AppError, AppResult, AppService},
    ui_bridge::english,
    view_model::tr,
};

use super::CaptureWork;

// The native overlay confirms a crop before the UI thread receives its pixels.
// Serialize confirmation with the final compare-and-copy, never with OCR.
static LATEST: std::sync::Mutex<u64> = std::sync::Mutex::new(0);

type Generation = std::sync::Mutex<u64>;

pub(crate) fn invalidate() {
    invalidate_in(&LATEST);
}

fn invalidate_in(latest: &Generation) {
    let mut generation = latest.lock().expect("silent clipboard generation");
    *generation = generation.wrapping_add(1);
}

#[derive(Clone, Copy)]
pub(crate) struct ConfirmedClipboard {
    pub(super) trace: bs_platform::diagnostics::Trace,
    latest: &'static Generation,
    id: u64,
    clipboard: u32,
}

impl ConfirmedClipboard {
    pub(super) fn capture() -> Self {
        #[cfg(windows)]
        let sample = bs_platform::clipboard_sequence;
        #[cfg(not(windows))]
        let sample = || 0;
        Self::confirm(&LATEST, sample)
    }

    fn confirm(latest: &'static Generation, sample: impl FnOnce() -> u32) -> Self {
        let mut generation = latest.lock().expect("silent clipboard generation");
        *generation = generation.wrapping_add(1);
        Self {
            trace: bs_platform::diagnostics::Trace::start(),
            latest,
            id: *generation,
            clipboard: sample(),
        }
    }

    pub(super) fn is_current(&self) -> bool {
        self.id == *self.latest.lock().expect("silent clipboard generation")
    }

    fn complete(
        self,
        result: Option<AppResult<OcrResult>>,
        copy: impl FnOnce(u32, &str) -> Result<bool, ()>,
    ) -> Option<Notice> {
        let current = self.latest.lock().expect("silent clipboard generation");
        if self.id != *current {
            return None;
        }
        Some(result.map_or(Notice::OcrFailed, |result| {
            finish(result, |text| copy(self.clipboard, text))
        }))
    }
}

#[cfg(windows)]
fn copy_if_current(expected: u32, text: &str) -> Result<bool, ()> {
    bs_platform::write_clipboard_if_unchanged(expected, text).map_err(|_| ())
}

#[cfg(not(windows))]
fn copy_if_current(_: u32, text: &str) -> Result<bool, ()> {
    crate::ui_bridge::write_clipboard_text(text)
        .map(|_| true)
        .map_err(|_| ())
}

pub(super) async fn recognize(
    service: &AppService,
    frame: CapturedFrame,
    pool: &bs_core::ModelPoolState,
) -> AppResult<OcrResult> {
    let module = ModuleId::SilentOcr;
    if !service.settings.labs()?.is_enabled(module) {
        return Err(AppError::Message("module-disabled"));
    }
    Ok(service
        .network()?
        .ocr
        .recognize_submitted_frame(module, frame.into(), pool)
        .await?)
}

enum Notice {
    Copied(usize),
    Empty,
    Disabled,
    ClipboardChanged,
    OcrFailed,
    ClipboardFailed,
}

impl Notice {
    fn message(&self, en: bool) -> String {
        match self {
            Self::Copied(count) if en => format!("Copied recognized text ({count} characters)"),
            Self::Copied(count) => format!("已复制识别文本（{count} 字）"),
            Self::Empty => tr(en, "未识别到文字", "No text recognized").into(),
            Self::Disabled => crate::feedback::notice("module-disabled", en).into(),
            Self::ClipboardChanged => tr(
                en,
                "剪贴板已更新，未覆盖新内容。请重新识别。",
                "Clipboard changed. Kept the newer copy. Run OCR again.",
            )
            .into(),
            Self::OcrFailed => tr(
                en,
                "OCR 识别失败，请检查 OCR 服务",
                "OCR failed. Check the OCR service.",
            )
            .into(),
            Self::ClipboardFailed => {
                tr(en, "无法写入系统剪贴板", "Could not write to the clipboard").into()
            }
        }
    }
}

fn finish(result: AppResult<OcrResult>, copy: impl FnOnce(&str) -> Result<bool, ()>) -> Notice {
    let result = match result {
        Ok(result) => result,
        Err(AppError::Message("module-disabled")) => return Notice::Disabled,
        Err(_) => return Notice::OcrFailed,
    };
    let text = result
        .full_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        Notice::Empty
    } else {
        match copy(&text) {
            Ok(true) => Notice::Copied(text.chars().count()),
            Ok(false) => Notice::ClipboardChanged,
            Err(()) => Notice::ClipboardFailed,
        }
    }
}

pub(super) async fn present(
    ui: &MainWindow,
    sender: UnboundedSender<Command>,
    frame: CapturedFrame,
    region: IntRect,
    clipboard: ConfirmedClipboard,
) {
    let (reply, receive) = oneshot::channel();
    let _ = sender.send(Command::CaptureWork(CaptureWork::SilentOcr(
        frame, reply, clipboard,
    )));
    let Some(notice) = clipboard.complete(receive.await.ok(), copy_if_current) else {
        return;
    };
    use bs_platform::diagnostics::{ErrorCode, Stage};
    clipboard.trace.outcome(
        Stage::SilentOcrDelivery,
        match notice {
            Notice::Copied(_) => ErrorCode::Ok,
            Notice::Empty => ErrorCode::Empty,
            Notice::Disabled => ErrorCode::Cancelled,
            Notice::ClipboardChanged => ErrorCode::Conflict,
            Notice::ClipboardFailed => ErrorCode::Unavailable,
            Notice::OcrFailed => ErrorCode::Failed,
        },
    );
    let message = notice.message(english(ui));
    #[cfg(windows)]
    super::win_toast::show(&message, region);
    #[cfg(not(windows))]
    {
        let _ = region;
        crate::ui_bridge::toast(ui, message, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_providers::ProviderError;

    fn result(text: &str) -> AppResult<OcrResult> {
        Ok(OcrResult {
            full_text: text.into(),
            lines: Vec::new(),
            word_pairs: Vec::new(),
            engine_id: "test-engine".into(),
            engine_name: "test engine".into(),
            latency_ms: 0,
        })
    }

    static TEST_GENERATION: Generation = Generation::new(0);

    #[test]
    fn invalidation_before_dispatch_or_after_response_prevents_copy_and_notice() {
        static GENERATION: Generation = Generation::new(0);
        let crop = ConfirmedClipboard::confirm(&GENERATION, || 10);
        assert!(crop.is_current());
        let (reply, mut receive) = oneshot::channel();
        assert!(reply.send(result("stale")).is_ok());
        invalidate_in(&GENERATION);
        assert!(!crop.is_current());
        assert!(
            crop.complete(receive.try_recv().ok(), |_, _| panic!("invalidated copy"))
                .is_none()
        );
    }

    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn confirming_another_crop_supersedes_an_earlier_write_before_delivery() {
        let _guard = SERIAL.lock().unwrap();
        let first = ConfirmedClipboard::confirm(&TEST_GENERATION, || 10);
        let second = std::thread::spawn(|| ConfirmedClipboard::confirm(&TEST_GENERATION, || 10))
            .join()
            .unwrap();
        assert!(
            first
                .complete(Some(result("old")), |_, _| panic!("late write"))
                .is_none()
        );
        let notice = second.complete(Some(result("new")), |expected, text| {
            assert_eq!((expected, text), (10, "new"));
            Ok(true)
        });
        assert!(matches!(notice, Some(Notice::Copied(3))));
    }

    #[test]
    fn only_latest_silent_ocr_can_write_or_notify_and_respects_a_new_copy() {
        let _guard = SERIAL.lock().unwrap();
        let mut copied = String::from("original");
        let first = ConfirmedClipboard::confirm(&TEST_GENERATION, || 5);
        let second = ConfirmedClipboard::confirm(&TEST_GENERATION, || 5);
        assert!(matches!(
            second.complete(Some(result("second")), |expected, value| {
                assert_eq!(expected, 5);
                value.clone_into(&mut copied);
                Ok(true)
            }),
            Some(Notice::Copied(6))
        ));
        assert!(
            first
                .complete(Some(result("first")), |_, _| panic!("stale write"))
                .is_none()
        );
        assert_eq!(copied, "second");
        let pending = ConfirmedClipboard::confirm(&TEST_GENERATION, || 6);
        copied = String::from("user copy");
        let new_sequence = 7;
        let notice = pending.complete(Some(result("late")), |expected, value| {
            if expected != new_sequence {
                return Ok(false);
            }
            value.clone_into(&mut copied);
            Ok(true)
        });
        assert!(matches!(notice, Some(Notice::ClipboardChanged)));
        assert_eq!(copied, "user copy");
    }

    #[test]
    fn a_copy_after_restoring_focus_before_ocr_dispatch_is_protected() {
        let _guard = SERIAL.lock().unwrap();
        let mut sequence = 12;
        let confirmed = ConfirmedClipboard::confirm(&TEST_GENERATION, || sequence);
        // The overlay closes, the user copies and only then does Slint receive the crop.
        sequence += 1;
        let pending = confirmed;
        let notice = pending.complete(Some(result("delayed")), |expected, _| {
            assert_eq!(expected, 12);
            Ok(expected == sequence)
        });
        assert!(matches!(notice, Some(Notice::ClipboardChanged)));
    }

    #[test]
    fn clipboard_write_and_notice_depend_on_recognition_outcome() {
        let mut clipboard = String::from("existing clipboard");
        let disabled = finish(Err(AppError::Message("module-disabled")), |_| {
            panic!("disabled modules must not write to the clipboard")
        });
        assert!(disabled.message(false).contains("功能中心"));
        assert!(disabled.message(true).contains("Features"));
        for output in [
            result(" \r\n  "),
            Err(ProviderError::Upstream(500, "private provider response".into()).into()),
        ] {
            let notice = finish(output, |_| panic!("must preserve the existing clipboard"));
            assert_eq!(clipboard, "existing clipboard");
            assert!(!notice.message(false).contains("private provider response"));
        }
        let notice = finish(result(" 第一行 \r\n\r\n second line "), |text| {
            clipboard = text.into();
            Ok(true)
        });
        assert_eq!(clipboard, "第一行\nsecond line");
        assert_eq!(
            notice.message(false),
            format!("已复制识别文本（{} 字）", clipboard.chars().count())
        );
        assert!(matches!(
            finish(result("text"), |_| Err(())),
            Notice::ClipboardFailed
        ));
    }
}
