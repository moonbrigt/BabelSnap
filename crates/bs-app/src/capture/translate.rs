use super::RecognizedText;
use crate::controller::{AppError, AppResult, AppService};
use bs_core::{ModuleId, NewHistoryEntry};
use bs_docs::{ImageTranslationResult, ImageTranslationService};
use bs_platform::CapturedFrame;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
/// A text-only model never supplies coordinates. Drawing invented boxes would
/// risk covering parts of the source image which are not text.
pub enum CaptureTranslation {
    Image(Box<ImageTranslationResult>),
    Text(RecognizedText),
}

impl CaptureTranslation {
    pub(super) fn for_display(
        self,
        trace: bs_platform::diagnostics::Trace,
        original: &CapturedFrame,
    ) -> Self {
        match self {
            Self::Image(image)
                if image.omitted_blocks != 0 && image.translated_rgba == original.rgba =>
            {
                Self::Text(RecognizedText::from_image(*image, trace))
            }
            result => result,
        }
    }
}

impl RecognizedText {
    pub(super) fn from_image(
        image: ImageTranslationResult,
        trace: bs_platform::diagnostics::Trace,
    ) -> Self {
        Self {
            trace,
            text: image.source_text,
            translation: Some(image.translated_text),
            #[cfg(windows)]
            partial: None,
            lines: image.source_lines,
            #[cfg(windows)]
            engine: image.ocr_name,
        }
    }
}

impl AppService {
    #[cfg(test)]
    pub(crate) async fn translate_capture(
        &self,
        module: ModuleId,
        frame: Arc<CapturedFrame>,
    ) -> AppResult<(CaptureTranslation, NewHistoryEntry)> {
        let pool = self.settings.pool_for_image_translation(module)?;
        self.translate_bound_capture(module, frame, &pool, bs_docs::FrameOutput::Export)
            .await
    }

    pub(super) async fn translate_bound_capture(
        &self,
        module: ModuleId,
        frame: Arc<CapturedFrame>,
        pool: &bs_core::ModelPoolState,
        output: bs_docs::FrameOutput,
    ) -> AppResult<(CaptureTranslation, NewHistoryEntry)> {
        let binding = pool
            .bindings()
            .get(&module)
            .ok_or(bs_core::CoreError::InvalidBinding)?;
        let net = self.network()?;
        let cancel = CancellationToken::new();
        let _on_drop = cancel.clone().drop_guard();
        let trace = bs_providers::current_trace();
        if binding.capture_mode == bs_core::CaptureTranslationMode::Vision {
            let model = pool
                .capture_vision_model()
                .ok_or(AppError::Message("vision-unavailable"))?;
            let png = tokio::task::spawn_blocking(move || {
                let mut png = Vec::new();
                super::image::encode(&mut png, &frame)?;
                Ok::<_, String>(png)
            })
            .await
            .map_err(|_| AppError::Message("vision-encode"))?
            .map_err(|_| AppError::Message("vision-encode"))?;
            let result = net
                .router
                .translate_capture_image(binding, model, &png)
                .await?;
            trace.step(bs_platform::diagnostics::Stage::ImageTranslated);
            let entry = NewHistoryEntry {
                source_kind: super::work::history_kind(module),
                source_app: Some("BabelSnap".into()),
                source_language: result.detected_source_language,
                target_language: result.target_language,
                source_text: String::new(),
                translated_text: result.translated_text.clone(),
                translation_model: result.model_name,
                ocr_engine_name: None,
                latency_ms: result.latency_ms.try_into().unwrap_or(i64::MAX),
                result_file_path: None,
            };
            return Ok((
                CaptureTranslation::Text(RecognizedText {
                    trace,
                    text: String::new(),
                    translation: Some(result.translated_text),
                    #[cfg(windows)]
                    partial: None,
                    lines: Vec::new(),
                    #[cfg(windows)]
                    engine: String::new(),
                }),
                entry,
            ));
        }
        let service = ImageTranslationService::new(&self.settings, &net.ocr, &net.router);
        let result = service
            .translate_frame_with_output(module, frame, pool, output, &cancel)
            .await?;
        trace.step(bs_platform::diagnostics::Stage::ImageTranslated);
        let entry = NewHistoryEntry {
            source_kind: super::work::history_kind(module),
            source_app: Some("BabelSnap".into()),
            source_language: result.detected_source_language.clone(),
            target_language: binding.target_language.clone(),
            source_text: result.source_text.clone(),
            translated_text: result.translated_text.clone(),
            translation_model: result.model_name.clone(),
            ocr_engine_name: Some(result.ocr_name.clone()),
            latency_ms: result.latency_ms.try_into().unwrap_or(i64::MAX),
            result_file_path: None,
        };
        Ok((CaptureTranslation::Image(Box::new(result)), entry))
    }
}

#[cfg(test)]
#[test]
fn only_omissions_without_any_painted_pixels_open_full_text() {
    let source = CapturedFrame {
        width: 2,
        height: 1,
        rgba: vec![255; 8],
    };
    for (changed, omitted) in [(false, 2), (true, 1), (true, 0), (false, 0)] {
        let mut pixels = source.rgba.clone();
        if changed {
            pixels[0] = 17;
        }
        let image = ImageTranslationResult {
            original_rgba: vec![],
            original_png: vec![],
            original_width: source.width,
            original_height: source.height,
            translated_rgba: pixels.clone(),
            translated_png: vec![],
            translated_width: source.width,
            translated_height: source.height,
            source_text: "Alpha Beta".into(),
            source_lines: vec![bs_core::OcrLine {
                text: "Beta".into(),
                bounds: bs_core::OcrQuad::from_rect(1., 0., 1., 1.),
                confidence: None,
            }],
            translated_text: "甲 乙".into(),
            omitted_blocks: omitted,
            detected_source_language: "en".into(),
            model_name: "test".into(),
            ocr_name: "test".into(),
            latency_ms: 0,
        };
        match CaptureTranslation::Image(Box::new(image)).for_display(Default::default(), &source) {
            CaptureTranslation::Image(image) => {
                assert!(changed || omitted == 0);
                assert_eq!(image.translated_rgba, pixels);
                assert_eq!(image.omitted_blocks, omitted);
                assert_eq!(image.translated_text, "甲 乙");
                #[cfg(windows)]
                {
                    let (frame, review) =
                        super::overlay_jobs::ReadyText::from_image(*image, Default::default());
                    assert_eq!(frame.rgba, pixels);
                    assert_eq!(review.text.text, "Alpha Beta");
                    assert_eq!(review.text.translation.as_deref(), Some("甲 乙"));
                    assert_eq!(review.text.lines[0].text, "Beta");
                    assert_eq!(review.text.engine, "test");
                    assert_eq!(review.hint(false).is_empty(), omitted == 0);
                }
            }
            CaptureTranslation::Text(display) => {
                assert!(!changed && omitted > 0);
                assert_eq!(display.text, "Alpha Beta");
                assert_eq!(display.translation.as_deref(), Some("甲 乙"));
                #[cfg(windows)]
                assert!(display.partial.is_none());
            }
        }
    }
}
