use std::sync::OnceLock;

use bs_core::{OcrLine, OcrQuad, validate_image_payload};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat,
        BitmapTransform, ColorManagementMode, ExifOrientationMode,
    },
    Media::Ocr::OcrEngine,
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    Win32::System::{
        Com::CoIncrementMTAUsage,
        WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    },
    core::{HRESULT, HSTRING},
};

use crate::{NativeOcr, PlatformError};

#[derive(Debug, Default)]
pub struct WindowsNativeOcr;

impl NativeOcr for WindowsNativeOcr {
    fn available_languages(&self) -> Result<Vec<String>, PlatformError> {
        on_mta(
            || {
                OcrEngine::AvailableRecognizerLanguages()?
                    .into_iter()
                    .map(|lang| Ok(lang.LanguageTag()?.to_string_lossy()))
                    .collect()
            },
            "无法读取 Windows OCR 语言，请检查系统语言包",
        )
    }

    fn recognize_image(&self, image: &[u8], language: &str) -> Result<Vec<OcrLine>, PlatformError> {
        let meta = validate_image_payload(image)
            .map_err(|_| PlatformError::Unavailable("图片格式或尺寸不适合 Windows OCR"))?;
        on_mta(
            || {
                let limit = OcrEngine::MaxImageDimension()?;
                if meta.width > limit || meta.height > limit {
                    return Ok(Err(PlatformError::Unavailable(
                        "图片超过 Windows OCR 尺寸限制，请裁剪后重试",
                    )));
                }
                let engine = if language.eq_ignore_ascii_case("auto") || language.trim().is_empty()
                {
                    OcrEngine::TryCreateFromUserProfileLanguages().or_else(|_| {
                        let languages = OcrEngine::AvailableRecognizerLanguages()?;
                        OcrEngine::TryCreateFromLanguage(&languages.GetAt(0)?)
                    })
                } else {
                    OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(
                        language,
                    ))?)
                };
                let Ok(engine) = engine else {
                    return Ok(Err(PlatformError::Unavailable(
                        "Windows OCR 缺少所选语言，请安装系统 OCR 语言包",
                    )));
                };
                let stream = InMemoryRandomAccessStream::new()?;
                let writer = DataWriter::CreateDataWriter(&stream)?;
                writer.WriteBytes(image)?;
                writer.StoreAsync()?.join()?;
                writer.DetachStream()?;
                stream.Seek(0)?;
                let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
                let scale = ocr_scale(meta.width, meta.height, limit);
                let format = BitmapPixelFormat::Bgra8;
                let alpha = BitmapAlphaMode::Premultiplied;
                let bitmap = if scale == 2 {
                    let transform = BitmapTransform::new()?;
                    transform.SetScaledWidth(meta.width * scale)?;
                    transform.SetScaledHeight(meta.height * scale)?;
                    transform.SetInterpolationMode(BitmapInterpolationMode::Cubic)?;
                    decoder
                        .GetSoftwareBitmapTransformedAsync(
                            format,
                            alpha,
                            &transform,
                            ExifOrientationMode::IgnoreExifOrientation,
                            ColorManagementMode::DoNotColorManage,
                        )?
                        .join()?
                } else {
                    decoder
                        .GetSoftwareBitmapConvertedAsync(format, alpha)?
                        .join()?
                };
                let result = engine.RecognizeAsync(&bitmap)?.join()?;
                let mut output = Vec::new();
                for line in result.Lines()? {
                    let mut bounds = Vec::new();
                    for word in line.Words()? {
                        let rect = word.BoundingRect()?;
                        bounds.push(original_quad(
                            [rect.X, rect.Y, rect.Width, rect.Height],
                            scale,
                        ));
                    }
                    if let Some(bounds) = OcrQuad::enclosing(&bounds) {
                        output.push(OcrLine {
                            text: clean_spacing(&line.Text()?.to_string_lossy()),
                            bounds,
                            confidence: None,
                        });
                    }
                }
                Ok(Ok(output))
            },
            "Windows OCR 无法识别图片，请检查图片格式和系统 OCR 语言包",
        )?
    }
}

fn ocr_scale(width: u32, height: u32, limit: u32) -> u32 {
    if width.min(height) <= 1800 && width.max(height) <= limit / 2 {
        2
    } else {
        1
    }
}

fn original_quad(rect: [f32; 4], scale: u32) -> OcrQuad {
    let [x, y, width, height] = rect.map(|value| f64::from(value) / f64::from(scale));
    OcrQuad::from_rect(x, y, width, height)
}

fn clean_spacing(line: &str) -> String {
    fn han(ch: char) -> bool {
        matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
    }
    let mut output = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut previous = None;
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            let mut spaces = String::new();
            spaces.push(ch);
            while let Some(space) = chars.next_if(|c| c.is_whitespace()) {
                spaces.push(space);
            }
            let next = chars.peek().copied();
            if next.is_some_and(|c| ",.;:!?)]，。！？；：、）】".contains(c))
                || (previous.is_some_and(han) && next.is_some_and(han))
            {
                continue;
            }
            output.push_str(&spaces);
        } else {
            previous = Some(ch);
            output.push(ch);
        }
    }
    output
}

struct Apartment;

impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        static MTA: OnceLock<Result<(), HRESULT>> = OnceLock::new();
        MTA.get_or_init(|| {
            // The windows crate caches agile activation factories for the life of the process.
            // Keep COM's MTA alive across worker exits so those factories remain valid.
            unsafe { CoIncrementMTAUsage() }
                .map(|_| ())
                .map_err(|error| error.code())
        })
        .map_err(windows::core::Error::from_hresult)?;
        // The dedicated worker has no preexisting COM apartment.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // This guard stays on the thread that successfully called RoInitialize.
        unsafe { RoUninitialize() };
    }
}

fn on_mta<T: Send>(
    action: impl FnOnce() -> windows::core::Result<T> + Send,
    error: &'static str,
) -> Result<T, PlatformError> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("babelsnap-winrt-ocr".into())
            .spawn_scoped(scope, move || {
                let _apartment = Apartment::enter()?;
                action()
            })
            .map_err(|_| PlatformError::Unavailable(error))?;
        worker
            .join()
            .map_err(|_| PlatformError::Unavailable(error))?
            .map_err(|_| PlatformError::Unavailable(error))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_word_boxes_return_to_original_image_coordinates() {
        assert_eq!(ocr_scale(1800, 2000, 4096), 2);
        assert_eq!(ocr_scale(1801, 2000, 4096), 1);
        assert_eq!(ocr_scale(1200, 2049, 4096), 1);
        let quad = original_quad([11., 15., 81., 33.], 2);
        assert_eq!(quad.bounding_rect(), (5.5, 7.5, 40.5, 16.5));
        assert_eq!(
            original_quad([11., 15., 81., 33.], 1).bounding_rect(),
            (11., 15., 81., 33.)
        );
    }

    #[test]
    fn removes_ocr_spaces_around_chinese_and_punctuation() {
        assert_eq!(
            clean_spacing("中  文 识 别 test words , OK ！ [done ]"),
            "中文识别 test words, OK！ [done]"
        );
        assert_eq!(
            clean_spacing("调用 API 后续 。 甲 乙 B"),
            "调用 API 后续。 甲乙 B"
        );
        assert_eq!(
            clean_spacing("Unicode  text (word )"),
            "Unicode  text (word)"
        );
    }
}
