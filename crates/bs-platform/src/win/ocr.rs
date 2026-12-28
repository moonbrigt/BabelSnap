use std::sync::OnceLock;

use bs_core::{OcrLine, OcrQuad, OcrWordPair, validate_image_payload};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapBufferAccessMode, BitmapDecoder, BitmapInterpolationMode,
        BitmapPixelFormat, BitmapTransform, ColorManagementMode, ExifOrientationMode,
        SoftwareBitmap,
    },
    Media::Ocr::OcrEngine,
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    Win32::{
        Foundation::{E_INVALIDARG, RPC_E_CHANGED_MODE},
        Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA,
            IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeCubic,
            WICBitmapPaletteTypeCustom,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoIncrementMTAUsage},
            WinRT::{IMemoryBufferByteAccess, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        },
    },
    core::{HRESULT, HSTRING, Interface},
};

use crate::{
    CapturedFrame, NativeOcr, PlatformError,
    diagnostics::{Detail, ErrorCode, Stage, Trace},
};

#[derive(Debug, Default)]
pub struct WindowsNativeOcr;

impl NativeOcr for WindowsNativeOcr {
    fn available_languages(&self) -> Result<Vec<String>, PlatformError> {
        on_mta(
            Trace::start(),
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
        self.image_with_words(image, language).map(|page| page.0)
    }

    fn recognize_frame(
        &self,
        frame: &CapturedFrame,
        language: &str,
    ) -> Result<Vec<OcrLine>, PlatformError> {
        self.frame_with_words(frame, language).map(|page| page.0)
    }
}

impl WindowsNativeOcr {
    pub fn image_with_words(
        &self,
        image: &[u8],
        language: &str,
    ) -> Result<(Vec<OcrLine>, Vec<OcrWordPair>), PlatformError> {
        self.image_with_words_traced(image, language, Trace::start())
    }

    pub fn image_with_words_traced(
        &self,
        image: &[u8],
        language: &str,
        trace: Trace,
    ) -> Result<(Vec<OcrLine>, Vec<OcrWordPair>), PlatformError> {
        let meta = validate_image_payload(image)
            .map_err(|_| PlatformError::Unavailable("图片格式或尺寸不适合 Windows OCR"))?;
        recognize(trace, meta.width, meta.height, language, |scale| {
            decode_bitmap(image, meta.width, meta.height, scale)
        })
    }

    pub fn frame_with_words(
        &self,
        frame: &CapturedFrame,
        language: &str,
    ) -> Result<(Vec<OcrLine>, Vec<OcrWordPair>), PlatformError> {
        self.frame_with_words_traced(frame, language, Trace::start())
    }

    pub fn frame_with_words_traced(
        &self,
        frame: &CapturedFrame,
        language: &str,
        trace: Trace,
    ) -> Result<(Vec<OcrLine>, Vec<OcrWordPair>), PlatformError> {
        frame
            .validate_ocr_pixels()
            .map_err(|_| PlatformError::Unavailable("图片格式或尺寸不适合 Windows OCR"))?;
        recognize(trace, frame.width, frame.height, language, |scale| {
            rgba_bitmap(frame, scale)
        })
    }
}

fn recognize(
    trace: Trace,
    width: u32,
    height: u32,
    language: &str,
    prepare: impl FnOnce(u32) -> windows::core::Result<SoftwareBitmap> + Send,
) -> Result<(Vec<OcrLine>, Vec<OcrWordPair>), PlatformError> {
    on_mta(
        trace,
        || {
            let limit = OcrEngine::MaxImageDimension()?;
            if width > limit || height > limit {
                return Ok(Err(PlatformError::Unavailable(
                    "图片超过 Windows OCR 尺寸限制，请裁剪后重试",
                )));
            }
            let engine = if language.eq_ignore_ascii_case("auto") || language.trim().is_empty() {
                OcrEngine::TryCreateFromUserProfileLanguages().or_else(|_| {
                    let languages = OcrEngine::AvailableRecognizerLanguages()?;
                    OcrEngine::TryCreateFromLanguage(&languages.GetAt(0)?)
                })
            } else {
                OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(
                    language,
                ))?)
            };
            let engine = match engine {
                Ok(engine) => engine,
                Err(failure) => {
                    return Ok(Err(winrt_error(
                        trace,
                        failure,
                        "Windows OCR 缺少所选语言，请安装系统 OCR 语言包",
                    )));
                }
            };
            let scale = ocr_scale(width, height, limit);
            let bitmap = prepare(scale)?;
            let result = engine.RecognizeAsync(&bitmap)?.join()?;
            let mut output = Vec::new();
            let mut pairs = Vec::new();
            for line in result.Lines()? {
                let mut bounds = Vec::new();
                let words = line.Words()?;
                for word in &words {
                    let rect = word.BoundingRect()?;
                    bounds.push(original_quad(
                        [rect.X, rect.Y, rect.Width, rect.Height],
                        scale,
                    ));
                }
                if let Some(line_box) = OcrQuad::enclosing(&bounds) {
                    let text = clean_spacing(&line.Text()?.to_string_lossy());
                    if let Some(pair) = leading_zero(&bounds, &text, |i| {
                        Some(words.GetAt(i).ok()?.Text().ok()?.to_string_lossy())
                    }) {
                        pairs.push(pair);
                    }
                    output.push(OcrLine {
                        text,
                        bounds: line_box,
                        confidence: None,
                    });
                }
            }
            Ok(Ok((output, pairs)))
        },
        "Windows OCR 无法识别图片，请检查图片格式和系统 OCR 语言包",
    )?
}

