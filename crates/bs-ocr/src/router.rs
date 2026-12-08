use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use bs_core::{
    CoreError, ModelAsset, ModelKind, ModuleId, OcrResult,
    catalog::{
        RAPID_DEFAULT, RAPID_MULTILANG, RAPID_V5_SERVER, RAPID_V6_MEDIUM, WINDOWS_NATIVE_OCR,
        WINDOWS_NATIVE_OCR_NAME,
    },
    validate_image_payload,
};
use bs_platform::{
    NativeOcr, PlatformBundle,
    diagnostics::{ErrorCode, Operation, OperationKind},
};
use bs_providers::{
    ModelTestResult, ProviderError, TranslationHttpClient,
    ocr::{RemoteOcrContext, RemoteOcrEngines},
};
use bs_storage::{JsonSettingsStore, SecretStore, StorageError};

use crate::{RapidOcrSlot, probe_png};

#[derive(Clone, Copy)]
enum LocalEngine {
    RapidOcr,
    Native,
}

const LOCAL: [(&str, LocalEngine); 5] = [
    (RAPID_DEFAULT, LocalEngine::RapidOcr),
    (RAPID_V6_MEDIUM, LocalEngine::RapidOcr),
    (RAPID_V5_SERVER, LocalEngine::RapidOcr),
    (RAPID_MULTILANG, LocalEngine::RapidOcr),
    (WINDOWS_NATIVE_OCR, LocalEngine::Native),
];

