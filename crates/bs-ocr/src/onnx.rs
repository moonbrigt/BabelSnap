use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use bs_core::{OcrLine, OcrPoint, OcrQuad};
use bs_providers::ProviderError;
use image::{ImageReader, Limits, RgbImage, imageops::FilterType};
use ort::{environment::Environment, session::Session, value::Tensor};

use crate::{RapidOcrBackend, RapidOcrFiles, RapidOcrSession};

pub(crate) struct OnnxRapidOcr;

impl RapidOcrBackend for OnnxRapidOcr {
    fn load(&self, files: &RapidOcrFiles) -> Result<Box<dyn RapidOcrSession>, ProviderError> {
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
            Ok((height, width))
        };
        // The shared PP-LCNet line orientation model accepts BGR 3x80x160 crops.
        if dimensions(&classifier)? != (80, 160) {
            return Err(model_error());
        }
        let detector_dimensions = dimensions(&detector)?;
        let recognizer_dimensions = dimensions(&recognizer)?;
        Ok(Box::new(OnnxSession {
            detector,
            classifier,
            recognizer,
            detector_dimensions,
            recognizer_dimensions,
            vocabulary,
        }))
    }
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
    detector: Session,
    classifier: Session,
    recognizer: Session,
    detector_dimensions: (i64, i64),
    recognizer_dimensions: (i64, i64),
    vocabulary: Vec<String>,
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
        // Transparent pixels are composited on white for consistent OCR across decoders.
        let image = RgbImage::from_fn(image.width(), image.height(), |x, y| {
            let [r, g, b, a] = image.get_pixel(x, y).0;
            let a = u16::from(a);
            image::Rgb(
                [r, g, b]
                    .map(|channel| ((u16::from(channel) * a + 255 * (255 - a) + 127) / 255) as u8),
            )
        });
        let boxes = self.detect(&image)?;
        let mut lines = Vec::new();
        for quad in boxes {
            if let Some(line) = self.read_line(&image, quad)? {
                lines.push(line);
            }
        }
        Ok(lines)
    }
}

impl OnnxSession {
    fn detect(&mut self, image: &RgbImage) -> Result<Vec<OcrQuad>, ProviderError> {
        let (w, h) = (f64::from(image.width()), f64::from(image.height()));
        let scale = (736.0 / w.min(h)).min(1536.0 / w.max(h));
        let multiple = |n: f64| ((n * scale / 32.0).round().max(1.0) * 32.0) as u32;
        let (fixed_h, fixed_w) = self.detector_dimensions;
        let det_w = u32::try_from(fixed_w)
            .ok()
            .filter(|w| *w != 0)
            .unwrap_or_else(|| multiple(w));
        let det_h = u32::try_from(fixed_h)
            .ok()
            .filter(|h| *h != 0)
            .unwrap_or_else(|| multiple(h));
        let resized = image::imageops::resize(image, det_w, det_h, FilterType::Triangle);
        let input = tensor(&resized, det_w)?;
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
        let mut boxes = detection_boxes(data, width as usize, height as usize, w, h);
        boxes.sort_by(|a, b| a.points[0].y.total_cmp(&b.points[0].y));
        // Reorder adjacent detections on approximately the same baseline from left to right.
        let mut from = 0;
        while from < boxes.len() {
            let (_, top, _, height) = boxes[from].bounding_rect();
            let count = boxes[from + 1..]
                .iter()
                .take_while(|quad| {
                    let (_, y, _, other_height) = quad.bounding_rect();
                    (y - top).abs() <= height.min(other_height) * 0.35
                })
                .count();
            boxes[from..=from + count].sort_by(|a, b| a.points[0].x.total_cmp(&b.points[0].x));
            from += count + 1;
        }
        Ok(boxes)
    }

