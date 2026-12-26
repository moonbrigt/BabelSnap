use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use bs_core::{OcrLine, OcrPoint, OcrQuad};
use bs_platform::CapturedFrame;
use bs_providers::ProviderError;
use image::{ImageReader, Limits, RgbImage, imageops::FilterType};
use ort::{environment::Environment, session::Session, value::Tensor};

use crate::{RapidOcrBackend, RapidOcrFiles, RapidOcrSession};

mod batch;
mod dense;
#[cfg(all(test, windows))]
mod real_tests;
use batch::LineModels;

pub(crate) struct OnnxRapidOcr;

impl RapidOcrBackend for OnnxRapidOcr {
    fn load(&self, files: &RapidOcrFiles) -> Result<Box<dyn RapidOcrSession>, ProviderError> {
        Ok(Box::new(load_session(files, open_model)?))
    }
}

fn load_session(
    files: &RapidOcrFiles,
    open_model: impl Fn(&Environment, &Path) -> ort::Result<Session>,
) -> Result<OnnxSession, ProviderError> {
    let environment = runtime(files.detector.parent().ok_or_else(model_error)?)?;
    let detector = open_model(&environment, &files.detector).map_err(|_| model_error())?;
    let classifier = open_model(&environment, &files.classifier).map_err(|_| model_error())?;
    let recognizer = open_model(&environment, &files.recognizer).map_err(|_| model_error())?;
    let dictionary = fs::read_to_string(&files.dictionary).map_err(|_| model_error())?;
    let mut vocabulary = Vec::from([String::new()]); // CTC blank
    vocabulary.extend(
        dictionary
            .trim_start_matches('\u{feff}')
            .lines()
            .map(str::to_owned),
    );
    if vocabulary.len() < 2 {
        return Err(model_error());
    }
    if !vocabulary.iter().any(|entry| entry == " ") {
        vocabulary.push(" ".into());
    }
    let dimensions = |session: &Session| {
        let [input] = session.inputs() else {
            return Err(model_error());
        };
        let shape = input.dtype().tensor_shape().ok_or_else(model_error)?;
        let [batch, channels, height, width] = **shape else {
            return Err(model_error());
        };
        if (batch != -1 && batch != 1) || channels != 3 || height > 2048 || width > 2048 {
            return Err(model_error());
        }
        Ok((batch == -1, (height, width)))
    };
    // The shared PP-LCNet line orientation model accepts BGR 3x80x160 crops.
    let (classifier_dynamic, classifier_dimensions) = dimensions(&classifier)?;
    if classifier_dimensions != (80, 160) {
        return Err(model_error());
    }
    let (_, detector_dimensions) = dimensions(&detector)?;
    if [detector_dimensions.0, detector_dimensions.1]
        .iter()
        .any(|&side| side > 0 && side % 32 != 0)
    {
        return Err(model_error());
    }
    let (recognizer_dynamic, recognizer_dimensions) = dimensions(&recognizer)?;
    let arabic =
        bs_core::catalog::rapid_package(bs_core::catalog::RAPID_V5_ARABIC).is_some_and(|fileset| {
            files
                .recognizer
                .file_name()
                .is_some_and(|name| name == fileset[2].file_name)
        });
    Ok(OnnxSession {
        arabic,
        detector,
        detector_dimensions,
        #[cfg(all(test, windows))]
        detector_runs: 0,
        lines: LineModels::new(
            classifier,
            classifier_dynamic,
            recognizer,
            recognizer_dynamic,
            recognizer_dimensions,
            vocabulary,
        ),
    })
}

fn runtime(directory: &Path) -> Result<Environment, ProviderError> {
    static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);
    let mut environment = ENVIRONMENT.lock().map_err(|_| model_error())?;
    if let Some(environment) = environment.as_ref() {
        return Ok(environment.clone());
    }
    let name = if cfg!(target_os = "windows") {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    };
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    let library = resolve_runtime_library(
        std::env::var_os("ORT_DYLIB_PATH"),
        directory,
        exe_dir.as_deref(),
        name,
    )
    .ok_or_else(runtime_error)?;
    let library = library.canonicalize().map_err(|_| runtime_error())?;
    let ready = ort::init_from(&library)
        .map_err(|_| runtime_error())?
        .with_name("BabelSnap RapidOCR")
        .with_telemetry(false)
        .with_logger(Arc::new(|_, _, _, _, _| {}))
        .build()
        .map_err(|_| runtime_error())?;
    *environment = Some(ready.clone());
    Ok(ready)
}