pub struct OcrPoolRouter {
    store: Arc<JsonSettingsStore>,
    secrets: Arc<SecretStore>,
    remote: RemoteOcrEngines,
    rapid: RapidOcrSlot,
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
        }
    }

    pub fn registered_providers(&self) -> BTreeSet<&'static str> {
        LOCAL
            .into_iter()
            .map(|(key, _)| key)
            .chain(self.remote.registered_providers())
            .collect()
    }

    /// Only module recognition can fall back when the selected local files disappear.
    pub fn missing_files_fallback(asset: &ModelAsset) -> Option<(&'static str, &'static str)> {
        match asset.provider_key.as_str() {
            RAPID_DEFAULT | RAPID_MULTILANG | RAPID_V6_MEDIUM | RAPID_V5_SERVER
                if cfg!(windows) =>
            {
                Some((WINDOWS_NATIVE_OCR, WINDOWS_NATIVE_OCR_NAME))
            }
            RAPID_DEFAULT | RAPID_V6_MEDIUM | RAPID_V5_SERVER if cfg!(target_os = "macos") => {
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
        self.recognize_inner(None, Some(module_id), "auto", image_bytes)
            .await
    }

    pub async fn recognize_with_model(
        &self,
        model_id: &str,
        language: &str,
        image_bytes: &[u8],
    ) -> Result<OcrResult, ProviderError> {
        self.recognize_inner(Some(model_id), None, language, image_bytes)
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
        self.rapid.unload().await;
    }

    pub fn set_idle_timeout(&self, timeout: Duration) {
        self.rapid.set_idle_timeout(timeout);
    }

    async fn recognize_inner(
        &self,
        id: Option<&str>,
        module: Option<ModuleId>,
        language: &str,
        image: &[u8],
    ) -> Result<OcrResult, ProviderError> {
        let started = Instant::now();
        let mut diagnostics = Operation::start(OperationKind::Ocr, module, started);
        let result = self
            .recognize_image(id, module, language, image, started, &mut diagnostics)
            .await;
        if let Some(mut diagnostics) = diagnostics {
            let outcome = match &result {
                Ok(result) => {
                    diagnostics.count(result.lines.len());
                    ErrorCode::Ok
                }
                Err(error) => error.diagnostic_code(),
            };
            diagnostics.finish(outcome);
        }
        result
    }

    async fn recognize_image(
        &self,
        id: Option<&str>,
        module: Option<ModuleId>,
        language: &str,
        image: &[u8],
        started: Instant,
        diagnostics: &mut Option<Operation>,
    ) -> Result<OcrResult, ProviderError> {
        let meta = validate_image_payload(image)?;
        let store = self.store.clone();
        let secrets = self.secrets.clone();
        let id = id.map(str::to_owned);
        let resolve = move || -> Result<(ModelAsset, String), StorageError> {
            let pool = store.pool()?;
            let (id, language) = if let Some(id) = id.as_deref() {
                (id, "auto")
            } else {
                let binding = module
                    .and_then(|module| pool.bindings().get(&module))
                    .ok_or(CoreError::InvalidBinding)?;
                (
                    binding
                        .ocr_model_id
                        .as_deref()
                        .ok_or(CoreError::InvalidBinding)?,
                    binding.source_language.as_str(),
                )
            };
            let asset = pool.asset(id)?;
            if asset.kind != ModelKind::Ocr {
                return Err(CoreError::UnknownProvider.into());
            }
            Ok((asset.clone(), language.into()))
        };
        let (asset, bound_language, local, credentials) = tokio::task::spawn_blocking(move || {
            let (asset, language) = resolve()?;
            let local = LOCAL
                .into_iter()
                .find_map(|(key, engine)| (key == asset.provider_key).then_some(engine));
            if local.is_some() {
                return Ok::<_, StorageError>((asset, language, local, None));
            }
            let (current, credentials) =
                secrets.resolve_with(|| resolve().map(|(current, _)| current))?;
            if asset != current {
                return Err(CoreError::InvalidBinding.into());
            }
            Ok((current, language, None, Some(credentials)))
        })
        .await
        .map_err(|_| worker_error())??;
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
        let lines = match local {
            Some(LocalEngine::RapidOcr) => {
                match self.rapid.recognize(&asset, image.to_vec()).await {
                    Err(error @ ProviderError::NotInstalled(_)) if module.is_some() => {
                        let Some((id, name)) = Self::missing_files_fallback(&asset) else {
                            return Err(error);
                        };
                        engine_id = id.into();
                        engine_name = name.into();
                        if let Some(diagnostics) = diagnostics {
                            diagnostics.native_ocr();
                        }
                        recognize_native(image, language).await?
                    }
                    result => result?,
                }
            }
            Some(LocalEngine::Native) => {
                if cfg!(windows) {
                    engine_id = WINDOWS_NATIVE_OCR.into();
                    engine_name = WINDOWS_NATIVE_OCR_NAME.into();
                }
                recognize_native(image, language).await?
            }
            None => {
                let (bytes, mime_type) = remote_payload(image, meta.mime_type).await?;
                self.remote
                    .recognize(&RemoteOcrContext {
                        asset: &asset,
                        secrets: credentials.as_deref().ok_or(CoreError::UnknownProvider)?,
                        image_bytes: bytes.as_ref(),
                        mime_type,
                        image_width: meta.width,
                        image_height: meta.height,
                    })
                    .await?
            }
        };
        let (lines, full_text) = bs_core::reading_order(lines);
        Ok(OcrResult {
            lines,
            full_text,
            engine_id,
            engine_name,
            latency_ms: elapsed_ms(started),
        })
    }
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
    image: &[u8],
    language: &str,
) -> Result<Vec<bs_core::OcrLine>, ProviderError> {
    let image = image.to_vec();
    let language = language.to_owned();
    tokio::task::spawn_blocking(move || PlatformBundle.recognize_image(&image, &language))
        .await
        .map_err(|_| worker_error())?
        .map_err(|error| match error {
            bs_platform::PlatformError::Unavailable(message)
            | bs_platform::PlatformError::Unsupported(message) => {
                ProviderError::NotInstalled(message.into())
            }
            _ => worker_error(),
        })
}

fn worker_error() -> ProviderError {
    ProviderError::Upstream(502, "OCR 工作线程异常，请稍后重试".into())
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::remote_payload;
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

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
