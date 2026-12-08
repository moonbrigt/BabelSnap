use super::{FrameView, PixelFormat, ScrollMatchOutcome, ScrollMatcher};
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
        let mut pixels_rgba =
            Vec::with_capacity((frame.height - start) as usize * frame.width as usize * 4);
        for row in frame.rows().skip(start as usize) {
            pixels_rgba.extend_from_slice(row)
        }
        if frame.format == PixelFormat::Bgra {
            for p in pixels_rgba.as_chunks_mut::<4>().0 {
                p.swap(0, 2)
            }
        }
        Self {
            pixels_rgba,
            width: frame.width,
            height: frame.height - start,
        }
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
    body: Option<std::ops::Range<usize>>,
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
            body: None,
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
        let (mut outcome, mut body) =
            ScrollMatcher::match_regions(self.last.view(), frame, self.body.clone());
        if outcome == ScrollMatchOutcome::NoOverlap {
            let tail = i64::from(self.height - frame.height);
            // Reconstruct two overlapping views from committed strips on demand.
            // A rejected frame never becomes a reference or changes output pixels.
            for origin in [tail, (tail - i64::from(frame.height * 3 / 4)).max(0)] {
                if origin == self.position {
                    continue;
                }
                let anchor = self.retained_view(origin as u32);
                let matched = ScrollMatcher::match_regions(anchor.view(), frame, self.body.clone());
                if matched.0 != ScrollMatchOutcome::NoOverlap {
                    reference = origin;
                    (outcome, body) = matched;
                    if outcome == ScrollMatchOutcome::Stationary {
                        self.position = origin;
                        self.last = ScrollStrip::copy(frame, 0);
                    }
                    break;
                }
            }
        }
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
                let footer = frame.height
                    - body
                        .as_ref()
                        .expect("a match identifies the moving region")
                        .end as u32;
                let last = ScrollStrip::copy(frame, 0);
                let (remove, source) = if end <= i64::from(self.height) {
                    (0, frame.height)
                } else if reference + i64::from(frame.height) == i64::from(self.height) {
                    (frame.height - seam_in_prev, seam_in_next)
                } else {
                    // The seam is against a rolled-back viewport. Keep already collected rows.
                    (footer, (i64::from(self.height - footer) - position) as u32)
                };
                self.replace_tail(remove, frame, source);
                self.body = body;
                self.position = position;
                self.height = i64::from(self.height).max(end) as u32;
                self.last = last;
                self.stationary = 0;
            }
            ScrollMatchOutcome::Stationary => {
                if self.position + i64::from(frame.height) == i64::from(self.height)
                    && let Some(body) = &self.body
                {
                    let start = body.end as u32;
                    let footer = frame.height - start;
                    if footer > 0
                        && !self
                            .last
                            .view()
                            .rows()
                            .skip(start as usize)
                            .eq(frame.rows().skip(start as usize))
                    {
                        self.replace_tail(footer, frame, start);
                        self.last = ScrollStrip::copy(frame, 0);
                    }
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
    fn retained_view(&self, origin: u32) -> ScrollStrip {
        let h = self.last.height;
        let body = self.body.clone().unwrap_or(0..h as usize);
        let stride = self.width() as usize * 4;
        let mut pixels = Vec::with_capacity(h as usize * stride);
        for wanted in [
            0..body.start as u32,
            origin + body.start as u32..origin + body.end as u32,
            self.height - (h - body.end as u32)..self.height,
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

    fn replace_tail(&mut self, mut remove: u32, frame: FrameView<'_>, source: u32) {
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
            self.strips.push(ScrollStrip::copy(frame, source));
        }
    }
    pub fn width(&self) -> u32 {
        self.last.width
    }
    pub fn total_height(&self) -> u32 {
        self.height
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