fn resolve_runtime_library(
    env_path: Option<OsString>,
    model_dir: &Path,
    exe_dir: Option<&Path>,
    lib_name: &str,
) -> Option<PathBuf> {
    if let Some(path) = env_path.filter(|path| !path.is_empty()) {
        return Some(path.into());
    }

    let model_library = model_dir.join(lib_name);
    if model_library.is_file() {
        return Some(model_library);
    }

    exe_dir
        .map(|dir| dir.join(lib_name))
        .filter(|path| path.is_file())
}

fn open_model(environment: &Environment, path: &Path) -> ort::Result<Session> {
    let threads = std::thread::available_parallelism().map_or(1, |cores| cores.get().min(4));
    Session::builder(environment)?
        .with_intra_threads(threads)?
        .commit_from_file(path)
}

fn runtime_error() -> ProviderError {
    ProviderError::NotInstalled("RapidOCR 无法加载 ONNX Runtime，请安装兼容的动态运行库".into())
}

fn model_error() -> ProviderError {
    ProviderError::NotInstalled("RapidOCR 无法加载模型，请检查 ONNX 模型和配套字典".into())
}

fn inference_error() -> ProviderError {
    ProviderError::Upstream(502, "RapidOCR 识别失败，请检查模型、字典和图片".into())
}

struct OnnxSession {
    arabic: bool,
    detector: Session,
    detector_dimensions: (i64, i64),
    #[cfg(all(test, windows))]
    detector_runs: usize,
    lines: LineModels,
}

impl RapidOcrSession for OnnxSession {
    fn recognize(&mut self, bytes: &[u8]) -> Result<Vec<OcrLine>, ProviderError> {
        let decode_error = || ProviderError::Validation("RapidOCR 无法解码图片".into());
        let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| decode_error())?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(512 * 1024 * 1024);
        reader.limits(limits);
        let image = reader.decode().map_err(|_| decode_error())?.into_rgba8();
        self.recognize_rgba(image.width(), image.height(), image.as_raw())
    }

    fn recognize_frame(&mut self, frame: &CapturedFrame) -> Result<Vec<OcrLine>, ProviderError> {
        frame.validate_ocr_pixels()?;
        self.recognize_rgba(frame.width, frame.height, &frame.rgba)
    }
}

