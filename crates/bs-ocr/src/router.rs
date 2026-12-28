use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use bs_core::{
    CoreError, ModelAsset, ModelKind, ModelPoolState, ModuleId, OcrResult,
    catalog::{RAPID_MULTILANG, WINDOWS_NATIVE_OCR, WINDOWS_NATIVE_OCR_NAME, rapid_package},
    validate_image_payload,
};
#[cfg(windows)]
use bs_platform::WindowsNativeOcr;
use bs_platform::{
    CapturedFrame,
    diagnostics::{ErrorCode, Operation, OperationKind, Stage},
};
#[cfg(not(windows))]
use bs_platform::{NativeOcr, PlatformBundle};
use bs_providers::{
    ModelTestResult, ProviderError, TranslationHttpClient,
    ocr::{RemoteOcrContext, RemoteOcrEngines},
};
use bs_storage::{JsonSettingsStore, SecretStore, StorageError};
use tokio::sync::{Semaphore, oneshot};

use crate::{RapidOcrSlot, encode_frame, probe_png};

enum ImageInput<'a> {
    Encoded(&'a [u8]),
    Frame(Arc<CapturedFrame>),
}

impl ImageInput<'_> {
    fn metadata(&self) -> Result<bs_core::ImagePayloadMeta, CoreError> {
        match self {
            Self::Encoded(bytes) => validate_image_payload(bytes),
            Self::Frame(frame) => {
                frame.validate_ocr_pixels()?;
                Ok(bs_core::ImagePayloadMeta {
                    mime_type: "image/png",
                    width: frame.width,
                    height: frame.height,
                })
            }
        }
    }

    async fn remote_payload(
        &self,
        mime: &'static str,
    ) -> Result<(std::borrow::Cow<'_, [u8]>, &'static str), ProviderError> {
        match self {
            Self::Encoded(bytes) => remote_payload(bytes, mime).await,
            Self::Frame(frame) => {
                let frame = frame.clone();
                let png = tokio::task::spawn_blocking(move || encode_frame(&frame))
                    .await
                    .map_err(|_| worker_error())??;
                Ok((png.into(), "image/png"))
            }
        }
    }
}

#[derive(Clone, Copy)]
enum LocalEngine {
    RapidOcr,
    Native,
}

fn local_engine(key: &str) -> Option<LocalEngine> {
    match key {
        WINDOWS_NATIVE_OCR => Some(LocalEngine::Native),
        RAPID_MULTILANG => Some(LocalEngine::RapidOcr),
        _ => rapid_package(key).map(|_| LocalEngine::RapidOcr),
    }
}

/// The OCR destination selected for a translation at submission. Keep the
/// complete model configuration, including the endpoint, but no credentials.
#[derive(Clone)]
pub struct TranslationOcrTarget {
    module: ModuleId,
    asset: Arc<ModelAsset>,
    language: String,
    follows_default: bool,
    for_translation: bool,
}

impl TranslationOcrTarget {
    pub fn capture(pool: &ModelPoolState, module: ModuleId) -> Option<Self> {
        pool.resolve_module_translation(module)?;
        if pool.bindings().get(&module)?.capture_mode != bs_core::CaptureTranslationMode::Ocr {
            return None;
        }
        Self::from_module(pool, module, true)
    }

    fn from_module(pool: &ModelPoolState, module: ModuleId, for_translation: bool) -> Option<Self> {
        let resolved = pool.resolve_module_ocr(module)?;
        Some(Self {
            module,
            asset: Arc::new(resolved.asset.clone()),
            language: pool.bindings().get(&module)?.source_language.clone(),
            follows_default: resolved.follows_default,
            for_translation,
        })
    }

    pub fn verify(&self, store: &JsonSettingsStore) -> Result<(), ProviderError> {
        let pool = self.current_pool(store)?;
        self.validate(&pool).map_err(|_| changed_target())
    }

