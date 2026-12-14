use super::{
    FrameView, IntRect, PixelFormat, ScrollMatchOutcome, ScrollMatcher,
    scroll_matcher::AnchorConflict,
};
use serde::Serialize;
use thiserror::Error;

pub const MAX_SCROLL_HEIGHT: u32 = 120_000;
const MAX_SCROLL_PIXELS: u32 = 32_000_000;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScrollError {
    #[error("截图数据或尺寸无效")]
    InvalidFrame,
    #[error("长图超过尺寸或内存上限")]
    Limit,
    #[error("长图裁剪范围无效")]
    InvalidCrop,
}
#[derive(Debug, Clone)]
pub struct ScrollStrip {
    pub pixels_rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}
impl ScrollStrip {
    pub fn view(&self) -> FrameView<'_> {
        FrameView::rgba(self.width, self.height, &self.pixels_rgba)
    }
    fn copy(frame: FrameView<'_>, start: u32) -> Self {
        let mut strip = Self {
            pixels_rgba: Vec::new(),
            width: frame.width,
            height: frame.height - start,
        };
        strip.read(frame, start);
        strip
    }

    fn read(&mut self, frame: FrameView<'_>, start: u32) {
        let stride = self.width as usize * 4;
        let length = self.height as usize * stride;
        self.pixels_rgba.clear();
        self.pixels_rgba.reserve(length);
        if frame.stride == stride {
            let offset = start as usize * stride;
            self.pixels_rgba
                .extend_from_slice(&frame.pixels[offset..offset + length]);
        } else {
            for row in frame.rows().skip(start as usize) {
                self.pixels_rgba.extend_from_slice(row);
            }
        }
        if frame.format == PixelFormat::Bgra {
            for p in self.pixels_rgba.as_chunks_mut::<4>().0 {
                p.swap(0, 2)
            }
        }
    }

    fn side_template(&self, viewport: IntRect) -> Vec<u8> {
        const SAMPLES: usize = 31;
        let end = viewport.bottom() as usize;
        let start = (viewport.y as usize).max(end.saturating_sub(SAMPLES * 3));
        let rows: Vec<_> = self
            .view()
            .rows()
            .skip(start)
            .take(end - start)
            .step_by(3)
            .map(|row| row.as_chunks::<4>().0)
            .collect();
        let mut template = Vec::with_capacity(self.width as usize * 4);
        let mut pixels = [[0u8; 4]; SAMPLES];
        for x in 0..self.width as usize {
            for (pixel, row) in pixels.iter_mut().zip(&rows) {
                *pixel = row[x];
            }
            let (_, median, _) = pixels[..rows.len()].select_nth_unstable(rows.len() / 2);
            template.extend_from_slice(median);
        }
        template
    }
}
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ScrollDebugEntry {
    pub frame_count: u32,
    pub stitched_height: u32,
    pub stationary_streak: u32,
    #[serde(flatten)]
    pub result: ScrollMatchOutcome,
}