impl OnnxSession {
    fn recognize_rgba(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Vec<OcrLine>, ProviderError> {
        let image = composite_rgba(width, height, rgba)?;
        let boxes = self.detect(&image)?;
        let mut lines = self.lines.recognize(&image, boxes)?;
        if self.arabic {
            for line in &mut lines {
                line.text = arabic_reading_order(&line.text);
            }
        }
        Ok(lines)
    }

    fn detect(&mut self, image: &RgbImage) -> Result<Vec<OcrQuad>, ProviderError> {
        let mut boxes = self.detect_single(image)?;
        dense::refine(
            image,
            &mut boxes,
            self.detector_dimensions,
            |source, size| self.detect_at(source, size, FilterType::CatmullRom),
        )?;
        boxes.sort_by(|a, b| a.bounds.points[0].y.total_cmp(&b.bounds.points[0].y));
        // Reorder adjacent detections on approximately the same baseline from left to right.
        let mut from = 0;
        while from < boxes.len() {
            let (_, top, _, height) = boxes[from].bounds.bounding_rect();
            let count = boxes[from + 1..]
                .iter()
                .take_while(|quad| {
                    let (_, y, _, other_height) = quad.bounds.bounding_rect();
                    (y - top).abs() <= height.min(other_height) * 0.35
                })
                .count();
            boxes[from..=from + count]
                .sort_by(|a, b| a.bounds.points[0].x.total_cmp(&b.bounds.points[0].x));
            from += count + 1;
        }
        Ok(join_word_fragments(boxes, image))
    }

    fn detect_single(&mut self, image: &RgbImage) -> Result<Vec<Detection>, ProviderError> {
        let (w, h) = image.dimensions();
        let (px, py) = detector_padding(w, h);
        let padded;
        let image = if px == 0 && py == 0 {
            image
        } else {
            padded = RgbImage::from_fn(w + 2 * px, h + 2 * py, |x, y| {
                *image.get_pixel(
                    x.saturating_sub(px).min(w - 1),
                    y.saturating_sub(py).min(h - 1),
                )
            });
            &padded
        };
        let (det_w, det_h) = detector_size(image.width(), image.height(), self.detector_dimensions);
        let mut boxes = self.detect_at(image, (det_w, det_h), FilterType::Triangle)?;
        if px != 0 || py != 0 {
            boxes.retain_mut(|det| {
                for p in det.bounds.points.iter_mut().chain(&mut det.raw.points) {
                    p.x = (p.x - f64::from(px)).clamp(0., f64::from(w));
                    p.y = (p.y - f64::from(py)).clamp(0., f64::from(h));
                }
                let (_, _, width, height) = det.bounds.bounding_rect();
                width >= 1. && height >= 1.
            });
        }
        Ok(boxes)
    }

    fn detect_at(
        &mut self,
        image: &RgbImage,
        (det_w, det_h): (u32, u32),
        filter: FilterType,
    ) -> Result<Vec<Detection>, ProviderError> {
        let resized;
        let pixels = if (det_w, det_h) == image.dimensions() {
            image
        } else {
            resized = image::imageops::resize(image, det_w, det_h, filter);
            &resized
        };
        #[cfg(all(test, windows))]
        {
            self.detector_runs += 1;
        }
        let input = tensor(std::slice::from_ref(pixels), det_w)?;
        let output = self
            .detector
            .run(ort::inputs![input])
            .map_err(|_| inference_error())?;
        let (shape, data) = output[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| inference_error())?;
        let [1, 1, height, width] = **shape else {
            return Err(inference_error());
        };
        if !(1..=2048).contains(&width)
            || !(1..=2048).contains(&height)
            || i64::try_from(data.len()).ok() != Some(width * height)
        {
            return Err(inference_error());
        }
        Ok(detection_boxes(
            data,
            width as usize,
            height as usize,
            f64::from(image.width()),
            f64::from(image.height()),
        ))
    }
}

#[derive(Clone, Copy)]
struct Detection {
    raw: OcrQuad,
    bounds: OcrQuad,
}

// DBNet shrinks each word before expansion. Compare consecutive raw components,
// never the accumulating line, so padding cannot bridge a column gutter.
fn join_word_fragments(boxes: Vec<Detection>, image: &RgbImage) -> Vec<OcrQuad> {
    word_groups(&boxes, image).map(joined_bounds).collect()
}

fn word_groups<'a>(
    boxes: &'a [Detection],
    image: &'a RgbImage,
) -> impl Iterator<Item = &'a [Detection]> {
    boxes.chunk_by(|left, right| same_line(*left, *right, image))
}

fn joined_bounds(group: &[Detection]) -> OcrQuad {
    group[1..].iter().fold(group[0].bounds, |last, det| {
        let (x, y, w, h) = last.bounding_rect();
        let (u, v, a, b) = det.bounds.bounding_rect();
        let top = y.min(v);
        OcrQuad::from_rect(x, top, (x + w).max(u + a) - x, (y + h).max(v + b) - top)
    })
}

// An elongated text component can have a slight tilt, making its axis-aligned
// height much larger than the glyphs. Compare the two facing edges instead.
// Only join across a stroke: whitespace and solid column dividers are not ink.
fn touching_fragments(left: OcrQuad, right: OcrQuad, image: &RgbImage) -> bool {
    let [a, b, c, _] = left.points;
    let [d, e, _, f] = right.points;
    let height = (c.y - b.y).min(f.y - d.y);
    if height <= 0.
        || (b.x - a.x).min(e.x - d.x) < 6. * height
        || (a.y - b.y).abs() * 30. > b.x - a.x
        || (d.y - e.y).abs() * 30. > e.x - d.x
        || (b.y - d.y).abs().max((c.y - f.y).abs()) > 0.2 * height
        || (b.x - d.x).abs().max((c.x - f.x).abs()) > 0.1 * height
    {
        return false;
    }
    let top = b.y.max(d.y).floor() as u32;
    let bottom = (c.y.min(f.y).ceil() as u32).min(image.height());
    let start = b.x.min(d.x).floor() as u32;
    let end = b.x.max(d.x).floor() as u32;
    end < image.width()
        && (top..bottom).any(|y| {
            (start..=end)
                .all(|x| contrast(&image.get_pixel(x, y).0, &image.get_pixel(x, top).0) > 48)
        })
}