    fn current_pool(&self, store: &JsonSettingsStore) -> Result<ModelPoolState, StorageError> {
        if self.for_translation {
            store.pool_for_translation(self.module)
        } else {
            store.pool()
        }
    }

    fn validate(&self, pool: &ModelPoolState) -> Result<(), StorageError> {
        let binding = pool.resolve_module_ocr(self.module);
        if !binding.is_some_and(|binding| {
            binding.asset == self.asset.as_ref()
                && binding.follows_default == self.follows_default
                && (!self.for_translation
                    || pool.bindings()[&self.module].capture_mode
                        == bs_core::CaptureTranslationMode::Ocr)
                && pool.bindings()[&self.module].source_language == self.language
        }) {
            return Err(CoreError::InvalidBinding.into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Request<'a> {
    Module(ModuleId),
    Translation(&'a TranslationOcrTarget),
    Model(&'a str),
}

impl Request<'_> {
    fn module(self) -> Option<ModuleId> {
        match self {
            Self::Module(id) => Some(id),
            Self::Translation(target) => Some(target.module),
            Self::Model(_) => None,
        }
    }
}

pub struct OcrPoolRouter {
    store: Arc<JsonSettingsStore>,
    secrets: Arc<SecretStore>,
    remote: RemoteOcrEngines,
    rapid: RapidOcrSlot,
    native_slots: Arc<Semaphore>,
    recent: crate::recent::RecentFrame,
}

impl OcrPoolRouter {
    pub fn new(
        store: Arc<JsonSettingsStore>,
        secrets: Arc<SecretStore>,
        http: Arc<TranslationHttpClient>,
        rapid: RapidOcrSlot,
    ) -> Self {
        Self {
            store,
            secrets,
            remote: RemoteOcrEngines::new(http),
            rapid,
            // Allow a second request while an abandoned OS call finishes, but bound
            // concurrent decoders, contrast patches and scaled native bitmaps.
            native_slots: Arc::new(Semaphore::new(2)),
            recent: Default::default(),
        }
    }

    pub fn registered_providers(&self) -> BTreeSet<&'static str> {
        bs_core::ProviderRegistry::all()
            .iter()
            .filter_map(|p| local_engine(p.key).map(|_| p.key))
            .chain(self.remote.registered_providers())
            .collect()
    }

    /// Only module recognition can fall back when the selected local files disappear.
    pub fn missing_files_fallback(asset: &ModelAsset) -> Option<(&'static str, &'static str)> {
        match asset.provider_key.as_str() {
            key if cfg!(windows) && matches!(local_engine(key), Some(LocalEngine::RapidOcr)) => {
                Some((WINDOWS_NATIVE_OCR, WINDOWS_NATIVE_OCR_NAME))
            }
            key if cfg!(target_os = "macos") && rapid_package(key).is_some() => {
                Some(("macos-vision-ocr", "macOS Vision OCR"))
            }
            _ => None,
        }
    }

    pub async fn recognize(
        &self,
        module_id: ModuleId,
        image_bytes: &[u8],
    ) -> Result<OcrResult, ProviderError> {
        self.recognize_inner(
            Request::Module(module_id),
            "auto",
            ImageInput::Encoded(image_bytes),
        )
        .await
    }

    pub async fn recognize_frame(
        &self,
        module_id: ModuleId,
        frame: Arc<CapturedFrame>,
    ) -> Result<OcrResult, ProviderError> {
        self.recognize_inner(Request::Module(module_id), "auto", ImageInput::Frame(frame))
            .await
    }

    /// Explicit text extraction uses the chosen OCR even in vision mode.
    /// Revalidate the exact destination before any remote transmission.
    pub async fn recognize_submitted_frame(
        &self,
        module: ModuleId,
        frame: Arc<CapturedFrame>,
        submitted: &ModelPoolState,
    ) -> Result<OcrResult, ProviderError> {
        let target = TranslationOcrTarget::from_module(submitted, module, false)
            .ok_or(CoreError::InvalidBinding)?;
        self.recognize_frame_for_translation(&target, frame).await
    }

    pub async fn recognize_for_translation(
        &self,
        target: &TranslationOcrTarget,
        image_bytes: &[u8],
    ) -> Result<OcrResult, ProviderError> {
        self.recognize_inner(
            Request::Translation(target),
            "auto",
            ImageInput::Encoded(image_bytes),
        )
        .await
    }

    pub async fn recognize_frame_for_translation(
        &self,
        target: &TranslationOcrTarget,
        frame: Arc<CapturedFrame>,
    ) -> Result<OcrResult, ProviderError> {
        self.recognize_inner(
            Request::Translation(target),
            "auto",
            ImageInput::Frame(frame),
        )
        .await
    }

    pub async fn recognize_with_model(
        &self,
        model_id: &str,
        language: &str,
        image_bytes: &[u8],
    ) -> Result<OcrResult, ProviderError> {
        self.recognize_inner(
            Request::Model(model_id),
            language,
            ImageInput::Encoded(image_bytes),
        )
        .await
    }

    pub async fn probe(&self, model_id: &str) -> ModelTestResult {
        let started = Instant::now();
        let result = self
            .recognize_with_model(model_id, "auto", probe_png())
            .await
            .and_then(|result| {
                if result.lines.is_empty() {
                    Err(ProviderError::Upstream(
                        502,
                        "OCR 服务未识别出测试图片中的文字".into(),
                    ))
                } else {
                    Ok(result)
                }
            });
        let (sample_output, error_message) = match result {
            Ok(result) => (Some(result.full_text), None),
            Err(error) => (None, Some(error.to_string())),
        };
        ModelTestResult {
            ok: error_message.is_none(),
            latency_ms: elapsed_ms(started),
            sample_output,
            error_message,
        }
    }

    pub async fn unload_local(&self) {
        self.recent.clear();
        self.rapid.unload().await;
    }

    pub fn set_idle_timeout(&self, timeout: Duration) {
        self.rapid.set_idle_timeout(timeout);
    }

    async fn recognize_inner(
        &self,
        request: Request<'_>,
        language: &str,
        image: ImageInput<'_>,
    ) -> Result<OcrResult, ProviderError> {
        let started = Instant::now();
        let module = request.module();
        let trace = bs_providers::current_trace();
        let mut diagnostics = Operation::start_traced(trace, OperationKind::Ocr, module, started);
        let result = bs_providers::with_trace(
            trace,
            self.recognize_image(request, language, &image, started, &mut diagnostics),
        )
        .await;
        if let Some(mut diagnostics) = diagnostics {
            let outcome = match &result {
                Ok(result) => {
                    diagnostics.count(result.lines.len());
                    if module == Some(ModuleId::SilentOcr) && result.full_text.trim().is_empty() {
                        ErrorCode::Empty
                    } else {
                        ErrorCode::Ok
                    }
                }
                Err(error) => error.diagnostic_code(),
            };
            diagnostics.finish(outcome);
        }
        result
    }

    async fn recognize_image(
        &self,
        request: Request<'_>,
        language: &str,
        image: &ImageInput<'_>,
        started: Instant,
        diagnostics: &mut Option<Operation>,
    ) -> Result<OcrResult, ProviderError> {
        let meta = image.metadata()?;
        let store = self.store.clone();
        let secrets = self.secrets.clone();
        let module = request.module();
        let (id, expected) = match request {
            Request::Model(id) => (Some(id.to_owned()), None),
            Request::Module(_) => (None, None),
            Request::Translation(target) => (None, Some(target.clone())),
        };
        let resolve = move || -> Result<(ModelAsset, String, bool), StorageError> {
            let pool = if let Some(target) = &expected {
                let pool = target.current_pool(&store)?;
                target.validate(&pool)?;
                pool
            } else {
                store.pool()?
            };
            let (asset, language, allow_fallback) = if let Some(id) = id.as_deref() {
                (pool.asset(id)?, "auto", false)
            } else {
                let module = module.ok_or(CoreError::InvalidBinding)?;
                let resolved = pool
                    .resolve_module_ocr(module)
                    .ok_or(CoreError::InvalidBinding)?;
                (
                    resolved.asset,
                    if module == ModuleId::SilentOcr {
                        "auto"
                    } else {
                        pool.bindings()[&module].source_language.as_str()
                    },
                    module != ModuleId::SilentOcr
                        || pool.bindings()[&module].allow_native_fallback
                        || resolved.follows_default,
                )
            };
            if asset.kind != ModelKind::Ocr || !bs_core::ProviderRegistry::supports_asset(asset) {
                return Err(CoreError::UnknownProvider.into());
            }
            Ok((asset.clone(), language.into(), allow_fallback))
        };
        let (asset, bound_language, allow_fallback, local, credentials) =
            tokio::task::spawn_blocking(move || {
                let (asset, language, allow_fallback) = resolve()?;
                let local = local_engine(&asset.provider_key);
                if local.is_some() {
                    return Ok::<_, StorageError>((asset, language, allow_fallback, local, None));
                }
                let (current, credentials) =
                    secrets.resolve_with(|| resolve().map(|(current, _, _)| current))?;
                if asset != current {
                    return Err(CoreError::InvalidBinding.into());
                }
                Ok((current, language, allow_fallback, None, Some(credentials)))
            })
            .await
            .map_err(|_| worker_error())?
            .map_err(|error| match (&request, &error) {
                (Request::Translation(_), StorageError::Domain(CoreError::InvalidBinding)) => {
                    changed_target()
                }
                _ => error.into(),
            })?;
        let language = if module.is_some() {
            &bound_language
        } else {
            language
        };
        if let Some(diagnostics) = diagnostics {
            diagnostics.model(&asset);
        }
        let mut engine_id = asset.id.clone();
        let mut engine_name = asset.name.clone();
        // Re-resolve bindings and validate image metadata on every request.
        // No encoded files, silent OCR, remote engines, or fallback results are reused.
        let reusable = match (image, module, local) {
            (ImageInput::Frame(frame), Some(ModuleId::Capture), Some(engine)) => {
                Some((frame, engine))
            }
            _ => None,
        };
        if let Some((frame, engine)) = reusable
            && let Some(mut cached) = self.recent.lookup(frame, &asset, language)
            && (matches!(engine, LocalEngine::Native) || self.rapid.extension_files_present(&asset))
        {
            bs_providers::current_trace().step(Stage::OcrReused);
            cached.latency_ms = elapsed_ms(started);
            return Ok(cached);
        }
        let mut session = None;
        let (lines, word_pairs) = match local {
            Some(LocalEngine::RapidOcr) => {
                let result = match image {
                    ImageInput::Encoded(bytes) => {
                        self.rapid.recognize(&asset, bytes.to_vec()).await
                    }
                    ImageInput::Frame(frame) => self
                        .rapid
                        .recognize_frame_watched(&asset, frame.clone())
                        .await
                        .map(|(lines, status)| {
                            session = Some(status);
                            lines
                        }),
                };
                match result {
                    Err(error @ ProviderError::NotInstalled(_)) if allow_fallback => {
                        let Some((id, name)) = Self::missing_files_fallback(&asset) else {
                            return Err(error);
                        };
                        bs_providers::current_trace()
                            .outcome(Stage::OcrFallback, ErrorCode::Fallback);
                        engine_id = id.into();
                        engine_name = name.into();
                        if let Some(diagnostics) = diagnostics {
                            diagnostics.native_ocr();
                        }
                        recognize_native(&self.native_slots, image, language).await?
                    }
                    result => (result?, Vec::new()),
                }
            }
            Some(LocalEngine::Native) => {
                if cfg!(windows) {
                    engine_id = WINDOWS_NATIVE_OCR.into();
                    engine_name = WINDOWS_NATIVE_OCR_NAME.into();
                }
                recognize_native(&self.native_slots, image, language).await?
            }
            None => {
                let (bytes, mime_type) = image.remote_payload(meta.mime_type).await?;
                // Encoding a frame can yield. Recheck the live binding just
                // before dispatch, then use only the already validated asset.
                if let Request::Translation(target) = request {
                    target.verify(&self.store)?;
                }
                let lines = self
                    .remote
                    .recognize(&RemoteOcrContext {
                        asset: &asset,
                        secrets: credentials.as_deref().ok_or(CoreError::UnknownProvider)?,
                        image_bytes: bytes.as_ref(),
                        mime_type,
                        image_width: meta.width,
                        image_height: meta.height,
                    })
                    .await?;
                (lines, Vec::new())
            }
        };
        let layout = Instant::now();
        let (lines, full_text) = layout_page(bs_core::OcrPage::new(lines), image, meta).await?;
        bs_providers::current_trace().duration(Stage::OcrLayout, layout.elapsed());
        let result = OcrResult {
            lines,
            word_pairs,
            full_text,
            engine_id,
            engine_name,
            latency_ms: elapsed_ms(started),
        };
        if let Some((frame, _)) = reusable {
            self.recent.save(frame, asset, language, session, &result);
        }
        Ok(result)
    }
}

async fn layout_page(
    page: bs_core::OcrPage,
    input: &ImageInput<'_>,
    meta: bs_core::ImagePayloadMeta,
) -> Result<(Vec<bs_core::OcrLine>, String), ProviderError> {
    if !page.needs_pixels() {
        return Ok(page.finish(None));
    }
    let bytes = match input {
        ImageInput::Frame(frame) => {
            return Ok(page.finish(Some((frame.width, frame.height, &frame.rgba))));
        }
        // A second decode is only worthwhile for a plausible gutter.
        // Cap additional decoded storage for large document pages.
        ImageInput::Encoded(_) if u64::from(meta.width) * u64::from(meta.height) > 16_777_216 => {
            return Ok(page.finish(None));
        }
        ImageInput::Encoded(bytes) => bytes.to_vec(),
    };
    tokio::task::spawn_blocking(move || {
        let pixels = layout_pixels(&bytes, meta);
        // A provider can recognize formats the local decoder cannot.
        // Keep its original row order in that case.
        page.finish(
            pixels
                .as_ref()
                .map(|img| (img.width(), img.height(), img.as_raw().as_slice())),
        )
    })
    .await
    .map_err(|_| worker_error())
}

fn layout_pixels(bytes: &[u8], meta: bs_core::ImagePayloadMeta) -> Option<image::RgbaImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(meta.width);
    limits.max_image_height = Some(meta.height);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    Some(reader.decode().ok()?.into_rgba8())
}

// A BMP file and a capture of its pixels must both be usable by PNG-based
// remote OCR engines. Keep the resolution and leave other payloads untouched.
async fn remote_payload<'a>(
    image: &'a [u8],
    mime_type: &'static str,
) -> Result<(std::borrow::Cow<'a, [u8]>, &'static str), ProviderError> {
    if mime_type != "image/bmp" {
        return Ok((image.into(), mime_type));
    }
    let bmp = image.to_vec();
    let png = tokio::task::spawn_blocking(move || {
        use image::{ImageFormat, ImageReader};
        use std::io::Cursor;
        let decoded = ImageReader::with_format(Cursor::new(bmp), ImageFormat::Bmp)
            .decode()
            .map_err(|_| CoreError::InvalidImageFormat)?;
        let mut buffer = Cursor::new(Vec::new());
        decoded
            .write_to(&mut buffer, ImageFormat::Png)
            .map_err(|_| CoreError::InvalidImageFormat)?;
        let png = buffer.into_inner();
        validate_image_payload(&png)?;
        Ok::<_, CoreError>(png)
    })
    .await
    .map_err(|_| worker_error())??;
    Ok((png.into(), "image/png"))
}

async fn recognize_native(
    slots: &Arc<Semaphore>,
    image: &ImageInput<'_>,
    language: &str,
) -> Result<(Vec<bs_core::OcrLine>, Vec<bs_core::OcrWordPair>), ProviderError> {
    let language = language.to_owned();
    // The Tokio request scope is not inherited by the blocking WinRT worker.
    #[cfg(windows)]
    let trace = bs_providers::current_trace();
    let result = match image {
        ImageInput::Encoded(bytes) => {
            native_worker(
                slots,
                || bytes.to_vec(),
                move |bytes| {
                    #[cfg(windows)]
                    let result = match native_patch(&bytes) {
                        Some(patch) => {
                            WindowsNativeOcr.frame_with_words_traced(&patch, &language, trace)
                        }
                        None => WindowsNativeOcr.image_with_words_traced(&bytes, &language, trace),
                    };
                    #[cfg(not(windows))]
                    let result = PlatformBundle.recognize_image(&bytes, &language);
                    Ok(result)
                },
            )
            .await?
        }
        ImageInput::Frame(frame) => {
            native_worker(
                slots,
                || frame.clone(),
                move |frame| {
                    #[cfg(windows)]
                    let result = {
                        let patch =
                            crate::contrast::enhance(frame.width, frame.height, &frame.rgba);
                        WindowsNativeOcr.frame_with_words_traced(
                            patch.as_ref().unwrap_or(&frame),
                            &language,
                            trace,
                        )
                    };
                    #[cfg(not(windows))]
                    let result = PlatformBundle.recognize_image(&encode_frame(&frame)?, &language);
                    Ok(result)
                },
            )
            .await?
        }
    };
    #[cfg(not(windows))]
    let result = result.map(|lines| (lines, Vec::new()));
    result.map_err(|error| match error {
        bs_platform::PlatformError::Unavailable(message)
        | bs_platform::PlatformError::Unsupported(message) => {
            ProviderError::NotInstalled(message.into())
        }
        _ => worker_error(),
    })
}

async fn native_worker<I: Send + 'static, T: Send + 'static>(
    slots: &Arc<Semaphore>,
    copy_input: impl FnOnce() -> I,
    recognize: impl FnOnce(I) -> Result<T, ProviderError> + Send + 'static,
) -> Result<T, ProviderError> {
    let trace = bs_providers::current_trace();
    let queued = Instant::now();
    let permit = slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| worker_error())?;
    let input = copy_input();
    let (reply, result) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        // Dropping the caller cannot stop an active OS call. Keep its slot until
        // the call returns, and skip queued work if the caller already left.
        let _permit = permit;
        if reply.is_closed() {
            return;
        }
        trace.duration(Stage::OcrModelQueue, queued.elapsed());
        let started = Instant::now();
        let outcome = recognize(input);
        trace.duration(Stage::OcrInfer, started.elapsed());
        let _ = reply.send(outcome);
    });
    result.await.map_err(|_| worker_error())?
}

