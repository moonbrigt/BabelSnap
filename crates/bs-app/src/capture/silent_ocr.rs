use bs_core::{IntRect, ModuleId, OcrResult};
use bs_platform::CapturedFrame;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use crate::{
    MainWindow,
    commands::Command,
    controller::{AppError, AppResult, AppService},
    ui_bridge::{english, write_clipboard_text},
    view_model::tr,
};

use super::CaptureWork;

pub(super) async fn recognize(service: &AppService, frame: CapturedFrame) -> AppResult<OcrResult> {
    let module = ModuleId::SilentOcr;
    if !service.settings.labs()?.is_enabled(module) {
        return Err(AppError::Message("module-disabled"));
    }
    Ok(service
        .network()?
        .ocr
        .recognize_frame(module, frame.into())
        .await?)
}

enum Notice {
    Copied(usize),
    Empty,
    OcrFailed,
    ClipboardFailed,
}

impl Notice {
    fn message(self, en: bool) -> String {
        match self {
            Self::Copied(count) if en => format!("Copied recognized text ({count} characters)"),
            Self::Copied(count) => format!("已复制识别文本（{count} 字）"),
            Self::Empty => tr(en, "未识别到文字", "No text recognized").into(),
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

fn finish(result: AppResult<OcrResult>, copy: impl FnOnce(&str) -> bool) -> Notice {
    let Ok(result) = result else {
        return Notice::OcrFailed;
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
    } else if copy(&text) {
        Notice::Copied(text.chars().count())
    } else {
        Notice::ClipboardFailed
    }
}

pub(super) async fn present(
    ui: &MainWindow,
    sender: UnboundedSender<Command>,
    frame: CapturedFrame,
    region: IntRect,
) {
    let (reply, receive) = oneshot::channel();
    let _ = sender.send(Command::CaptureWork(CaptureWork::SilentOcr(frame, reply)));
    let result = receive
        .await
        .unwrap_or(Err(AppError::Message("module-disabled")));
    let message = finish(result, |text| write_clipboard_text(text).is_ok()).message(english(ui));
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
            engine_id: "test-engine".into(),
            engine_name: "test engine".into(),
            latency_ms: 0,
        })
    }

    #[test]
    fn clipboard_write_and_notice_depend_on_recognition_outcome() {
        let mut clipboard = String::from("existing clipboard");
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
            true
        });
        assert_eq!(clipboard, "第一行\nsecond line");
        assert_eq!(
            notice.message(false),
            format!("已复制识别文本（{} 字）", clipboard.chars().count())
        );
        assert!(matches!(
            finish(result("text"), |_| false),
            Notice::ClipboardFailed
        ));
    }
}