fn same_line(left: Detection, right: Detection, image: &RgbImage) -> bool {
    let (x, y, w, h) = left.raw.bounding_rect();
    let (u, v, a, b) = right.raw.bounding_rect();
    let unit = h.min(b);
    let gap = u - x - w;
    let horizontal = |det: Detection| {
        let (_, _, width, height) = det.bounds.bounding_rect();
        height <= width * 1.5 && (det.raw.points[0].y - det.raw.points[1].y).abs() <= unit * 0.15
    };
    // A short line number may be a separate, slightly smaller component.
    // Only bridge it to a longer neighbour on the same tight baseline.
    let (_, top, _, height) = left.bounds.bounding_rect();
    let (_, other_top, _, other_height) = right.bounds.bounding_rect();
    if height <= 11.
        && height == other_height
        && (top - other_top).abs() <= 1.
        && (left.raw.points[0].y - left.raw.points[1].y).abs() <= unit * 0.15
        && h <= 2. * w
        && horizontal(right)
        && w <= 2. * unit
        && a >= 3. * unit
        && (0.0..=1.5 * unit).contains(&gap)
        && (y + h / 2. - v - b / 2.).abs() <= 0.35 * unit
    {
        return true;
    }
    if unit <= 0.0 || u <= x || u + a <= x + w || gap < -0.6 * unit || gap > 1.6 * unit {
        return false;
    }
    if !horizontal(left)
        || !horizontal(right)
        || (y - v).abs() > 0.3 * unit
        || (y + h - v - b).abs() > 0.3 * unit
        || h.max(b) > 1.3 * unit
    {
        return touching_fragments(left.raw, right.raw, image);
    }
    if gap <= unit * 0.35 {
        return true;
    }
    // DBNet's raw height is smaller than the glyph height. Allow a word
    // space up to about one raw height only if ink extends into the gap.
    // A flat column (including a solid table rule) is not glyph evidence.
    let top = y.min(v).floor() as u32;
    let bottom = ((y + h).max(v + b).ceil() as u32).min(image.height());
    let mut blank = 0;
    let mut has_ink = false;
    for col in (x + w).floor() as u32..(u.ceil() as u32).min(image.width()) {
        let ink = (top..bottom)
            .any(|row| contrast(&image.get_pixel(col, row).0, &image.get_pixel(col, top).0) > 48);
        has_ink |= ink;
        blank = if ink { 0 } else { blank + 1 };
        if f64::from(blank) > 1.1 * unit {
            return false;
        }
    }
    has_ink
}

fn detector_size(w: u32, h: u32, (fixed_h, fixed_w): (i64, i64)) -> (u32, u32) {
    // RapidOCR's min limit only enlarges small inputs. The long side wins
    // when the two limits conflict, including on very wide desktops.
    let scale = (736.0 / f64::from(w.min(h)))
        .max(1.0)
        .min(2000.0 / f64::from(w.max(h)));
    let side = |n: u32, fixed: i64| {
        if fixed > 0 {
            fixed as u32
        } else {
            (f64::from(n) * scale / 32.).round().clamp(1., 64.) as u32 * 32
        }
    };
    (side(w, fixed_w), side(h, fixed_h))
}

fn detector_padding(w: u32, h: u32) -> (u32, u32) {
    if h < 30 || w > 8 * h {
        // Leave enough context that a 12 px label does not fill the detector.
        let target = w.min(2000).div_ceil(8).max(128);
        (12, 12.max(target.saturating_sub(h).div_ceil(2)))
    } else if w < 30 {
        (12, 12)
    } else {
        (0, 0)
    }
}

fn composite_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<RgbImage, ProviderError> {
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    // Match the decoded PNG path by compositing transparency on white.
    for pixel in rgba.as_chunks::<4>().0 {
        let alpha = u16::from(pixel[3]);
        for &color in &pixel[..3] {
            rgb.push(((u16::from(color) * alpha + 255 * (255 - alpha) + 127) / 255) as u8);
        }
    }
    RgbImage::from_raw(width, height, rgb).ok_or_else(inference_error)
}