#[derive(Debug)]
pub struct ScrollSession {
    strips: Vec<ScrollStrip>,
    last: ScrollStrip,
    height: u32,
    limit: u32,
    position: i64,
    viewport: Option<IntRect>,
    side_row: Option<Vec<u8>>,
    stationary: u32,
    content_revision: u64,
    frame_count: u32,
    crop: Option<std::ops::Range<u32>>,
    debug: Option<Vec<ScrollDebugEntry>>,
}
impl ScrollSession {
    pub fn new(first: FrameView<'_>, max_height: u32, debug: bool) -> Result<Self, ScrollError> {
        if !first.is_valid() {
            return Err(ScrollError::InvalidFrame);
        }
        let limit = max_height
            .min(MAX_SCROLL_HEIGHT)
            .min(MAX_SCROLL_PIXELS / first.width);
        if first.height > limit {
            return Err(ScrollError::Limit);
        }
        let last = ScrollStrip::copy(first, 0);
        Ok(Self {
            strips: vec![last.clone()],
            last,
            height: first.height,
            limit,
            position: 0,
            viewport: None,
            side_row: None,
            stationary: 0,
            content_revision: 0,
            frame_count: 1,
            crop: None,
            debug: debug.then(Vec::new),
        })
    }
    pub fn append_frame(
        &mut self,
        frame: FrameView<'_>,
    ) -> Result<ScrollMatchOutcome, ScrollError> {
        if !frame.is_valid() || frame.width != self.last.width || frame.height != self.last.height {
            return Err(ScrollError::InvalidFrame);
        }
        let mut reference = self.position;
        let mut alignment = ScrollMatcher::match_regions(self.last.view(), frame, self.viewport);
        let disputed = matches!(alignment, Err(AnchorConflict::DisputedColumns));
        if disputed || matches!(alignment, Ok((ScrollMatchOutcome::NoOverlap, _))) {
            let tail = i64::from(self.height - frame.height);
            let moving_height = self.viewport.map_or(frame.height, |r| r.height as u32);
            // Reconstruct two overlapping views from committed strips on demand.
            // A rejected frame never becomes a reference or changes output pixels.
            for origin in [tail, (tail - i64::from(moving_height * 3 / 4)).max(0)] {
                if origin == self.position {
                    continue;
                }
                let anchor = self.retained_view(origin as u32);
                alignment = ScrollMatcher::match_regions(anchor.view(), frame, self.viewport);
                let Ok((outcome, _)) = alignment else {
                    break;
                };
                if outcome != ScrollMatchOutcome::NoOverlap {
                    // Sparse chat bubbles may disagree in individual bands
                    // after a long rollback. Only rejoin that case at an
                    // already committed, byte-identical viewport.
                    if disputed && !self.has_retained_view(origin, outcome, frame) {
                        alignment = Err(AnchorConflict::DisputedColumns);
                        break;
                    }
                    reference = origin;
                    if outcome == ScrollMatchOutcome::Stationary {
                        self.position = origin;
                        self.last.read(frame, 0);
                    }
                    break;
                }
            }
        }
        let (outcome, viewport) = alignment.unwrap_or((ScrollMatchOutcome::NoOverlap, None));
        match outcome {
            ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                ..
            } => {
                let position = reference + i64::from(seam_in_prev) - i64::from(seam_in_next);
                let end = position + i64::from(frame.height);
                if end > i64::from(self.limit) {
                    return Err(ScrollError::Limit);
                }
                let viewport = viewport.expect("a match identifies the moving viewport");
                let bottom = viewport.bottom() as u32;
                let footer = frame.height - bottom;
                if viewport.width as u32 != frame.width && self.side_row.is_none() {
                    let initial = self.strips.first().expect("first capture retained");
                    self.side_row = Some(initial.side_template(viewport));
                }
                if end <= i64::from(self.height) {
                    self.refresh_footer(frame, bottom);
                } else if viewport.width as u32 != frame.width {
                    let source = (i64::from(self.height - footer) - position) as u32;
                    self.replace_tail(footer, frame, source, Some(viewport));
                } else if reference + i64::from(frame.height) == i64::from(self.height) {
                    self.replace_tail(frame.height - seam_in_prev, frame, seam_in_next, None);
                } else {
                    // The seam is against a rolled-back viewport. Keep already collected rows.
                    let source = (i64::from(self.height - footer) - position) as u32;
                    self.replace_tail(footer, frame, source, None);
                }
                self.viewport = Some(viewport);
                self.position = position;
                self.height = i64::from(self.height).max(end) as u32;
                self.last.read(frame, 0);
                self.stationary = 0;
            }
            ScrollMatchOutcome::Stationary => {
                if self.position + i64::from(frame.height) == i64::from(self.height)
                    && let Some(viewport) = self.viewport
                {
                    self.refresh_footer(frame, viewport.bottom() as u32);
                }
                self.stationary = self.stationary.saturating_add(1);
            }
            ScrollMatchOutcome::NoOverlap => self.stationary = 0,
        }
        self.frame_count = self.frame_count.saturating_add(1);
        if let Some(entries) = &mut self.debug {
            entries.push(ScrollDebugEntry {
                frame_count: self.frame_count,
                stitched_height: self.height,
                stationary_streak: self.stationary,
                result: outcome,
            });
        }
        Ok(outcome)
    }
    fn has_retained_view(
        &self,
        origin: i64,
        outcome: ScrollMatchOutcome,
        frame: FrameView<'_>,
    ) -> bool {
        let Some(rect) = self.viewport else {
            return false;
        };
        let mut position = origin;
        if let ScrollMatchOutcome::Matched {
            seam_in_prev,
            seam_in_next,
            ..
        } = outcome
        {
            position += i64::from(seam_in_prev) - i64::from(seam_in_next);
        }
        if frame.format != PixelFormat::Rgba
            || position < 0
            || position + i64::from(frame.height) > i64::from(self.height)
        {
            return false;
        }
        let bytes = rect.x as usize * 4..rect.right() as usize * 4;
        self.strips
            .iter()
            .flat_map(|s| s.pixels_rgba.chunks_exact(self.width() as usize * 4))
            .skip(position as usize + rect.y as usize)
            .zip(frame.rows().skip(rect.y as usize))
            .take(rect.height as usize)
            .all(|(a, b)| a[bytes.clone()] == b[bytes.clone()])
    }

    fn retained_view(&self, origin: u32) -> ScrollStrip {
        let h = self.last.height;
        let (top, bottom) = self
            .viewport
            .map_or((0, h), |r| (r.y as u32, r.bottom() as u32));
        let stride = self.width() as usize * 4;
        let mut pixels = Vec::with_capacity(h as usize * stride);
        for wanted in [
            0..top,
            origin + top..origin + bottom,
            self.height - (h - bottom)..self.height,
        ] {
            let mut y = 0;
            for strip in &self.strips {
                let start = wanted.start.max(y);
                let end = wanted.end.min(y + strip.height);
                if start < end {
                    pixels.extend_from_slice(
                        &strip.pixels_rgba
                            [(start - y) as usize * stride..(end - y) as usize * stride],
                    );
                }
                y += strip.height;
                if y >= wanted.end {
                    break;
                }
            }
        }
        ScrollStrip {
            width: self.width(),
            height: h,
            pixels_rgba: pixels,
        }
    }

    fn refresh_footer(&mut self, frame: FrameView<'_>, bottom: u32) {
        let footer = frame.height - bottom;
        if footer > 0 {
            let tail = self.strips.last().expect("footer retained");
            let same = tail
                .view()
                .rows()
                .skip((tail.height - footer) as usize)
                .eq(frame.rows().skip(bottom as usize));
            if frame.format != PixelFormat::Rgba || !same {
                self.replace_tail(footer, frame, bottom, None);
            }
        }
    }

    fn replace_tail(
        &mut self,
        mut remove: u32,
        frame: FrameView<'_>,
        source: u32,
        inset: Option<IntRect>,
    ) {
        if remove != 0 || source < frame.height {
            self.content_revision += 1;
        }
        while remove > 0 {
            let strip = self
                .strips
                .last_mut()
                .expect("seam inside retained viewport");
            if strip.height <= remove {
                remove -= strip.height;
                self.strips.pop();
            } else {
                strip.height -= remove;
                strip
                    .pixels_rgba
                    .truncate(strip.width as usize * strip.height as usize * 4);
                strip.pixels_rgba.shrink_to_fit();
                remove = 0;
            }
        }
        if source < frame.height {
            let mut strip = ScrollStrip::copy(frame, source);
            if let (Some(r), Some(side)) = (inset, &self.side_row) {
                let stride = frame.width as usize * 4;
                let left = r.x as usize * 4;
                let right = r.right() as usize * 4;
                // Use the usual side colors near the join so a row crossing
                // sidebar lettering does not stretch its strokes down the image.
                // The next frame contributes only new middle pixels and its footer.
                for row in strip
                    .pixels_rgba
                    .chunks_exact_mut(stride)
                    .take((r.bottom() as u32 - source) as usize)
                {
                    row[..left].copy_from_slice(&side[..left]);
                    row[right..].copy_from_slice(&side[right..]);
                }
            }
            self.strips.push(strip);
        }
    }
    pub fn width(&self) -> u32 {
        self.last.width
    }
    pub fn total_height(&self) -> u32 {
        self.height
    }
    /// Verified scrollable rectangle in coordinates local to the capture.
    pub fn active_viewport(&self) -> Option<IntRect> {
        self.viewport
    }
    pub fn frame_count(&self) -> u32 {
        self.frame_count
    }
    pub fn at_limit(&self) -> bool {
        self.height == self.limit
    }
    pub fn stationary_streak(&self) -> u32 {
        self.stationary
    }
    pub fn should_auto_stop(&self) -> bool {
        self.stationary >= 3
    }
    pub fn strips(&self) -> &[ScrollStrip] {
        &self.strips
    }
    /// Changes when the stitched pixels change, including a stationary footer refresh.
    pub fn content_revision(&self) -> u64 {
        self.content_revision
    }
    pub fn debug_entries(&self) -> &[ScrollDebugEntry] {
        self.debug.as_deref().unwrap_or(&[])
    }
    /// Select a half-open interval in original stitched-image coordinates for export.
    pub fn crop_vertical(&mut self, top: u32, bottom: u32) -> Result<(), ScrollError> {
        if top >= bottom || bottom > self.height {
            return Err(ScrollError::InvalidCrop);
        }
        self.crop = Some(top..bottom);
        Ok(())
    }
    pub fn output_rows(&self) -> std::ops::Range<u32> {
        self.crop.clone().unwrap_or(0..self.height)
    }
}

#[cfg(test)]
#[path = "scroll_chat_tests.rs"]
mod chat_tests;