    fn is_upside_down(&mut self, crop: &RgbImage) -> Result<bool, ProviderError> {
        let width = (80 * crop.width()).div_ceil(crop.height()).clamp(1, 160);
        let resized = image::imageops::resize(crop, width, 80, FilterType::Triangle);
        let input = tensor(&resized, 160)?;
        let outputs = self
            .classifier
            .run(ort::inputs![input])
            .map_err(|_| inference_error())?;
        let (shape, scores) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| inference_error())?;
        if **shape != [1, 2] {
            return Err(model_error());
        }
        Ok(scores[1] > scores[0] && scores[1] > 0.9)
    }

    fn read_line(
        &mut self,
        image: &RgbImage,
        bounds: OcrQuad,
    ) -> Result<Option<OcrLine>, ProviderError> {
        let [a, b, c, d] = bounds.points;
        let width = (b.x - a.x).hypot(b.y - a.y);
        let height = (d.x - a.x).hypot(d.y - a.y);
        let tall = height > width * 1.5;
        let (width, height) = if tall {
            (height, width)
        } else {
            (width, height)
        };
        let (fixed_h, fixed_w) = self.recognizer_dimensions;
        let rows = u32::try_from(fixed_h)
            .ok()
            .filter(|h| *h != 0)
            .unwrap_or(48);
        let scaled = (f64::from(rows) * width / height.max(1.0))
            .ceil()
            .clamp(1.0, 2048.0) as u32;
        let cols = u32::try_from(fixed_w)
            .ok()
            .filter(|w| *w != 0)
            .unwrap_or(scaled.max(320));
        let crop_width = scaled.min(cols);
        let mut crop = RgbImage::from_fn(crop_width, rows, |x, y| {
            let (u, v) = (
                (f64::from(x) + 0.5) / f64::from(crop_width),
                (f64::from(y) + 0.5) / f64::from(rows),
            );
            let (u, v) = if tall { (1.0 - v, u) } else { (u, v) };
            let interp =
                |a, b, c, d| (a * (1.0 - u) + b * u) * (1.0 - v) + (d * (1.0 - u) + c * u) * v;
            sample(
                image,
                interp(a.x, b.x, c.x, d.x),
                interp(a.y, b.y, c.y, d.y),
            )
        });
        if self.is_upside_down(&crop)? {
            image::imageops::rotate180_in_place(&mut crop);
        }
        let input = tensor(&crop, cols)?;
        let output = self
            .recognizer
            .run(ort::inputs![input])
            .map_err(|_| inference_error())?;
        let (shape, data) = output[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| inference_error())?;
        let [1, _, classes] = **shape else {
            return Err(inference_error());
        };
        let classes = usize::try_from(classes).map_err(|_| inference_error())?;
        if classes == 0 || classes != self.vocabulary.len() {
            return Err(model_error());
        }
        Ok(ctc_line(data, &self.vocabulary, bounds))
    }
}

fn tensor(image: &RgbImage, width: u32) -> Result<Tensor<f32>, ProviderError> {
    let stride = width as usize;
    let plane = stride * image.height() as usize;
    let mut input = vec![0.0; 3 * plane];
    let normalize = |channel: u8| f32::from(channel) / 127.5 - 1.0;
    for (x, y, pixel) in image.enumerate_pixels() {
        let offset = y as usize * stride + x as usize;
        for (channel, value) in pixel.0.iter().rev().enumerate() {
            input[channel * plane + offset] = normalize(*value);
        }
    }
    Tensor::from_array((
        [1, 3, image.height() as usize, stride],
        input.into_boxed_slice(),
    ))
    .map_err(|_| inference_error())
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

fn ctc_line(data: &[f32], vocabulary: &[String], bounds: OcrQuad) -> Option<OcrLine> {
    let mut text = String::new();
    let mut previous = 0;
    let mut sum = 0.0;
    let mut count = 0;
    for step in data.chunks_exact(vocabulary.len()) {
        if let Some((id, &probability)) = step
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_finite())
            .max_by(|a, b| a.1.total_cmp(b.1))
        {
            if id != 0 && id != previous {
                text.push_str(&vocabulary[id]);
                sum += probability;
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

/// Extract DBNet components, estimate their baseline, and expand their projected rectangles.
fn detection_boxes(
    map: &[f32],
    width: usize,
    height: usize,
    image_w: f64,
    image_h: f64,
) -> Vec<OcrQuad> {
    let mut mask: Vec<_> = map.iter().map(|&p| p > 0.3).collect();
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
) -> Option<OcrQuad> {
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
    let rect = OcrQuad::from_rect(
        l - margin,
        t - margin,
        r - l + 2.0 * margin,
        b - t + 2.0 * margin,
    );
    Some(OcrQuad {
        estimated: false,
        points: rect.points.map(|p| OcrPoint {
            x: ((p.x * u - p.y * v) * image_w / width as f64).clamp(0.0, image_w),
            y: ((p.x * v + p.y * u) * image_h / height as f64).clamp(0.0, image_h),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIB_NAME: &str = "onnxruntime.dll";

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