fn tensor(images: &[RgbImage], width: u32) -> Result<Tensor<f32>, ProviderError> {
    let stride = width as usize;
    let rows = images[0].height() as usize;
    let plane = stride * rows;
    let mut input = vec![0.0; images.len() * 3 * plane];
    let normalize = |channel: u8| f32::from(channel) / 127.5 - 1.0;
    for (image, planes) in images.iter().zip(input.chunks_exact_mut(3 * plane)) {
        let (b, rg) = planes.split_at_mut(plane);
        let (g, r) = rg.split_at_mut(plane);
        let source_stride = image.width() as usize * 3;
        for (y, row) in image.as_raw().chunks_exact(source_stride).enumerate() {
            let offset = y * stride;
            for (x, pixel) in row.as_chunks::<3>().0.iter().enumerate() {
                b[offset + x] = normalize(pixel[2]);
                g[offset + x] = normalize(pixel[1]);
                r[offset + x] = normalize(pixel[0]);
            }
        }
    }
    Tensor::from_array(([images.len(), 3, rows, stride], input.into_boxed_slice()))
        .map_err(|_| inference_error())
}

fn contrast(a: &[u8; 3], b: &[u8; 3]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}

fn sample(image: &RgbImage, x: f64, y: f64) -> image::Rgb<u8> {
    let x = (x - 0.5).clamp(0.0, f64::from(image.width() - 1));
    let y = (y - 0.5).clamp(0.0, f64::from(image.height() - 1));
    let (left, top) = (x.floor() as u32, y.floor() as u32);
    let (right, bottom) = (
        (left + 1).min(image.width() - 1),
        (top + 1).min(image.height() - 1),
    );
    let (u, v) = (x.fract(), y.fract());
    let mut color = [0; 3];
    for (channel, value) in color.iter_mut().enumerate() {
        let read = |x, y| f64::from(image.get_pixel(x, y).0[channel]);
        *value = ((read(left, top) * (1.0 - u) + read(right, top) * u) * (1.0 - v)
            + (read(left, bottom) * (1.0 - u) + read(right, bottom) * u) * v)
            .round() as u8;
    }
    image::Rgb(color)
}

// This recognizer emits visual order. Restore RTL characters while keeping
// embedded numbers and Latin words in their original left-to-right order.
fn arabic_reading_order(text: &str) -> String {
    let rtl = |c: char| {
        matches!(c,'\u{0600}'..='\u{06ff}'|'\u{0750}'..='\u{077f}'|'\u{08a0}'..='\u{08ff}'|'\u{fb50}'..='\u{fdff}'|'\u{fe70}'..='\u{feff}')
            && !c.is_numeric()
            && !matches!(c, '\u{066b}' | '\u{066c}')
    };
    // Keep adjacent LTR words together, moving only boundary spaces
    // across the run when its surrounding Arabic characters reverse.
    let mut output = String::with_capacity(text.len());
    let append_run = |out: &mut String, run: &str| {
        if run.trim().is_empty() {
            out.push_str(run);
            return;
        }
        out.push_str(&run[run.trim_end().len()..]);
        out.push_str(run.trim());
        out.push_str(&run[..run.len() - run.trim_start().len()]);
    };
    let mut end = text.len();
    for (index, ch) in text.char_indices().rev().filter(|(_, c)| rtl(*c)) {
        append_run(&mut output, &text[index + ch.len_utf8()..end]);
        output.push(ch);
        end = index;
    }
    if end == text.len() {
        return text.to_owned();
    }
    append_run(&mut output, &text[..end]);
    output
}

#[test]
fn arabic_visual_ctc_order_preserves_embedded_numbers_and_words() {
    assert_eq!(arabic_reading_order("123.45 ابحرم"), "مرحبا 123.45");
    assert_eq!(arabic_reading_order("New York ابحرم"), "مرحبا New York");
    assert_eq!(arabic_reading_order("ملاعلاب ابحرم"), "مرحبا بالعالم");
    assert_eq!(arabic_reading_order("ABC-42 ابحرم"), "مرحبا ABC-42");
    assert_eq!(arabic_reading_order("٤٢ ابحرم"), "مرحبا ٤٢");
    assert_eq!(arabic_reading_order("١٢٫٥٠"), "١٢٫٥٠");
    assert_eq!(arabic_reading_order("١٬٢٣٤"), "١٬٢٣٤");
    assert_eq!(
        arabic_reading_order("رالود ١٬٢٣٤٫٥٠ رعسلا"),
        "السعر ١٬٢٣٤٫٥٠ دولار"
    );
    assert_eq!(arabic_reading_order("Hello 123"), "Hello 123");
}

