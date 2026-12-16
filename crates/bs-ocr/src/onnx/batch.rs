use image::{RgbImage, imageops::FilterType};
use ort::{
    memory::Allocator,
    session::{OutputSelector, RunOptions, Session},
    value::Tensor,
};

use super::{
    OcrLine, OcrQuad, ProviderError, ctc_line, inference_error, model_error, sample, tensor,
};

const MAX_BATCH: usize = 4;
const MAX_RETRIES: usize = 8;
const MAX_WIDTH: u32 = 2048;
const BATCH_BUDGET: usize = 12 * 1024 * 1024;
const CLASSIFIER_WIDTH: u32 = 160;
const CLASSIFIER_HEIGHT: u32 = 80;
const RGB_CHANNELS: usize = 3;

pub(super) struct LineModels {
    classifier: Session,
    recognizer: Session,
    classifier_batch: bool,
    recognizer_batch: bool,
    recognizer_steps: Option<usize>,
    observed_steps: Box<[usize]>,
    dimensions: (i64, i64),
    vocabulary: Vec<String>,
    #[cfg(test)]
    used_recognizer_batch: bool,
}

impl LineModels {
    pub(super) fn new(
        classifier: Session,
        classifier_dynamic: bool,
        recognizer: Session,
        recognizer_dynamic: bool,
        dimensions: (i64, i64),
        vocabulary: Vec<String>,
    ) -> Self {
        let classifier_batch =
            classifier_dynamic && output_shape(&classifier).is_some_and(|shape| shape == [-1, 2]);
        let (recognizer_batch, recognizer_steps) = match output_shape(&recognizer) {
            Some([-1, steps, classes]) => (
                recognizer_dynamic && (*classes == -1 || *classes == vocabulary.len() as i64),
                usize::try_from(*steps).ok().filter(|steps| *steps > 0),
            ),
            _ => (false, None),
        };
        Self {
            classifier,
            recognizer,
            classifier_batch,
            recognizer_batch,
            recognizer_steps,
            observed_steps: vec![0; MAX_WIDTH as usize + 1].into_boxed_slice(),
            dimensions,
            vocabulary,
            #[cfg(test)]
            used_recognizer_batch: false,
        }
    }

    #[cfg(all(test, windows))]
    pub(super) fn used_recognizer_batch(&self) -> bool {
        self.used_recognizer_batch
    }

    pub(super) fn recognize(
        &mut self,
        image: &RgbImage,
        boxes: Vec<OcrQuad>,
    ) -> Result<Vec<OcrLine>, ProviderError> {
        let mut lines: Vec<_> = self
            .recognize_once(image, boxes)?
            .into_iter()
            .flatten()
            .collect();
        retry_uncertain(&mut lines, |bounds| self.recognize_once(image, bounds));
        Ok(lines)
    }

    fn recognize_once(
        &mut self,
        image: &RgbImage,
        boxes: Vec<OcrQuad>,
    ) -> Result<Vec<Option<OcrLine>>, ProviderError> {
        let mut ordered = vec![None; boxes.len()];
        let mut crops: Vec<_> = boxes
            .into_iter()
            .enumerate()
            .map(|(index, bounds)| Crop::new(index, bounds, self.dimensions, image.dimensions()))
            .collect();
        // A common tensor width must be identical to each crop's singleton
        // width. Widening a crop can change recognition even with zero padding.
        crops.sort_unstable_by_key(|crop| (crop.tensor_width, crop.index));
        for bucket in crops.chunk_by(|a, b| a.tensor_width == b.tensor_width) {
            self.recognize_bucket(image, bucket, &mut ordered)?;
        }
        Ok(ordered)
    }

    fn orient(&mut self, crops: &mut [RgbImage], group: &[Crop]) -> Result<(), ProviderError> {
        let resized: Vec<_> = crops
            .iter()
            .zip(group)
            .map(|(crop, spec)| {
                if spec.tiny.is_some()
                    && let Some(window) = orientation_window(crop)
                {
                    return image::imageops::resize(
                        &*window,
                        CLASSIFIER_WIDTH,
                        CLASSIFIER_HEIGHT,
                        FilterType::Triangle,
                    );
                }
                let width = (CLASSIFIER_HEIGHT * crop.width())
                    .div_ceil(crop.height())
                    .clamp(1, CLASSIFIER_WIDTH);
                image::imageops::resize(crop, width, CLASSIFIER_HEIGHT, FilterType::Triangle)
            })
            .collect();
        if self.classifier_batch && crops.len() > 1 {
            if let Ok(flips) = self.classify(&resized) {
                for (crop, flip) in crops.iter_mut().zip(flips) {
                    if flip {
                        image::imageops::rotate180_in_place(crop);
                    }
                }
                return Ok(());
            }
            self.classifier_batch = false;
        }
        for (crop, resized) in crops.iter_mut().zip(&resized) {
            if self.classify(std::slice::from_ref(resized))?[0] {
                image::imageops::rotate180_in_place(crop);
            }
        }
        Ok(())
    }

