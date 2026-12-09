use std::{sync::Arc, time::Instant};

use bs_core::{CoreError, ModuleId, OcrLine};
use bs_ocr::{CapturedFrame, OcrPoolRouter};
use bs_providers::{ProviderError, TranslationRequest, TranslationResult, TranslationRouter};
use bs_storage::JsonSettingsStore;
use futures_util::{StreamExt, stream::FuturesOrdered};
use tokio_util::sync::CancellationToken;

use crate::{
    DocsError, InPlaceImageRenderer, RenderedImage,
    error::{cancellable, check_cancel},
    image_renderer::{decode, encode},
};

pub struct ImageTranslationResult {
    pub original_png: Vec<u8>,
    pub original_rgba: Vec<u8>,
    pub original_width: u32,
    pub original_height: u32,
    pub translated_png: Vec<u8>,
    pub translated_rgba: Vec<u8>,
    pub translated_width: u32,
    pub translated_height: u32,
    pub source_text: String,
    pub source_lines: Vec<OcrLine>,
    pub translated_text: String,
    pub detected_source_language: String,
    pub model_name: String,
    pub ocr_name: String,
    pub latency_ms: u64,
}

enum ImageSource {
    Encoded(Vec<u8>),
    Frame(Arc<CapturedFrame>),
}

pub struct ImageTranslationService<'a> {
    store: &'a JsonSettingsStore,
    ocr: &'a OcrPoolRouter,
    router: &'a TranslationRouter,
}

impl<'a> ImageTranslationService<'a> {
    pub fn new(
        store: &'a JsonSettingsStore,
        ocr: &'a OcrPoolRouter,
        router: &'a TranslationRouter,
    ) -> Self {
        Self { store, ocr, router }
    }

    pub async fn translate(
        &self,
        bytes: Vec<u8>,
        source: &str,
        target: &str,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        self.translate_for(ModuleId::IoTranslate, bytes, source, target, stop)
            .await
    }

    pub async fn translate_for(
        &self,
        module: ModuleId,
        bytes: Vec<u8>,
        source: &str,
        target: &str,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        self.run(
            ImageSource::Encoded(bytes),
            (source, target),
            (module, None),
            true,
            stop,
        )
        .await
    }

    pub async fn translate_frame(
        &self,
        module: ModuleId,
        frame: Arc<CapturedFrame>,
        source: &str,
        target: &str,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        self.run(
            ImageSource::Frame(frame),
            (source, target),
            (module, None),
            true,
            stop,
        )
        .await
    }

    pub(crate) async fn translate_pdf_image(
        &self,
        bytes: Vec<u8>,
        request: &crate::DocumentRequest,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        self.run(
            ImageSource::Encoded(bytes),
            (&request.source_language, &request.target_language),
            (ModuleId::IoTranslate, request.model_id.as_deref()),
            false,
            stop,
        )
        .await
    }

    async fn run(
        &self,
        input: ImageSource,
        (source, target): (&str, &str),
        (module, model_id): (ModuleId, Option<&str>),
        preview: bool,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        let started = Instant::now();
        check_cancel(stop)?;
        let pool = self.store.pool_for_translation(module)?;
        let model_id = match model_id {
            Some(id) => id.to_owned(),
            None => pool
                .resolve_module_translation(module)
                .ok_or(CoreError::InvalidBinding)?
                .asset
                .id
                .clone(),
        };
        let (image, ocr) = match input {
            ImageSource::Encoded(bytes) => {
                let (bytes, image) =
                    tokio::task::spawn_blocking(move || decode(&bytes).map(|image| (bytes, image)))
                        .await??;
                let ocr = cancellable(stop, self.ocr.recognize(module, &bytes)).await?;
                (image, ocr)
            }
            ImageSource::Frame(frame) => {
                let ocr =
                    cancellable(stop, self.ocr.recognize_frame(module, frame.clone())).await?;
                let image = tokio::task::spawn_blocking(move || {
                    let frame = Arc::unwrap_or_clone(frame);
                    image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
                        .ok_or(CoreError::InvalidImageSize)
                })
                .await??;
                (image, ocr)
            }
        };
        let lines: Vec<_> = ocr
            .lines
            .into_iter()
            .filter(|line| !line.text.trim().is_empty())
            .collect();
        if lines.is_empty() {
            return Err(DocsError::NoImageText);
        }
        // Admit four translation requests while retaining OCR line order.
        let request = TranslationRequest {
            text: String::new(),
            source_language: source.to_owned(),
            target_language: target.to_owned(),
            model_id: Some(model_id),
            module_id: Some(module),
        };
        let mut pending = FuturesOrdered::new();
        let mut lines = lines.into_iter();
        for line in lines.by_ref().take(4) {
            pending.push_back(translate_line(self.router, request.clone(), line));
        }
        let mut replies = Vec::new();
        loop {
            let reply = cancellable(stop, async { pending.next().await.transpose() }).await?;
            let Some(reply) = reply else {
                break;
            };
            replies.push(reply);
            if let Some(line) = lines.next() {
                pending.push_back(translate_line(self.router, request.clone(), line));
            }
        }

        let model_name = replies[0].1.model_name.clone();
        let detected_source_language = replies[0].1.detected_source_language.clone();
        let source_text = if ocr.full_text.trim().is_empty() {
            replies
                .iter()
                .map(|(line, _)| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            ocr.full_text
        };
        let translated_text = replies
            .iter()
            .map(|(_, reply)| reply.translated_text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let overlays: Vec<_> = replies
            .into_iter()
            .map(|(line, reply)| (line, reply.translated_text))
            .collect();
        let render_stop = stop.clone();
        let (original, translated, source_lines) = tokio::task::spawn_blocking(move || {
            check_cancel(&render_stop)?;
            let original = preview.then(|| encode(image.clone())).transpose()?;
            let translated = InPlaceImageRenderer::overlay(image, &overlays, &render_stop)?;
            let source_lines = overlays.into_iter().map(|(line, _)| line).collect();
            Ok::<_, DocsError>((original, translated, source_lines))
        })
        .await??;
        check_cancel(stop)?;
        let original = original.unwrap_or(RenderedImage {
            png_bytes: Vec::new(),
            rgba_bytes: Vec::new(),
            width: 0,
            height: 0,
        });
        Ok(ImageTranslationResult {
            original_png: original.png_bytes,
            original_rgba: original.rgba_bytes,
            original_width: original.width,
            original_height: original.height,
            translated_png: translated.png_bytes,
            translated_rgba: translated.rgba_bytes,
            translated_width: translated.width,
            translated_height: translated.height,
            source_text,
            source_lines,
            translated_text,
            detected_source_language,
            model_name,
            ocr_name: ocr.engine_name,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}

async fn translate_line(
    router: &TranslationRouter,
    mut request: TranslationRequest,
    line: OcrLine,
) -> Result<(OcrLine, TranslationResult), ProviderError> {
    request.text.clone_from(&line.text);
    let reply = router.translate(&request).await?;
    Ok((line, reply))
}