fn ctc_line(data: &[f32], vocabulary: &[String], bounds: OcrQuad) -> Option<OcrLine> {
    let mut text = String::new();
    let mut previous = 0;
    let mut sum = 0.0;
    let mut count = 0;
    for step in data.chunks_exact(vocabulary.len()) {
        if let Some(id) = best_logit(step) {
            if id != 0 && id != previous {
                text.push_str(&vocabulary[id]);
                sum += step[id];
                count += 1;
            }
            previous = id;
        }
    }
    if count == 0 {
        return None;
    }
    let confidence = (sum / count as f32).clamp(0.0, 1.0);
    (confidence >= 0.5 && !text.trim().is_empty()).then_some(OcrLine {
        text,
        bounds,
        confidence: Some(confidence),
    })
}

// Reduce unsigned keys so LLVM can vectorize the maximum across the vocabulary.
fn best_logit(step: &[f32]) -> Option<usize> {
    let key = |score: f32| {
        let bits = score.to_bits();
        let ordered = bits ^ (((bits as i32 >> 31) as u32) | 0x8000_0000);
        if score.is_finite() { ordered } else { 0 }
    };
    let best = step.iter().copied().map(key).max().unwrap_or(0);
    if best == 0 {
        return None;
    }
    let bits = best
        ^ if best & 0x8000_0000 == 0 {
            u32::MAX
        } else {
            0x8000_0000
        };
    // Match total_cmp and max_by's last-on-tie behavior, including signed zero.
    step.iter().rposition(|score| score.to_bits() == bits)
}

/// Extract DBNet components, estimate their baseline, and expand their projected rectangles.
fn detection_boxes(
    map: &[f32],
    width: usize,
    height: usize,
    image_w: f64,
    image_h: f64,
) -> Vec<Detection> {
    // A 2x2 kernel anchored at (1, 1) expands right and down. Keep the
    // probability map intact for scoring, including the newly covered pixels.
    let mut mask = vec![false; map.len()];
    for (i, &p) in map.iter().enumerate() {
        if p > 0.3 {
            let right = (i % width + 1 < width) as usize;
            mask[i..=i + right].fill(true);
            if i + width < map.len() {
                mask[i + width..=i + width + right].fill(true);
            }
        }
    }
    let mut component = Vec::new();
    let mut boxes = Vec::new();
    for start in 0..mask.len() {
        if !mask[start] {
            continue;
        }
        mask[start] = false;
        component.clear();
        component.push(start);
        let mut cursor = 0;
        while let Some(&index) = component.get(cursor) {
            cursor += 1;
            let (x, y) = (index % width, index / width);
            for yy in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for xx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let other = yy * width + xx;
                    if mask[other] {
                        mask[other] = false;
                        component.push(other);
                    }
                }
            }
        }
        if component.len() >= 9
            && component.iter().map(|&p| map[p]).sum::<f32>() / component.len() as f32 >= 0.5
            && let Some(quad) = component_box(&component, width, height, image_w, image_h)
        {
            boxes.push(quad);
            if boxes.len() == 1000 {
                break;
            }
        }
    }
    boxes
}