    fn classify(&mut self, crops: &[RgbImage]) -> Result<Vec<bool>, ProviderError> {
        let input = tensor(crops, CLASSIFIER_WIDTH)?;
        let outputs = self
            .classifier
            .run(ort::inputs![input])
            .map_err(|_| inference_error())?;
        let (shape, scores) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| inference_error())?;
        if **shape != [crops.len() as i64, 2] || scores.len() != crops.len() * 2 {
            return Err(model_error());
        }
        Ok(scores
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| s[1] > s[0] && s[1] > 0.9)
            .collect())
    }

    fn recognize_bucket(
        &mut self,
        image: &RgbImage,
        mut crops: &[Crop],
        ordered: &mut [Option<OcrLine>],
    ) -> Result<(), ProviderError> {
        let width = crops[0].tensor_width as usize;
        while !crops.is_empty() {
            let steps = self.recognizer_steps.unwrap_or(self.observed_steps[width]);
            let n = if self.recognizer_batch {
                batch_len(crops, steps, self.vocabulary.len())
            } else {
                1
            };
            let group = &crops[..n];
            let mut pixels: Vec<_> = group.iter().map(|crop| crop.extract(image)).collect();
            self.orient(&mut pixels, group)?;
            match self.read(&pixels, group, (n > 1).then_some(steps), ordered) {
                Ok(steps) => {
                    self.observed_steps[width] = steps;
                    #[cfg(test)]
                    {
                        self.used_recognizer_batch |= n > 1;
                    }
                    crops = &crops[n..];
                }
                Err(_) if n > 1 => {
                    // Drop the group's crops before retrying with unbound singleton
                    // outputs. Some custom graphs only run with a batch size of one.
                    self.recognizer_batch = false;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        pixels: &[RgbImage],
        crops: &[Crop],
        steps: Option<usize>,
        ordered: &mut [Option<OcrLine>],
    ) -> Result<usize, ProviderError> {
        let input = tensor(pixels, crops[0].tensor_width)?;
        let classes = self.vocabulary.len();
        let batch = crops.len();
        let options;
        let output = if let Some(steps) = steps {
            // Bind a fixed-size output so even misleading custom metadata
            // cannot cause a larger batched logits allocation.
            let buffer = Tensor::<f32>::new(&Allocator::default(), [batch, steps, classes])
                .map_err(|_| inference_error())?;
            let selector =
                OutputSelector::default().preallocate(self.recognizer.outputs()[0].name(), buffer);
            options = RunOptions::new()
                .map_err(|_| inference_error())?
                .with_outputs(selector);
            self.recognizer
                .run_with_options(ort::inputs![input], &options)
        } else {
            self.recognizer.run(ort::inputs![input])
        }
        .map_err(|_| inference_error())?;
        let (shape, data) = output[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| inference_error())?;
        let [actual_batch, steps, actual_classes] = **shape else {
            return Err(inference_error());
        };
        let steps = usize::try_from(steps).map_err(|_| inference_error())?;
        if actual_batch != batch as i64 || actual_classes != classes as i64 {
            return Err(model_error());
        }
        let stride = steps.checked_mul(classes).ok_or_else(inference_error)?;
        if stride.checked_mul(batch) != Some(data.len()) {
            return Err(inference_error());
        }
        for (index, crop) in crops.iter().enumerate() {
            ordered[crop.index] = ctc_line(
                &data[index * stride..(index + 1) * stride],
                &self.vocabulary,
                crop.bounds,
            );
        }
        Ok(steps)
    }
}

// Reuse the first pass's width buckets and batch budget. Keep the original
// coordinates and all first-pass results if the optional pass fails.
fn retry_uncertain(
    lines: &mut [OcrLine],
    recognize: impl FnOnce(Vec<OcrQuad>) -> Result<Vec<Option<OcrLine>>, ProviderError>,
) {
    let mut candidates: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let bounds = alternate_crop(line)?;
            line.text.chars().filter(|c| c.is_alphanumeric()).nth(1)?;
            Some((i, bounds, line.confidence?))
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    candidates.sort_by(|a, b| a.2.total_cmp(&b.2));
    candidates.truncate(MAX_RETRIES);
    let Ok(results) = recognize(candidates.iter().map(|&(_, bounds, _)| bounds).collect()) else {
        return;
    };
    for ((i, _, _), result) in candidates.into_iter().zip(results) {
        if let Some(candidate) = result
            && candidate.confidence > lines[i].confidence
        {
            lines[i].text = candidate.text;
            lines[i].confidence = candidate.confidence;
        }
    }
}

fn alternate_crop(line: &OcrLine) -> Option<OcrQuad> {
    let (x, y, w, h) = line.bounds.bounding_rect();
    let tilt = (line.bounds.points[0].y - line.bounds.points[1].y).abs();
    if line.confidence? >= 0.96 || !(20.0..=48.0).contains(&h) || w < h || tilt > 2.0 {
        return None;
    }
    // Remove slight baseline jitter on level UI text. For an already
    // horizontal box, trim a pixel of vertical expansion on each side.
    Some(if tilt > 0.0 {
        OcrQuad::from_rect(x.round(), y.round(), w.round(), h.round())
    } else {
        OcrQuad::from_rect(x, y + 1.0, w, h - 2.0)
    })
}

fn output_shape(session: &Session) -> Option<&[i64]> {
    let [output] = session.outputs() else {
        return None;
    };
    output.dtype().tensor_shape().map(|shape| &**shape)
}

fn batch_len(crops: &[Crop], steps: usize, classes: usize) -> usize {
    if steps == 0 {
        return 1;
    }
    let logits_bytes = steps
        .saturating_mul(classes)
        .saturating_mul(size_of::<f32>());
    // Orientation finishes before recognition starts. Its resized crops and
    // classifier tensors can coexist with the raw crops.
    let classifier_pixels = CLASSIFIER_WIDTH as usize * CLASSIFIER_HEIGHT as usize * RGB_CHANNELS;
    let classifier_bytes = classifier_pixels + (classifier_pixels + 2) * size_of::<f32>();
    let mut remaining = BATCH_BUDGET;
    crops
        .iter()
        .take(MAX_BATCH)
        .take_while(|crop| {
            let crop_bytes = crop.rows as usize * crop.width as usize * RGB_CHANNELS;
            let tensor_bytes =
                crop.rows as usize * crop.tensor_width as usize * RGB_CHANNELS * size_of::<f32>();
            let bytes = crop_bytes
                .saturating_add(classifier_bytes.max(tensor_bytes.saturating_add(logits_bytes)));
            if let Some(rest) = remaining.checked_sub(bytes) {
                remaining = rest;
                true
            } else {
                false
            }
        })
        .count()
        .max(1)
}

// Squashing a very long line hides the orientation of individual glyphs.
// Prefer edges spread over many scanlines to a blank or punctuation-only centre.
fn orientation_window(crop: &RgbImage) -> Option<image::SubImage<&RgbImage>> {
    let width = crop.height() * CLASSIFIER_WIDTH / CLASSIFIER_HEIGHT;
    if crop.width() <= (2 * CLASSIFIER_WIDTH).max(width) {
        return None;
    }
    let last = crop.width() - width;
    let score = |&x: &u32| {
        crop.as_raw()
            .chunks_exact(crop.width() as usize * RGB_CHANNELS)
            .step_by(2)
            .map(|row| {
                let pixels = row.as_chunks::<3>().0;
                pixels[x as usize..(x + width) as usize]
                    .windows(2)
                    .filter(|p| super::contrast(&p[0], &p[1]) >= 24)
                    .take(24)
                    .count()
            })
            .sum::<usize>()
    };
    let left = (0..last)
        .step_by((width / 2) as usize)
        .chain([last])
        .max_by_key(score)?;
    (score(&left) >= crop.height() as usize)
        .then(|| image::imageops::crop_imm(crop, left, 0, width, crop.height()))
}

const PAD: u32 = 2;

struct TinyCrop {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

impl TinyCrop {
    fn new(bounds: OcrQuad, (w, h): (u32, u32)) -> Self {
        let [a, b, _, d] = bounds.points;
        let left = (a.x.floor() as u32).saturating_sub(2).min(w - 1);
        let right = (b.x.ceil() as u32 + 1).clamp(left + 1, w);
        let top = (a.y.floor() as u32).min(h - 1);
        let bottom = (d.y.ceil() as u32).clamp(top + 1, h);
        Self {
            left,
            top,
            width: right - left,
            height: bottom - top,
        }
    }

    fn padded_height(&self) -> u32 {
        self.height + 2 * PAD
    }

    // A whole border row can be ink. Include both side margins and the
    // opposite edge in each local median, without sampling adjacent lines.
    fn background(&self, image: &RgbImage, edge: u32) -> image::Rgb<u8> {
        let at = |x, y| image.get_pixel(self.left + x, self.top + y);
        let mut samples = [[0u8; 40]; 3];
        for i in 0..8 {
            let x = (self.width - 1) * i / 7;
            let y = (1 + (self.height.saturating_sub(3) * i / 7)).min(self.height - 1);
            let pixels = [
                at(x, 0),
                at(x, self.height - 1),
                at(0, y),
                at(self.width - 1, y),
                at(x, edge),
            ];
            for (channel, values) in samples.iter_mut().enumerate() {
                for (j, pixel) in pixels.iter().enumerate() {
                    values[i as usize * 5 + j] = pixel[channel];
                }
            }
        }
        image::Rgb(samples.map(|mut values| *values.select_nth_unstable(20).1))
    }

    fn padded(&self, image: &RgbImage) -> RgbImage {
        let above = self.background(image, 0);
        let below = self.background(image, self.height - 1);
        RgbImage::from_fn(self.width, self.padded_height(), |x, y| {
            if y < PAD {
                above
            } else if y >= self.height + PAD {
                below
            } else {
                *image.get_pixel(self.left + x, self.top + y - PAD)
            }
        })
    }
}

struct Crop {
    index: usize,
    bounds: OcrQuad,
    rotate: bool,
    tiny: Option<TinyCrop>,
    rows: u32,
    width: u32,
    tensor_width: u32,
}

impl Crop {
    fn new(index: usize, bounds: OcrQuad, (height, width): (i64, i64), size: (u32, u32)) -> Self {
        let [a, b, _, d] = bounds.points;
        let box_width = (b.x - a.x).hypot(b.y - a.y);
        let box_height = (d.x - a.x).hypot(d.y - a.y);
        let rotate = box_height > box_width * 1.5;
        let (w, h) = if rotate {
            (box_height, box_width)
        } else {
            (box_width, box_height)
        };
        let rows = u32::try_from(height).ok().filter(|h| *h != 0).unwrap_or(48);
        let tiny =
            (!rotate && (1.0..=12.).contains(&h) && a.y == b.y && a.x == d.x && rows > h as u32)
                .then(|| TinyCrop::new(bounds, size));
        let (w, h) = tiny.as_ref().map_or((w, h.max(1.)), |crop| {
            (f64::from(crop.width), f64::from(crop.padded_height()))
        });
        let scaled = (f64::from(rows) * w / h)
            .ceil()
            .clamp(1.0, f64::from(MAX_WIDTH)) as u32;
        let tensor_width = u32::try_from(width)
            .ok()
            .filter(|w| *w != 0)
            .unwrap_or(scaled.max(320));
        Self {
            index,
            bounds,
            rotate,
            tiny,
            rows,
            width: scaled.min(tensor_width),
            tensor_width,
        }
    }

    fn extract(&self, image: &RgbImage) -> RgbImage {
        let [a, b, c, d] = self.bounds.points;
        if let Some(crop) = &self.tiny {
            return image::imageops::resize(
                &crop.padded(image),
                self.width,
                self.rows,
                FilterType::CatmullRom,
            );
        }
        RgbImage::from_fn(self.width, self.rows, |x, y| {
            let (u, v) = (
                (f64::from(x) + 0.5) / f64::from(self.width),
                (f64::from(y) + 0.5) / f64::from(self.rows),
            );
            let (u, v) = if self.rotate { (1.0 - v, u) } else { (u, v) };
            let interp =
                |a, b, c, d| (a * (1.0 - u) + b * u) * (1.0 - v) + (d * (1.0 - u) + c * u) * v;
            sample(
                image,
                interp(a.x, b.x, c.x, d.x),
                interp(a.y, b.y, c.y, d.y),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_crop_pads_with_local_background_not_adjacent_strokes() {
        for (paper, ink) in [(24, 238), (238, 24)] {
            let image = RgbImage::from_fn(48, 12, |x, y| {
                let stroke = !(2..10).contains(&y) || ((4..8).contains(&y) && x % 4 < 2);
                image::Rgb([if stroke { ink } else { paper }; 3])
            });
            let crop = Crop::new(
                0,
                OcrQuad::from_rect(0., 2., 48., 8.),
                (48, -1),
                image.dimensions(),
            );
            let pixels = crop.extract(&image);
            assert_eq!(pixels.dimensions(), (crop.width, 48));
            for y in [0, 1, 46, 47] {
                assert!(pixels.rows().nth(y).unwrap().all(|p| p.0 == [paper; 3]));
            }
            assert!(
                pixels
                    .rows()
                    .nth(24)
                    .unwrap()
                    .any(|p| p[0].abs_diff(ink) < 10)
            );
        }
    }

    #[test]
    fn batch_budget_counts_crops_inputs_and_outputs_before_extraction() {
        let bounds = OcrQuad::from_rect(0., 0., 320., 48.);
        let standard = std::array::from_fn::<_, MAX_BATCH, _>(|i| {
            Crop::new(i, bounds, (48, 320), (1024, 1024))
        });
        assert_eq!(batch_len(&standard, 0, 18_710), 1);
        assert_eq!(batch_len(&standard, 40, 18_710), 3);
        assert_eq!(batch_len(&standard, 80, 18_710), 2);
        assert_eq!(batch_len(&standard, usize::MAX, 18_710), 1);

        let wide = OcrQuad::from_rect(0., 0., 1024., 416.);
        let large = std::array::from_fn::<_, MAX_BATCH, _>(|i| {
            Crop::new(i, wide, (416, 1024), (1024, 1024))
        });
        // Two input tensors and logits fit. The crop buffers push them past 12 MiB.
        assert_eq!(batch_len(&large, 16, 100), 1);

        let padded = std::array::from_fn::<_, MAX_BATCH, _>(|i| {
            Crop::new(i, bounds, (1024, 2048), (1024, 1024))
        });
        // A single input tensor exceeds the budget. Keep the singleton path usable.
        assert_eq!(batch_len(&padded, 16, 100), 1);
    }

    #[test]
    fn optional_retry_is_capped_prioritized_and_keeps_originals_on_failure() {
        let mut lines: Vec<_> = (0..1000)
            .map(|i| OcrLine {
                bounds: OcrQuad::from_rect(0., i as f64, 120., 28.),
                text: "OK".into(),
                confidence: Some(0.9 - i as f32 * 0.0003),
            })
            .collect();
        lines[999].text = "✓".into();
        lines[998].text = "A".into();
        let original = lines.clone();
        let mut attempted = false;
        retry_uncertain(&mut lines, |boxes| {
            attempted = true;
            assert_eq!(boxes.len(), MAX_RETRIES);
            assert_eq!(boxes[0], alternate_crop(&original[997]).unwrap());
            Err(inference_error())
        });
        assert!(attempted);
        assert_eq!(lines, original);
        retry_uncertain(&mut lines, |boxes| {
            let mut results = vec![None; boxes.len()];
            results[1] = Some(OcrLine {
                text: "Yes".into(),
                bounds: boxes[1],
                confidence: Some(0.99),
            });
            Ok(results)
        });
        assert_eq!(lines[996].text, "Yes");
        assert_eq!(lines[996].bounds, original[996].bounds);
        assert_eq!(lines[997], original[997]);
    }

    #[test]
    fn alternate_sampling_is_limited_to_uncertain_near_horizontal_labels() {
        let mut line = OcrLine {
            bounds: OcrQuad::from_rect(2.25, 8.25, 130.0, 24.0),
            text: "Example".into(),
            confidence: Some(0.8),
        };
        assert_eq!(
            alternate_crop(&line),
            Some(OcrQuad::from_rect(2.25, 9.25, 130.0, 22.0))
        );
        line.confidence = Some(0.99);
        assert!(alternate_crop(&line).is_none());
        line.confidence = Some(0.8);
        line.bounds.points[1].y += 1.0;
        assert_eq!(
            alternate_crop(&line),
            Some(OcrQuad::from_rect(2., 8., 130., 24.))
        );
        line.bounds.points[1].y += 2.0;
        assert!(alternate_crop(&line).is_none());
        line.bounds = OcrQuad::from_rect(0., 0., 20., 40.);
        assert!(alternate_crop(&line).is_none());
    }

    #[test]
    fn long_lines_sample_the_last_glyph_even_at_the_width_limit() {
        for width in [1024, 2048, 2200] {
            let image = RgbImage::from_fn(width, 48, |x, _| {
                image::Rgb([if x >= width - 4 { 255 } else { 0 }; 3])
            });
            let crop = Crop::new(
                0,
                OcrQuad::from_rect(0., 0., f64::from(width), 48.),
                (48, -1),
                image.dimensions(),
            );
            assert_eq!(crop.width, width.min(MAX_WIDTH));
            assert_eq!(crop.tensor_width, crop.width);
            assert_eq!(
                crop.extract(&image).get_pixel(crop.width - 1, 24).0,
                [255; 3]
            );
        }
    }

    #[test]
    fn crop_keeps_its_singleton_shape_and_rotates_tall_boxes() {
        let narrow = Crop::new(
            2,
            OcrQuad::from_rect(2., 4., 40., 20.),
            (-1, -1),
            (1024, 1024),
        );
        let tall = Crop::new(
            1,
            OcrQuad::from_rect(4., 2., 10., 100.),
            (48, -1),
            (1024, 1024),
        );
        let fixed = Crop::new(0, tall.bounds, (48, 320), (1024, 1024));
        assert_eq!(
            (narrow.width, narrow.tensor_width, narrow.rotate),
            (96, 320, false)
        );
        assert_eq!(
            (tall.width, tall.tensor_width, tall.rotate),
            (480, 480, true)
        );
        assert_eq!(
            (fixed.width, fixed.tensor_width, fixed.rotate),
            (320, 320, true)
        );
    }

    #[test]
    fn tiny_rgb_keeps_equal_sum_ink_and_uses_actual_padded_aspect_ratio() {
        let image = RgbImage::from_fn(20, 12, |x, y| {
            image::Rgb(if (6..9).contains(&x) && (3..9).contains(&y) {
                [0, 255, 0]
            } else {
                [85; 3]
            })
        });
        let crop = Crop::new(
            0,
            OcrQuad::from_rect(4., 2., 6., 8.),
            (48, -1),
            image.dimensions(),
        );
        let pixels = crop.extract(&image);
        assert_eq!(pixels.dimensions(), (36, 48));
        let [r, g, b] = pixels.get_pixel(21, 24).0;
        assert!(g > 235 && r < 20 && b < 20);
        assert_eq!(pixels.get_pixel(21, 0).0, [85; 3]);
        let clipped = Crop::new(
            0,
            OcrQuad::from_rect(0., 2., 20., 8.),
            (48, -1),
            image.dimensions(),
        );
        assert_eq!(clipped.width, 80);
    }

    #[test]
    fn solid_stroke_on_one_edge_does_not_turn_padding_into_ink() {
        for edge in [2, 9] {
            let image = RgbImage::from_fn(48, 12, |_, y| {
                image::Rgb(
                    [if y == edge || !(2..10).contains(&y) {
                        238
                    } else {
                        24
                    }; 3],
                )
            });
            let crop = Crop::new(
                0,
                OcrQuad::from_rect(0., 2., 48., 8.),
                (48, -1),
                image.dimensions(),
            );
            let pixels = crop.extract(&image);
            for y in [0, 47] {
                assert!(pixels.rows().nth(y).unwrap().all(|p| p.0 == [24; 3]));
            }
        }
    }

    #[test]
    fn orientation_finds_ink_away_from_blank_or_punctuation_in_both_directions() {
        assert!(orientation_window(&RgbImage::new(2048, 48)).is_none());
        for punctuation in [false, true] {
            let image = RgbImage::from_fn(2048, 48, |x, y| {
                let text = (50..230).contains(&x) && (6..40).contains(&y) && x % 10 < 4;
                let dots = punctuation && (900..1100).contains(&x) && y == 20 && x % 2 == 0;
                image::Rgb([if text || dots { 255 } else { 0 }; 3])
            });
            for source in [&image, &image::imageops::rotate180(&image)] {
                let window = orientation_window(source).unwrap().to_image();
                assert_eq!(window.dimensions(), (96, 48));
                assert!(window.pixels().filter(|p| p[0] != 0).count() > 1000);
            }
        }
    }
}