#[cfg(windows)]
fn native_patch(bytes: &[u8]) -> Option<CapturedFrame> {
    let meta = validate_image_payload(bytes).ok()?;
    if meta.mime_type != "image/png" || !crate::contrast::candidate(meta.width, meta.height) {
        return None;
    }
    let image = layout_pixels(bytes, meta)?;
    crate::contrast::enhance(image.width(), image.height(), image.as_raw())
}

fn changed_target() -> ProviderError {
    ProviderError::Validation("OCR 设置已更改或待确认，请确认识别服务后重新提交".into())
}

fn worker_error() -> ProviderError {
    ProviderError::Upstream(502, "OCR 工作线程异常，请稍后重试".into())
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::{CapturedFrame, ImageInput, native_worker, remote_payload};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    use std::{io::Cursor, sync::Arc};
    use tokio::sync::{Semaphore, oneshot};

    async fn bounded<F: Future>(work: F) -> F::Output {
        tokio::time::timeout(std::time::Duration::from_secs(10), work)
            .await
            .expect("native OCR worker did not release its slot or respond")
    }

    #[tokio::test]
    async fn cancelled_native_call_keeps_its_slot_until_the_os_returns() {
        let slots = Arc::new(Semaphore::new(2));
        let (started, ready) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        let mut first = Box::pin(native_worker(
            &slots,
            || (),
            move |()| {
                started.send(()).unwrap();
                wait.blocking_recv().unwrap();
                Ok(())
            },
        ));
        tokio::select! {
            result = &mut first => panic!("unexpected completion: {result:?}"),
            result = bounded(ready) => result.unwrap(),
        }
        drop(first);
        assert_eq!(slots.available_permits(), 1);

        // A retry can use the other slot. Further callers must wait before copying.
        let other = slots.try_acquire().unwrap();
        let frame = Arc::new(vec![1u8; 4096]);
        let mut retry = Box::pin(native_worker(&slots, || frame.clone(), Ok));
        tokio::select! {
            biased;
            result = &mut retry => panic!("retry bypassed the limit: {result:?}"),
            () = std::future::ready(()) => (),
        }
        assert_eq!(Arc::strong_count(&frame), 1);
        drop(retry);
        drop(other);
        assert_eq!(bounded(native_worker(&slots, || 17, Ok)).await.unwrap(), 17);
        release.send(()).unwrap();
        let _all = bounded(slots.acquire_many(2)).await.unwrap();
        assert_eq!(Arc::strong_count(&frame), 1);
    }

    #[test]
    fn cancelled_native_work_in_the_blocking_queue_skips_inference() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let slots = Arc::new(Semaphore::new(1));
            let (release, wait) = oneshot::channel();
            let (started, ready) = oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                wait.blocking_recv().unwrap();
            });
            bounded(ready).await.unwrap();
            let (ran, observed) = oneshot::channel();
            let mut queued = Box::pin(native_worker(
                &slots,
                || (),
                move |()| {
                    ran.send(()).unwrap();
                    Ok(())
                },
            ));
            tokio::select! {
                biased;
                result = &mut queued => panic!("unexpected completion: {result:?}"),
                () = std::future::ready(()) => (),
            }
            assert_eq!(slots.available_permits(), 0);
            drop(queued);
            release.send(()).unwrap();
            bounded(blocker).await.unwrap();
            assert!(bounded(observed).await.is_err());
            assert_eq!(bounded(native_worker(&slots, || 21, Ok)).await.unwrap(), 21);
        });
    }

    #[tokio::test]
    async fn remote_capture_converts_rgba_to_lossless_png() {
        let pixels =
            image::RgbaImage::from_fn(11, 7, |x, y| image::Rgba([x as u8, y as u8, 200, 121]));
        let raw = ImageInput::Frame(
            CapturedFrame {
                width: pixels.width(),
                height: pixels.height(),
                rgba: pixels.as_raw().clone(),
            }
            .into(),
        );
        let meta = raw.metadata().unwrap();
        assert_eq!((meta.width, meta.height), pixels.dimensions());
        let (payload, mime) = raw.remote_payload(meta.mime_type).await.unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(
            image::load_from_memory(&payload).unwrap().into_rgba8(),
            pixels
        );
    }

    #[tokio::test]
    async fn remote_bmp_uses_lossless_png_at_the_original_resolution() {
        let pixels = RgbImage::from_fn(11, 7, |x, y| Rgb([x as u8, y as u8, 200]));
        let mut bmp = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(pixels.clone())
            .write_to(&mut bmp, ImageFormat::Bmp)
            .unwrap();
        let (png, mime) = remote_payload(bmp.get_ref(), "image/bmp").await.unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(
            image::load_from_memory_with_format(&png, ImageFormat::Png)
                .unwrap()
                .to_rgb8(),
            pixels
        );
        let (unchanged, _) = remote_payload(&png, mime).await.unwrap();
        assert!(matches!(unchanged, std::borrow::Cow::Borrowed(_)));
    }
}