fn component_box(
    component: &[usize],
    width: usize,
    height: usize,
    image_w: f64,
    image_h: f64,
) -> Option<Detection> {
    let xy = |i: usize| ((i % width) as f64, (i / width) as f64);
    let (x, y) = component
        .iter()
        .map(|&i| xy(i))
        .fold((0.0, 0.0), |(a, b), (x, y)| (a + x, b + y));
    let (mx, my) = (x / component.len() as f64, y / component.len() as f64);
    let (xx, yy, cross) =
        component
            .iter()
            .map(|&i| xy(i))
            .fold((0.0, 0.0, 0.0), |(xx, yy, cross), (x, y)| {
                let (dx, dy) = (x - mx, y - my);
                (xx + dx * dx, yy + dy * dy, cross + dx * dy)
            });
    let angle = 0.5 * (2.0 * cross).atan2(xx - yy);
    // Pick the rectangle edge that is closest to horizontal as its upper edge.
    let angle = if angle.abs() <= std::f64::consts::FRAC_PI_4 {
        angle
    } else {
        angle - angle.signum() * std::f64::consts::FRAC_PI_2
    };
    let (v, u) = angle.sin_cos();
    let (l, t, r, b) = component.iter().map(|&i| xy(i)).fold(
        (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ),
        |(l, t, r, b), (x, y)| {
            let (a, c) = (x * u + y * v, y * u - x * v);
            (l.min(a), t.min(c), r.max(a), b.max(c))
        },
    );
    let (w, h) = (r - l + 1.0, b - t + 1.0);
    if w.min(h) < 3.0 {
        return None;
    }
    let margin = 0.5 + (1.6 * w * h) / (2.0 * (w + h));
    let project = |margin| {
        let rect = OcrQuad::from_rect(
            l - margin,
            t - margin,
            r - l + 2.0 * margin,
            b - t + 2.0 * margin,
        );
        OcrQuad {
            estimated: false,
            points: rect.points.map(|p| OcrPoint {
                x: ((p.x * u - p.y * v) * image_w / width as f64).clamp(0.0, image_w),
                y: ((p.x * v + p.y * u) * image_h / height as f64).clamp(0.0, image_h),
            }),
        }
    };
    Some(Detection {
        raw: project(0.5),
        bounds: project(margin),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIB_NAME: &str = "onnxruntime.dll";

    #[test]
    fn detector_preserves_desktops_and_bounds_both_axes() {
        for (w, h, expected) in [
            (1920, 1080, (1920, 1088)),
            (736, 736, (736, 736)),
            (320, 240, (992, 736)),
            (3840, 2160, (2016, 1120)),
            (1, 16384, (32, 2016)),
            (16384, 1, (2016, 32)),
        ] {
            assert_eq!(detector_size(w, h, (-1, -1)), expected);
        }
        assert_eq!(detector_size(1920, 1080, (640, 960)), (960, 640));
        assert_eq!(detector_padding(1920, 1080), (0, 0));
        assert!(detector_padding(1600, 40).1 >= 80);
    }

    #[test]
    fn joins_close_words_but_preserves_columns_and_other_rows() {
        let image = RgbImage::new(180, 120);
        let join = |quads: Vec<OcrQuad>| {
            join_word_fragments(
                quads
                    .into_iter()
                    .map(|q| Detection { raw: q, bounds: q })
                    .collect(),
                &image,
            )
        };
        let word = OcrQuad::from_rect(0., 0., 30., 12.);
        let next = OcrQuad::from_rect(33., 0., 20., 12.);
        let overlap = OcrQuad::from_rect(25., 0., 20., 12.);
        assert_eq!(
            join(vec![word, overlap]),
            [OcrQuad::from_rect(0., 0., 45., 12.)]
        );
        let column = OcrQuad::from_rect(65., 0., 20., 12.);
        let lower = OcrQuad::from_rect(86., 7., 20., 12.);
        assert_eq!(
            join(vec![word, next, column, lower]),
            [OcrQuad::from_rect(0., 0., 53., 12.), column, lower]
        );
    }

    #[test]
    fn split_long_words_need_touching_ink_and_matching_edges_even_when_skewed() {
        // A fitted baseline can drift nine pixels along 320 px of text while
        // its height at the join remains close to its neighbour's.
        let piece = |x, y, w, h, tilt| {
            let mut raw = OcrQuad::from_rect(x, y, w, h);
            raw.points[1].y += tilt;
            raw.points[2].y += tilt;
            Detection {
                raw,
                bounds: OcrQuad::from_rect(x - 15., y - 15., w + 30., h + tilt + 30.),
            }
        };
        let left = piece(46., 130., 385., 20., 0.);
        let right = piece(432., 127., 321., 23., 9.);
        let mut image = RgbImage::new(800, 230);
        // Padding overlap alone cannot connect columns or the cells of a table.
        assert!(!same_line(left, right, &image));
        for y in 130..150 {
            image.put_pixel(431, y, image::Rgb([245; 3]));
        }
        assert!(!same_line(left, right, &image));
        for x in 431..=432 {
            for y in 130..134 {
                image.put_pixel(x, y, image::Rgb([20; 3]));
            }
            for y in 134..150 {
                image.put_pixel(x, y, image::Rgb([245; 3]));
            }
        }
        assert_eq!(
            join_word_fragments(vec![left, right], &image),
            [joined_bounds(&[left, right])]
        );
        for other in [
            piece(438., 127., 321., 23., 9.),  // column gap
            piece(432., 137., 321., 23., 9.),  // another baseline
            piece(432., 127., 321., 23., 42.), // oblique
            piece(432., 127., 45., 23., 9.),   // compact cell
        ] {
            assert!(!same_line(left, other, &image));
        }
    }

    #[test]
    fn adjacent_vertical_columns_and_compact_cells_remain_separate() {
        let image = RgbImage::new(200, 120);
        for gap in [20., 30., 40.] {
            let left = OcrQuad::from_rect(0., 0., 20., 100.);
            let right = OcrQuad::from_rect(20. + gap, 0., 20., 100.);
            assert_eq!(
                join_word_fragments(
                    [left, right]
                        .map(|q| Detection { raw: q, bounds: q })
                        .to_vec(),
                    &image
                ),
                [left, right]
            );
        }
        let cell = |x| Detection {
            raw: OcrQuad::from_rect(x, 10., 40., 9.),
            bounds: OcrQuad::from_rect(x - 6., 4., 52., 21.),
        };
        for gap in [5., 10., 20.] {
            let cells = [cell(10.), cell(50. + gap)];
            assert_eq!(
                join_word_fragments(cells.to_vec(), &image),
                cells.map(|cell| cell.bounds)
            );
        }
        assert_eq!(
            join_word_fragments(vec![cell(10.), cell(52.)], &image).len(),
            1
        );
    }

    #[test]
    fn dilation_bridges_thin_strokes_and_scores_original_pixels() {
        let mut map = vec![0.; 8 * 4];
        for y in 0..3 {
            map[y * 8..y * 8 + 2].fill(1.);
            map[y * 8 + 3..y * 8 + 5].fill(1.);
        }
        assert_eq!(detection_boxes(&map, 8, 4, 8., 4.).len(), 1);
        for p in &mut map {
            *p *= 0.9;
        }
        assert!(detection_boxes(&map, 8, 4, 8., 4.).is_empty());
    }

    #[test]
    fn ctc_maximum_preserves_finite_total_order_and_last_tie() {
        assert_eq!(
            best_logit(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY]),
            None
        );
        assert_eq!(best_logit(&[-1.0, -0.0, 0.0, -0.0, f32::INFINITY]), Some(2));
        assert_eq!(best_logit(&[f32::MIN, -7.0, -8.0, -7.0, f32::NAN]), Some(3));
        assert_eq!(best_logit(&[0.3, 0.4, 0.4]), Some(2));
    }

    #[test]
    fn explicit_runtime_path_wins_even_when_missing() {
        let models = tempfile::tempdir().unwrap();
        let exe = tempfile::tempdir().unwrap();
        fs::write(models.path().join(LIB_NAME), []).unwrap();
        fs::write(exe.path().join(LIB_NAME), []).unwrap();
        let explicit = models.path().join("custom.dll");

        assert_eq!(
            resolve_runtime_library(
                Some(explicit.clone().into_os_string()),
                models.path(),
                Some(exe.path()),
                LIB_NAME,
            ),
            Some(explicit),
        );
    }

    #[test]
    fn model_runtime_wins_over_exe_adjacent_runtime() {
        let models = tempfile::tempdir().unwrap();
        let exe = tempfile::tempdir().unwrap();
        let library = models.path().join(LIB_NAME);
        fs::write(&library, []).unwrap();
        fs::write(exe.path().join(LIB_NAME), []).unwrap();

        assert_eq!(
            resolve_runtime_library(None, models.path(), Some(exe.path()), LIB_NAME),
            Some(library),
        );
    }

    #[test]
    fn finds_exe_adjacent_runtime_when_model_runtime_is_missing() {
        let models = tempfile::tempdir().unwrap();
        let exe = tempfile::tempdir().unwrap();
        let library = exe.path().join(LIB_NAME);
        fs::write(&library, []).unwrap();

        for override_path in [None, Some(OsString::new())] {
            assert_eq!(
                resolve_runtime_library(override_path, models.path(), Some(exe.path()), LIB_NAME),
                Some(library.clone()),
            );
        }
    }

    #[test]
    fn returns_none_when_no_runtime_is_available() {
        let models = tempfile::tempdir().unwrap();
        let exe = tempfile::tempdir().unwrap();

        assert_eq!(
            resolve_runtime_library(None, models.path(), Some(exe.path()), LIB_NAME),
            None,
        );
        assert_eq!(
            resolve_runtime_library(None, models.path(), None, LIB_NAME),
            None,
        );
    }
}