fn decode_bitmap(
    bytes: &[u8],
    width: u32,
    height: u32,
    scale: u32,
) -> windows::core::Result<SoftwareBitmap> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
    let format = BitmapPixelFormat::Bgra8;
    let alpha = BitmapAlphaMode::Premultiplied;
    if scale == 2 {
        let transform = BitmapTransform::new()?;
        transform.SetScaledWidth(width * scale)?;
        transform.SetScaledHeight(height * scale)?;
        transform.SetInterpolationMode(BitmapInterpolationMode::Cubic)?;
        decoder
            .GetSoftwareBitmapTransformedAsync(
                format,
                alpha,
                &transform,
                ExifOrientationMode::IgnoreExifOrientation,
                ColorManagementMode::DoNotColorManage,
            )?
            .join()
    } else {
        decoder
            .GetSoftwareBitmapConvertedAsync(format, alpha)?
            .join()
    }
}

fn rgba_bitmap(frame: &CapturedFrame, scale: u32) -> windows::core::Result<SoftwareBitmap> {
    let (width, height) = (frame.width * scale, frame.height * scale);
    with_bitmap_pixels(width, height, |stride, output| {
        if scale == 1 {
            let row_bytes = width as usize * 4;
            for (src, dst) in frame
                .rgba
                .chunks_exact(row_bytes)
                .zip(output.chunks_mut(stride as usize))
            {
                for (rgba, bgra) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0)
                {
                    let alpha = u16::from(rgba[3]);
                    let premultiply = |c: u8| ((u16::from(c) * alpha + 127) / 255) as u8;
                    *bgra = [
                        premultiply(rgba[2]),
                        premultiply(rgba[1]),
                        premultiply(rgba[0]),
                        rgba[3],
                    ];
                }
            }
            return Ok(());
        }

        // Use the same cubic WIC scaling and premultiplied destination as the PNG path.
        let mut bgra = frame.rgba.clone();
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        // SAFETY: The bitmap dimensions and source stride match the validated frame.
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let source = factory.CreateBitmapFromMemory(
                frame.width,
                frame.height,
                &GUID_WICPixelFormat32bppBGRA,
                frame.width * 4,
                &bgra,
            )?;
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, width, height, WICBitmapInterpolationModeCubic)?;
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            converter.CopyPixels(std::ptr::null(), stride, output)
        }
    })
}

fn with_bitmap_pixels(
    width: u32,
    height: u32,
    fill: impl FnOnce(u32, &mut [u8]) -> windows::core::Result<()>,
) -> windows::core::Result<SoftwareBitmap> {
    let bitmap = SoftwareBitmap::CreateWithAlpha(
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
        BitmapAlphaMode::Premultiplied,
    )?;
    {
        let lock = bitmap.LockBuffer(BitmapBufferAccessMode::Write)?;
        let plane = lock.GetPlaneDescription(0)?;
        let reference = lock.CreateReference()?;
        let access = reference.cast::<IMemoryBufferByteAccess>()?;
        let (mut ptr, mut capacity) = (std::ptr::null_mut(), 0);
        // SAFETY: Both output pointers are writable and the lock keeps the buffer alive.
        unsafe { access.GetBuffer(&mut ptr, &mut capacity)? };
        let invalid = || windows::core::Error::from_hresult(E_INVALIDARG);
        let start = u32::try_from(plane.StartIndex).map_err(|_| invalid())?;
        let stride = u32::try_from(plane.Stride).map_err(|_| invalid())?;
        let end =
            u64::from(start) + u64::from(stride) * u64::from(height - 1) + u64::from(width * 4);
        if ptr.is_null() || stride < width * 4 || end > u64::from(capacity) {
            return Err(invalid());
        }
        // SAFETY: The write lock is exclusive and the requested range lies inside the live buffer.
        let output = unsafe {
            let ptr = ptr.add(start as usize);
            let len = end as usize - start as usize;
            ptr.write_bytes(0, len);
            std::slice::from_raw_parts_mut(ptr, len)
        };
        fill(stride, output)?;
    }
    Ok(bitmap)
}

