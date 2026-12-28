use std::{sync::Arc, time::Instant};

use bs_core::{CoreError, ModelAsset, ModuleId, OcrLine, OcrParagraph, image_paragraphs};
use bs_ocr::{CapturedFrame, OcrPoolRouter, TranslationOcrTarget};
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
    /// Translations available in full text that could not be safely drawn.
    pub omitted_blocks: usize,
    pub detected_source_language: String,
    pub model_name: String,
    pub ocr_name: String,
    pub latency_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameOutput {
    /// Keep both original and translated pixels and their encoded PNGs.
    #[default]
    Export,
    /// The calling window retains the original frame. Only translated RGBA
    /// and text metadata are returned. Both PNGs and the original are empty.
    Overlay,
}

enum ImageSource {
    Encoded(Arc<Vec<u8>>),
    Workspace(Arc<Vec<u8>>),
    Frame(Arc<CapturedFrame>, FrameOutput),
}

enum ImageJob<'a> {
    Preview(ModuleId, Option<&'a bs_core::ModelPoolState>),
    Pdf {
        model: &'a ModelAsset,
        ocr: &'a TranslationOcrTarget,
    },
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
            ImageSource::Encoded(Arc::new(bytes)),
            (source, target),
            ImageJob::Preview(module, None),
            stop,
        )
        .await
        .map(|(result, _)| result)
    }

    /// File and clipboard work may start after the module has been rebound.
    pub async fn translate_submitted(
        &self,
        bytes: Vec<u8>,
        request: &crate::DocumentRequest,
        submitted: &bs_core::ModelPoolState,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        self.run(
            ImageSource::Encoded(Arc::new(bytes)),
            (&request.source_language, &request.target_language),
            ImageJob::Preview(ModuleId::IoTranslate, Some(submitted)),
            stop,
        )
        .await
        .map(|(result, _)| result)
    }

    /// The file workspace retains the original for retry and Save Original.
    /// Return both pixel buffers and just the PNG it needs for translated export.
    pub async fn translate_workspace(
        &self,
        bytes: Arc<Vec<u8>>,
        request: &crate::DocumentRequest,
        submitted: &bs_core::ModelPoolState,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        self.run(
            ImageSource::Workspace(bytes),
            (&request.source_language, &request.target_language),
            ImageJob::Preview(ModuleId::IoTranslate, Some(submitted)),
            stop,
        )
        .await
        .map(|(result, _)| result)
    }

    pub async fn translate_frame(
        &self,
        module: ModuleId,
        frame: Arc<CapturedFrame>,
        submitted: &bs_core::ModelPoolState,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        self.translate_frame_with_output(module, frame, submitted, FrameOutput::Export, stop)
            .await
    }

    /// Select the output representation without changing OCR, translation,
    /// or the submitted binding against which dispatch is checked.
    pub async fn translate_frame_with_output(
        &self,
        module: ModuleId,
        frame: Arc<CapturedFrame>,
        submitted: &bs_core::ModelPoolState,
        output: FrameOutput,
        stop: &CancellationToken,
    ) -> Result<ImageTranslationResult, DocsError> {
        let binding = submitted
            .bindings()
            .get(&module)
            .ok_or(CoreError::InvalidBinding)?;
        self.run(
            ImageSource::Frame(frame, output),
            (&binding.source_language, &binding.target_language),
            ImageJob::Preview(module, Some(submitted)),
            stop,
        )
        .await
        .map(|(result, _)| result)
    }

    pub(crate) async fn translate_pdf_image(
        &self,
        bytes: Vec<u8>,
        request: &crate::DocumentRequest,
        model: &ModelAsset,
        ocr: &TranslationOcrTarget,
        stop: &CancellationToken,
    ) -> Result<(ImageTranslationResult, Vec<String>), DocsError> {
        self.run(
            ImageSource::Encoded(Arc::new(bytes)),
            (&request.source_language, &request.target_language),
            ImageJob::Pdf { model, ocr },
            stop,
        )
        .await
    }

    async fn run(
        &self,
        input: ImageSource,
        (source, target): (&str, &str),
        job: ImageJob<'_>,
        stop: &CancellationToken,
    ) -> Result<(ImageTranslationResult, Vec<String>), DocsError> {
        use bs_platform::diagnostics::{ErrorCode, Stage};
        let trace = bs_providers::current_trace();
        trace.outcome(Stage::ImagePipeline, ErrorCode::Started);
        let result =
            bs_providers::with_trace(trace, self.run_traced(input, (source, target), job, stop))
                .await;
        match &result {
            Ok((image, _)) if image.omitted_blocks > 0 => trace.report(
                Stage::ImageRender,
                ErrorCode::Fallback,
                bs_platform::diagnostics::Detail::Index(image.omitted_blocks),
            ),
            Ok(_) => trace.outcome(Stage::ImagePipeline, ErrorCode::Ok),
            Err(error) => error.diagnose(trace, Stage::ImagePipeline),
        }
        result
    }

    async fn run_traced(
        &self,
        input: ImageSource,
        (source, target): (&str, &str),
        job: ImageJob<'_>,
        stop: &CancellationToken,
    ) -> Result<(ImageTranslationResult, Vec<String>), DocsError> {
        let started = Instant::now();
        check_cancel(stop)?;
        let (module, model, ocr_target, preview) = match job {
            ImageJob::Preview(module, submitted) => {
                let pool = self.store.pool_for_translation(module)?;
                if submitted.is_some_and(|old| {
                    old.bindings().get(&module) != pool.bindings().get(&module)
                        || old.resolve_module_translation(module)
                            != pool.resolve_module_translation(module)
                        || old.resolve_module_ocr(module) != pool.resolve_module_ocr(module)
                }) {
                    return Err(CoreError::InvalidBinding.into());
                }
                let pool = submitted.unwrap_or(&pool);
                let model = pool
                    .resolve_module_translation(module)
                    .ok_or(CoreError::InvalidBinding)?;
                let ocr =
                    TranslationOcrTarget::capture(pool, module).ok_or(CoreError::InvalidBinding)?;
                (module, model.asset.clone(), ocr, true)
            }
            ImageJob::Pdf { model, ocr } => {
                (ModuleId::IoTranslate, model.clone(), ocr.clone(), false)
            }
        };
        let overlay = matches!(&input, ImageSource::Frame(_, FrameOutput::Overlay));
        let workspace = matches!(&input, ImageSource::Workspace(_));
        let (image, ocr) = match input {
            ImageSource::Encoded(bytes) | ImageSource::Workspace(bytes) => {
                let (bytes, image) =
                    tokio::task::spawn_blocking(move || decode(&bytes).map(|image| (bytes, image)))
                        .await??;
                let ocr = cancellable(
                    stop,
                    self.ocr.recognize_for_translation(&ocr_target, &bytes),
                )
                .await?;
                (image, ocr)
            }
            ImageSource::Frame(frame, _) => {
                let ocr = cancellable(
                    stop,
                    self.ocr
                        .recognize_frame_for_translation(&ocr_target, frame.clone()),
                )
                .await?;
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
        // Retain the original lines for correction. A paragraph corresponds
        // to one request, regardless of where the translated words wrap.
        let paragraphs = image_paragraphs(&lines);
        let request = TranslationRequest {
            text: String::new(),
            source_language: source.to_owned(),
            target_language: target.to_owned(),
            model_id: Some(model.id.clone()),
            module_id: Some(module),
        };
        let replies = {
            let mut remaining = paragraphs.iter();
            let mut pending = FuturesOrdered::new();
            for paragraph in remaining.by_ref().take(4) {
                pending.push_back(translate_paragraph(
                    self.router,
                    &model,
                    request.clone(),
                    paragraph,
                ));
            }
            let mut replies = Vec::with_capacity(paragraphs.len());
            while let Some(reply) =
                cancellable(stop, async { pending.next().await.transpose() }).await?
            {
                replies.push(reply);
                if let Some(paragraph) = remaining.next() {
                    pending.push_back(translate_paragraph(
                        self.router,
                        &model,
                        request.clone(),
                        paragraph,
                    ));
                }
            }
            replies
        };
        let first = replies.iter().flatten().next();
        let model_name = first.map_or_else(|| model.name.clone(), |r| r.model_name.clone());
        let detected_source_language =
            first.map_or_else(|| source.to_owned(), |r| r.detected_source_language.clone());
        let source_text = if ocr.full_text.trim().is_empty() {
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            ocr.full_text
        };
        let translations: Vec<_> = replies
            .into_iter()
            .zip(&paragraphs)
            .map(|(reply, block)| reply.map_or_else(|| block.text.clone(), |r| r.translated_text))
            .collect();
        let translated_text = translations.join("\n");
        let render_stop = stop.clone();
        let (original, translated, omitted, source_lines) =
            tokio::task::spawn_blocking(move || {
                check_cancel(&render_stop)?;
                let original = if workspace {
                    Some(pixels_only(image.clone()))
                } else if preview && !overlay {
                    Some(encode(image.clone())?)
                } else {
                    None
                };
                let (pixels, omitted) = InPlaceImageRenderer::overlay_pixels(
                    image,
                    &lines,
                    &paragraphs,
                    &translations,
                    &[],
                    &render_stop,
                )?;
                check_cancel(&render_stop)?;
                let translated = if overlay {
                    pixels_only(pixels)
                } else {
                    encode(pixels)?
                };
                Ok::<_, DocsError>((original, translated, omitted, lines))
            })
            .await??;
        check_cancel(stop)?;
        let original = original.unwrap_or(RenderedImage {
            png_bytes: Vec::new(),
            rgba_bytes: Vec::new(),
            width: 0,
            height: 0,
        });
        let result = ImageTranslationResult {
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
            omitted_blocks: omitted.len(),
            detected_source_language,
            model_name,
            ocr_name: ocr.engine_name,
            latency_ms: started.elapsed().as_millis() as u64,
        };
        Ok((result, omitted))
    }
}

fn pixels_only(pixels: image::RgbaImage) -> RenderedImage {
    RenderedImage {
        width: pixels.width(),
        height: pixels.height(),
        rgba_bytes: pixels.into_raw(),
        png_bytes: Vec::new(),
    }
}

async fn translate_paragraph(
    router: &TranslationRouter,
    model: &ModelAsset,
    mut request: TranslationRequest,
    block: &OcrParagraph,
) -> Result<Option<TranslationResult>, ProviderError> {
    if block.verbatim {
        return Ok(None);
    }
    let (prefix, body) = block.translation_parts();
    request.text = body.to_owned();
    let mut reply = router.translate_with_model(&request, model).await?;
    reply.translated_text.insert_str(0, prefix);
    Ok(Some(reply))
}

#[cfg(test)]
mod tests;