fn ocr_scale(width: u32, height: u32, limit: u32) -> u32 {
    // Preserve the recognition scale shared by encoded inputs and screenshots.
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

// A possible symbol must be a separate WinRT word. Cross-check the
// complete remainder before using its union as a text region.
fn leading_zero(
    bounds: &[OcrQuad],
    text: &str,
    mut word: impl FnMut(u32) -> Option<String>,
) -> Option<OcrWordPair> {
    let label = text.strip_prefix("0 ")?;
    let (first, rest) = bounds.split_first()?;
    if !(1..=128).contains(&rest.len()) || label.is_empty() || word(0)? != "0" {
        return None;
    }
    let mut body = word(1)?;
    if rest.len() > 1 {
        let (_, _, _, height) = OcrQuad::enclosing(rest)?.bounding_rect();
        let mut edge = None;
        let mut prior_tight = false;
        for q in rest {
            let (x, y, w, h) = q.bounding_rect();
            if q.estimated
                || ![x, y, w, h].iter().all(|v| v.is_finite())
                || w <= 0.
                || h <= 0.
                || edge.is_some_and(|right| x - right > height || x + w <= right)
            {
                return None;
            }
            // A full glyph can be missing in a wide gap. Conversely, a
            // Latin word may be split into three almost touching boxes.
            // Preserve the raw request in either case. CJK words normally
            // touch and must not be judged by Latin spacing.
            let tight = edge.is_some_and(|right| x - right < height / 8.);
            if tight && prior_tight && label.contains(|c: char| c.is_ascii_alphabetic()) {
                return None;
            }
            prior_tight = tight;
            edge = Some(x + w);
        }
        for i in 2..bounds.len() {
            body.push(' ');
            body.push_str(&word(i as u32)?);
        }
        body = clean_spacing(&body);
    }
    if body != label {
        return None;
    }
    Some(OcrWordPair {
        first: *first,
        second: OcrQuad::enclosing(rest)?,
        text: text.to_owned(),
    })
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
        // Each successful initialization is balanced by the guard on this thread.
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

fn winrt_error(
    trace: Trace,
    failure: windows::core::Error,
    message: &'static str,
) -> PlatformError {
    trace.report(
        Stage::NativeOcr,
        ErrorCode::Unavailable,
        Detail::Hresult(failure.code().0),
    );
    PlatformError::Unavailable(message)
}

fn on_mta<T: Send>(
    trace: Trace,
    action: impl FnOnce() -> windows::core::Result<T> + Send,
    error: &'static str,
) -> Result<T, PlatformError> {
    let failed = |failure| winrt_error(trace, failure, error);
    match Apartment::enter() {
        Ok(_apartment) => return action().map_err(failed),
        Err(failure) if failure.code() == RPC_E_CHANGED_MODE => {}
        Err(e) => return Err(failed(e)),
    }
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
            .map_err(failed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_symbol_requires_exact_independent_words_and_matching_remainder() {
        let bounds = [
            OcrQuad::from_rect(16., 22., 27., 27.),
            OcrQuad::from_rect(68., 25., 20., 20.),
            OcrQuad::from_rect(91., 26., 19., 19.),
            OcrQuad::from_rect(113., 41., 4., 6.),
        ];
        let probe = |text: &str, words: &[&str]| {
            leading_zero(&bounds[..words.len()], text, |i| {
                Some(words.get(i as usize)?.to_string())
            })
        };
        let zh = probe("0 如果，", &["0", "如", "果", "，"]).unwrap();
        assert_eq!(zh.first, bounds[0]);
        assert_eq!(zh.second.bounding_rect(), (68., 25., 49., 22.));
        assert_eq!(probe("0 Send", &["0", "Send"]).unwrap().second, bounds[1]);
        assert!(probe("0 If so,", &["0", "If", "so,"]).is_some());
        assert!(probe("0 If so,", &["0 If", "so,"]).is_none());
        assert!(probe("0 If so,", &["0", "If", "no,"]).is_none());
        assert!(probe("0 Send", &["O", "Send"]).is_none());
        assert!(probe("0 Send", &["0", "Se", "nd"]).is_none());
        assert!(probe("0", &["0"]).is_none());
        assert!(leading_zero(&bounds, "0 如果，", |_| None).is_none());
        for last in [
            OcrQuad::from_rect(350., 25., 55., 22.),
            OcrQuad::from_rect(93., 25., 0., 22.),
            OcrQuad::from_rect(42., 25., 12., 22.),
        ] {
            let words = ["0", "Merge", "Delete"];
            let pair = leading_zero(&[bounds[0], bounds[1], last], "0 Merge Delete", |i| {
                Some(words[i as usize].into())
            });
            assert!(pair.is_none());
        }
    }

    #[test]
    fn possible_missing_or_fragmented_words_do_not_authorize_a_new_overlay() {
        let first = OcrQuad::from_rect(16., 22., 27., 27.);
        let rect = |x, w| OcrQuad::from_rect(x, 25., w, 20.);
        let probe = |text: &str, boxes: &[OcrQuad]| {
            leading_zero(boxes, text, |i| {
                text.split_whitespace().nth(i as usize).map(str::to_owned)
            })
        };
        let spaced = [first, rect(68., 24.), rect(100., 32.), rect(139., 20.)];
        assert!(probe("0 Pin this item", &spaced).is_some());
        let missing = [first, rect(68., 18.), rect(109., 41.)];
        assert!(probe("0 Keep drafts", &missing).is_none());
        let split = [first, rect(68., 10.), rect(80., 25.), rect(107., 18.)];
        assert!(probe("0 P re view", &split).is_none());
        assert!(probe("0 P re view…", &split).is_none());
    }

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
