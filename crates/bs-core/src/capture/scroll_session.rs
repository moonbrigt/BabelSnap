use super::{
    FrameView, IntRect, PixelFormat, ScrollMatchOutcome, ScrollMatcher,
    scroll_matcher::{AnchorConflict, FastMatch, LumaCache, SignatureCache},
};
use serde::Serialize;
use std::collections::VecDeque;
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

// Strip starts and postings share stable signed document coordinates.
// Prepending changes only the first start. Export cropping is non-destructive
// and must not remove anything from the navigation index.
#[derive(Debug, Default)]
struct RowIndex {
    starts: VecDeque<i32>,
    columns: [usize; 32],
    locations: std::collections::HashMap<u64, VecDeque<i32>>,
}

impl RowIndex {
    fn initialize(&mut self, first: FrameView<'_>, r: IntRect) {
        // Include narrow side columns even when the center is whitespace.
        // Keep the outermost pixels clear of edge controls.
        let width = r.width as usize;
        let inset = (width / 25).min(8);
        self.columns = std::array::from_fn(|i| {
            r.x as usize + inset + (width - 2 * inset) * (2 * i + 1) / (2 * self.columns.len())
        });
        self.starts.push_back(0);
        self.insert(first, r.y as u32..r.bottom() as u32, 0, false);
    }

    fn key(&self, row: &[u8], format: PixelFormat) -> u64 {
        let pixels = row.as_chunks::<4>().0;
        let mut hash = 0u64;
        for &x in &self.columns {
            let mut p = pixels[x];
            if format == PixelFormat::Bgra {
                p.swap(0, 2);
            }
            hash = (hash ^ u64::from(u32::from_le_bytes(p))).wrapping_mul(0x9e3779b185ebca87);
        }
        hash
    }

    fn insert(
        &mut self,
        frame: FrameView<'_>,
        rows: std::ops::Range<u32>,
        base: i32,
        prepend: bool,
    ) {
        self.locations.reserve(rows.len());

        for i in 0..rows.len() as u32 {
            let y = if prepend {
                rows.end - 1 - i
            } else {
                rows.start + i
            };
            let key = self.key(frame.row(y as usize), frame.format);
            let list = self.locations.entry(key).or_default();
            if prepend {
                list.push_front(base + y as i32);
            } else {
                list.push_back(base + y as i32);
            }
        }
    }

    fn remove(&mut self, frame: FrameView<'_>, rows: std::ops::Range<u32>, base: i32) {
        for y in rows.rev() {
            let key = self.key(frame.row(y as usize), frame.format);
            if let Some(list) = self.locations.get_mut(&key) {
                debug_assert_eq!(list.back(), Some(&(base + y as i32)));
                list.pop_back();
                if list.is_empty() {
                    self.locations.remove(&key);
                }
            }
        }
    }

    fn replace_key(&mut self, row: i32, old: u64, new: u64) {
        if old == new {
            return;
        }
        let list = self.locations.get_mut(&old).expect("committed row indexed");
        let at = list.binary_search(&row).expect("old row posting");
        list.remove(at);
        if list.is_empty() {
            self.locations.remove(&old);
        }
        let list = self.locations.entry(new).or_default();
        let at = list.partition_point(|&y| y < row);
        list.insert(at, row);
    }

    // Choose a rare scanline. Every exact placement must contain it.
    // Ignore unbounded posting lists for whitespace or common texture.
    fn candidates(&self, frame: FrameView<'_>, r: IntRect) -> Option<(i32, &VecDeque<i32>)> {
        let mut best = None;
        let mut fewest = 25;
        for y in r.y..r.bottom() {
            let key = self.key(frame.row(y as usize), frame.format);
            if let Some(list) = self.locations.get(&key)
                && list.len() < fewest
            {
                best = Some((y, list));
                fewest = list.len();
                if fewest == 1 {
                    break;
                }
            }
        }
        best
    }
}

struct Recovery {
    origin: i64,
    position: i64,
    retained: bool,
    alignment: (ScrollMatchOutcome, Option<IntRect>),
}

fn matched_position(origin: i64, outcome: ScrollMatchOutcome) -> i64 {
    match outcome {
        ScrollMatchOutcome::Matched {
            seam_in_prev,
            seam_in_next,
            ..
        } => origin + i64::from(seam_in_prev) - i64::from(seam_in_next),
        _ => origin,
    }
}

// A capture worker can lend its existing immutable allocation to the
// matcher. Borrowed views still use the reusable, normalized RGBA buffer.
type SharedPixels = std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>;

struct SharedRgba(SharedPixels);

fn live_frame<'a>(last: &'a ScrollStrip, shared: Option<&'a SharedRgba>) -> FrameView<'a> {
    match shared {
        Some(p) => FrameView::rgba(last.width, last.height, p.0.as_ref().as_ref()),
        None => last.view(),
    }
}

impl std::fmt::Debug for SharedRgba {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedRgba")
    }
}

#[derive(Debug, Default)]
struct MatchCache {
    index: RowIndex,
    signatures: SignatureCache,
    luma: LumaCache,
    shared: Option<SharedRgba>,
}

#[derive(Debug)]
pub struct ScrollSession {
    strips: VecDeque<ScrollStrip>,
    cache: Box<MatchCache>,
    last: ScrollStrip,
    height: u32,
    limit: u32,
    position: i64,
    viewport: Option<IntRect>,
    side_row: Option<Vec<u8>>,
    stationary: u32,
    content_revision: u64,
    head_revision: u64,
    last_growth_at_head: bool,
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
        let last = ScrollStrip {
            width: first.width,
            height: first.height,
            pixels_rgba: Vec::new(),
        };
        Ok(Self {
            strips: VecDeque::from([ScrollStrip::copy(first, 0)]),
            cache: Box::default(),
            last,
            height: first.height,
            limit,
            position: 0,
            viewport: None,
            side_row: None,
            stationary: 0,
            content_revision: 0,
            head_revision: 0,
            last_growth_at_head: false,
            frame_count: 1,
            crop: None,
            debug: debug.then(Vec::new),
        })
    }
    pub fn append_frame(
        &mut self,
        frame: FrameView<'_>,
    ) -> Result<ScrollMatchOutcome, ScrollError> {
        self.append(frame, None)
    }

    /// Keep the caller's immutable, tightly packed RGBA allocation as
    /// the live reference. Only newly committed strips need a pixel copy.
    pub fn append_shared_rgba(
        &mut self,
        width: u32,
        height: u32,
        pixels: std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>,
    ) -> Result<ScrollMatchOutcome, ScrollError> {
        let frame = FrameView::rgba(width, height, pixels.as_ref().as_ref());
        self.append(frame, Some(SharedRgba(pixels.clone())))
    }

    fn remember(&mut self, frame: FrameView<'_>, shared: Option<SharedRgba>) {
        if shared.is_some() {
            self.last.pixels_rgba = Vec::new();
        } else {
            self.last.read(frame, 0);
        }
        self.cache.shared = shared;
    }

    fn append(
        &mut self,
        frame: FrameView<'_>,
        shared: Option<SharedRgba>,
    ) -> Result<ScrollMatchOutcome, ScrollError> {
        if !frame.is_valid() || frame.width != self.last.width || frame.height != self.last.height {
            return Err(ScrollError::InvalidFrame);
        }
        // The first strip is itself the live reference up to the first
        // accepted move. Never duplicate it just to start a capture.
        let previous = if self.viewport.is_none() {
            self.strips[0].view()
        } else {
            live_frame(&self.last, self.cache.shared.as_ref())
        };
        let mut reference = self.position;
        let fast =
            ScrollMatcher::fast_match(previous, frame, self.viewport, &mut self.cache.signatures);
        self.cache.luma.begin(matches!(fast, FastMatch::Distant));
        let mut alignment = match fast {
            FastMatch::Aligned(outcome, rect) => Ok((outcome, rect)),
            FastMatch::Distant => match self.indexed(frame, true) {
                Ok(Some(winner)) => {
                    reference = winner.origin;
                    Ok(winner.alignment)
                }
                Err(conflict) => Err(conflict),
                Ok(None) => ScrollMatcher::match_regions(
                    previous,
                    frame,
                    self.viewport,
                    &mut self.cache.luma,
                ),
            },
            FastMatch::Fallback => {
                ScrollMatcher::match_regions(previous, frame, self.viewport, &mut self.cache.luma)
            }
        };
        let disputed = matches!(alignment, Err(AnchorConflict::DisputedColumns));
        if disputed || matches!(alignment, Ok((ScrollMatchOutcome::NoOverlap, _))) {
            match self.recover(frame, disputed) {
                Ok(Some(winner)) => {
                    reference = winner.origin;
                    alignment = Ok(winner.alignment);
                }
                Ok(None) => {}
                Err(conflict) => alignment = Err(conflict),
            }
        }
        // A historical anchor can recover the current position with a
        // nonzero shift relative to itself. Only motion relative to the
        // last frame takes precedence over a stationary indicator.
        let unresolved = match alignment {
            Ok((ScrollMatchOutcome::NoOverlap, _)) => true,
            Ok((outcome @ ScrollMatchOutcome::Matched { .. }, _)) => {
                matched_position(reference, outcome) == self.position
            }
            _ => false,
        };
        if unresolved
            && let Some(r) = self.viewport
            && ScrollMatcher::only_indicator_changed(previous, frame, r)
        {
            reference = self.position;
            alignment = Ok((ScrollMatchOutcome::Stationary, None));
        }
        let (outcome, viewport) = alignment.unwrap_or((ScrollMatchOutcome::NoOverlap, None));
        match outcome {
            ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                ..
            } => {
                let position = matched_position(reference, outcome);
                let end = position + i64::from(frame.height);
                let prepend = (-position).max(0) as u32;
                if end > i64::from(self.limit) || prepend > self.limit - self.height {
                    return Err(ScrollError::Limit);
                }
                let viewport = viewport.expect("a match identifies the moving viewport");
                let bottom = viewport.bottom() as u32;
                let footer = frame.height - bottom;
                let inset = (viewport.width as u32 != frame.width).then_some(viewport);
                if inset.is_some() && self.side_row.is_none() {
                    let initial = self.strips.front().expect("first capture retained");
                    self.side_row = Some(initial.side_template(viewport));
                }
                if self.viewport.is_none() {
                    self.cache.index.initialize(self.strips[0].view(), viewport);
                }
                self.cache.signatures.accepted(viewport, frame);
                self.cache.luma.accepted(self.viewport == Some(viewport));
                self.remember(frame, shared);
                if prepend > 0 {
                    self.restore_corner(viewport, prepend);
                    self.replace_head(viewport.y as u32, frame, prepend, inset);
                    self.height += prepend;
                    self.last_growth_at_head = true;
                    if let Some(crop) = &mut self.crop {
                        crop.start += prepend;
                        crop.end += prepend;
                    }
                } else if end <= i64::from(self.height) {
                    if position == 0 {
                        self.refresh_header(frame, viewport.y as u32);
                    }
                    self.refresh_footer(frame, bottom);
                } else {
                    let (remove, source) =
                        if reference + i64::from(frame.height) == i64::from(self.height) {
                            (frame.height - seam_in_prev, seam_in_next)
                        } else {
                            // A rollback seam is behind the committed tail. Keep collected rows.
                            (footer, (i64::from(self.height - footer) - position) as u32)
                        };
                    self.replace_tail(remove, frame, source, Some(viewport));
                    self.height = end as u32;
                    self.last_growth_at_head = false;
                }
                self.viewport = Some(viewport);
                self.position = position.max(0);
                self.stationary = 0;
            }
            ScrollMatchOutcome::Stationary => {
                if reference != self.position {
                    // Stationary relative to a historical anchor, not the live view.
                    self.position = reference;
                    if let Some(r) = self.viewport {
                        self.cache.signatures.accepted(r, frame);
                        self.cache.luma.accepted(true);
                    }
                    self.remember(frame, shared);
                    self.stationary = 0;
                } else {
                    self.stationary = self.stationary.saturating_add(1);
                }
                if let Some(viewport) = self.viewport {
                    if self.position == 0 {
                        self.refresh_header(frame, viewport.y as u32);
                    }
                    if self.position + i64::from(frame.height) == i64::from(self.height) {
                        self.refresh_footer(frame, viewport.bottom() as u32);
                    }
                }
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
    fn indexed(
        &self,
        frame: FrameView<'_>,
        allow_badge: bool,
    ) -> Result<Option<Recovery>, AnchorConflict> {
        let Some(r) = self.viewport else {
            return Ok(None);
        };
        let Some((y, rows)) = self.cache.index.candidates(frame, r) else {
            return Ok(None);
        };
        let tail = i64::from(self.height - frame.height);
        let (mut exact, mut tolerant) = (None, None);
        let mut current = None;
        for &row in rows {
            let position = i64::from(row - y - self.cache.index.starts[0]);
            if !(0..=tail).contains(&position) {
                continue;
            }
            let Some(retained) = self.verify_retained(position as u32, frame, r, allow_badge)
            else {
                continue;
            };
            if position == self.position {
                current = Some(retained);
            }
            let group = if retained { &mut exact } else { &mut tolerant };
            *group = Some(if group.is_none() {
                Ok(position)
            } else {
                Err(AnchorConflict::MultipleOffsets)
            });
        }
        // A changed badge can even make the live frame identical to an
        // older card. Compare the live pixels too, since committed overlays
        // and the rarest row may differ from the last captured frame.
        let retained = exact.is_some();
        let Some(winner) = exact.or(tolerant) else {
            return Ok(None);
        };
        if current.is_none() && allow_badge {
            current = self.verify_retained(self.position(), frame, r, true);
        }
        let previous = live_frame(&self.last, self.cache.shared.as_ref());
        if current.is_some() || ScrollMatcher::only_indicator_changed(previous, frame, r) {
            return Ok(Some(Recovery {
                origin: self.position,
                position: self.position,
                retained: current == Some(true),
                alignment: (ScrollMatchOutcome::Stationary, None),
            }));
        }

        let position = winner?;
        // The alignment is relative to a retained anchor, never a
        // fabricated seam across the gap from the last live frame.
        let step = if position == tail || position == 0 {
            0
        } else {
            position.min(i64::from(r.height / 2)) as u32
        };
        let outcome = if step == 0 {
            ScrollMatchOutcome::Stationary
        } else {
            ScrollMatchOutcome::Matched {
                shift_px: step,
                seam_in_prev: r.bottom() as u32,
                seam_in_next: r.bottom() as u32 - step,
                score: 1.0,
            }
        };
        Ok(Some(Recovery {
            origin: position - i64::from(step),
            position,
            retained,
            alignment: (outcome, Some(r)),
        }))
    }

    fn verify_retained(
        &self,
        position: u32,
        frame: FrameView<'_>,
        r: IntRect,
        allow_badge: bool,
    ) -> Option<bool> {
        let start = position + r.y as u32;
        let wanted = self.cache.index.starts[0] + start as i32;
        let strip = self.cache.index.starts.partition_point(|&y| y <= wanted) - 1;
        let skip = (wanted - self.cache.index.starts[strip]) as usize;
        let bytes = r.x as usize * 4..r.right() as usize * 4;
        let rows = self
            .strips
            .range(strip..)
            .flat_map(|s| s.pixels_rgba.chunks_exact(self.width() as usize * 4))
            .skip(skip)
            .take(r.height as usize);
        let mut changed = 0;
        let mut transitions = 0;
        let mut prior = None;
        for (a, b) in rows.zip(frame.rows().skip(r.y as usize)) {
            let (a, b) = (&a[bytes.clone()], &b[bytes.clone()]);
            let equal = match frame.format {
                PixelFormat::Rgba => a == b,
                PixelFormat::Bgra => a
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(b.as_chunks::<4>().0)
                    .all(|(p, &[b, g, r, a])| *p == [r, g, b, a]),
            };
            if !equal {
                if !allow_badge
                    || frame.format != PixelFormat::Rgba
                    || !ScrollMatcher::edge_badge(a, b)
                {
                    return None;
                }
                changed += 1;
                if changed * 6 > r.height {
                    return None;
                }
            }
            if transitions < 8 {
                if prior.is_some_and(|p| p != a) {
                    transitions += 1;
                }
                prior = Some(a);
            }
        }
        (transitions >= 4 && ScrollMatcher::detailed_view(frame, r)).then_some(changed == 0)
    }

    fn recover(
        &self,
        frame: FrameView<'_>,
        disputed: bool,
    ) -> Result<Option<Recovery>, AnchorConflict> {
        if let Some(winner) = self.indexed(frame, false)? {
            return Ok(Some(winner));
        }
        let tail = i64::from(self.height - frame.height);
        let moving_height = self.viewport.map_or(frame.height, |r| r.height as u32);
        let step = i64::from(moving_height * 3 / 4).min(tail);
        let origins = [tail, tail - step, 0, step];
        let mut best: Option<Recovery> = None;
        let mut ambiguous = false;
        // Recovery changes the anchor but compares the same incoming frame.
        let mut cache = LumaCache::default();
        for (index, origin) in origins.into_iter().enumerate() {
            if origin == self.position || origins[..index].contains(&origin) {
                continue;
            }
            cache.next_anchor();
            let anchor = self.retained_view(origin as u32);
            let Ok(alignment) =
                ScrollMatcher::match_regions(anchor.view(), frame, self.viewport, &mut cache)
            else {
                continue;
            };
            if alignment.0 == ScrollMatchOutcome::NoOverlap {
                continue;
            }
            let position = matched_position(origin, alignment.0);
            let retained = self.has_retained_view(position, frame);
            // Only an exact retained view can resolve disputed columns or
            // overrule a conflicting partial overlap at the other edge.
            if disputed && !retained {
                continue;
            }
            if let Some(current) = &best {
                if current.retained == retained {
                    ambiguous |= current.position != position;
                    continue;
                }
                if current.retained {
                    continue;
                }
            }
            best = Some(Recovery {
                origin,
                position,
                retained,
                alignment,
            });
            ambiguous = false;
        }
        if ambiguous {
            Err(AnchorConflict::MultipleOffsets)
        } else {
            Ok(best)
        }
    }

    fn has_retained_view(&self, position: i64, frame: FrameView<'_>) -> bool {
        let Some(rect) = self.viewport else {
            return false;
        };
        if position < 0 || position + i64::from(frame.height) > i64::from(self.height) {
            return false;
        }
        self.verify_retained(position as u32, frame, rect, false) == Some(true)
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
            if wanted.is_empty() {
                continue;
            }
            let base = self.cache.index.starts[0];
            let first = self
                .cache
                .index
                .starts
                .partition_point(|&v| v <= base + wanted.start as i32)
                - 1;
            let mut y = (self.cache.index.starts[first] - base) as u32;
            for strip in self.strips.range(first..) {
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

    fn refresh_header(&mut self, frame: FrameView<'_>, top: u32) {
        if top > 0 {
            let same = self.strips[0]
                .view()
                .rows()
                .take(top as usize)
                .eq(frame.rows().take(top as usize));
            if frame.format != PixelFormat::Rgba || !same {
                self.replace_head(top, frame, 0, None);
            }
        }
    }

    fn refresh_footer(&mut self, frame: FrameView<'_>, bottom: u32) {
        let footer = frame.height - bottom;
        if footer > 0 {
            let tail = self.strips.back().expect("footer retained");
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

    fn restore_corner(&mut self, mut viewport: IntRect, prepend: u32) {
        let top = viewport.y as u32;
        let split = self.strips[0].height == top;
        let index = &mut self.cache.index;
        let base = index.starts[usize::from(split)];
        let first = &mut self.strips[usize::from(split)];
        let stride = first.width as usize * 4;
        let mut next = live_frame(&self.last, self.cache.shared.as_ref());
        if split {
            next.pixels = &next.pixels[top as usize * stride..];
            next.height -= top;
            viewport.y = 0;
        }
        let Some(patch) = ScrollMatcher::cleared_top_corner(first.view(), next, viewport, prepend)
        else {
            return;
        };
        let offset = prepend as usize * stride;
        for y in patch.y..patch.bottom() {
            let offset_y = y as usize * stride;
            let row = &mut first.pixels_rgba[offset_y..offset_y + stride];
            let old = index.key(row, PixelFormat::Rgba);
            let x = patch.x as usize * 4..patch.right() as usize * 4;
            let start = offset_y + offset;
            row[x.clone()].copy_from_slice(&next.pixels[start + x.start..start + x.end]);
            index.replace_key(base + y, old, index.key(row, PixelFormat::Rgba));
        }
    }

    fn replace_head(
        &mut self,
        top: u32,
        frame: FrameView<'_>,
        prepend: u32,
        inset: Option<IntRect>,
    ) {
        // Keep chrome separate after its first replacement. Draining the
        // header on each upward tick used to move the entire previous strip.
        let start = self.cache.index.starts[0] - prepend as i32;
        let stride = frame.width as usize * 4;
        let header = (top > 0).then(|| {
            let view = FrameView {
                height: top,
                ..frame
            };
            if self.strips[0].height == top {
                self.cache.index.starts.pop_front();
                let mut header = self.strips.pop_front().expect("separate header");
                header.read(view, 0);
                header
            } else {
                let first = &mut self.strips[0];
                first.height -= top;
                first.pixels_rgba.drain(..top as usize * stride);
                self.cache.index.starts[0] += top as i32;
                ScrollStrip::copy(view, 0)
            }
        });
        if prepend > 0 {
            let mut strip = ScrollStrip::copy(
                FrameView {
                    height: top + prepend,
                    ..frame
                },
                top,
            );
            if let (Some(r), Some(side)) = (inset, &self.side_row) {
                let left = r.x as usize * 4;
                let right = r.right() as usize * 4;
                for row in strip.pixels_rgba.chunks_exact_mut(stride) {
                    row[..left].copy_from_slice(&side[..left]);
                    row[right..].copy_from_slice(&side[right..]);
                }
            }
            let base = start + top as i32;
            self.cache
                .index
                .insert(strip.view(), 0..prepend, base, true);
            self.cache.index.starts.push_front(base);
            self.strips.push_front(strip);
        }
        if let Some(header) = header {
            self.cache.index.starts.push_front(start);
            self.strips.push_front(header);
        }
        self.keep_strips_contiguous();
        self.content_revision += 1;
        self.head_revision = self.content_revision;
    }

    fn truncate_tail(&mut self, mut remove: u32, mut footer: u32) {
        while remove > 0 {
            let strip = self
                .strips
                .back_mut()
                .expect("seam inside retained viewport");
            let skip = footer.min(strip.height);
            footer -= skip;
            let base = *self.cache.index.starts.back().expect("retained strip");
            self.cache.index.remove(
                strip.view(),
                strip.height.saturating_sub(remove)..strip.height - skip,
                base,
            );
            if strip.height <= remove {
                self.cache.index.starts.pop_back();
                remove -= strip.height;
                self.strips.pop_back();
            } else {
                strip.height -= remove;
                strip
                    .pixels_rgba
                    .truncate(strip.width as usize * strip.height as usize * 4);
                strip.pixels_rgba.shrink_to_fit();
                remove = 0;
            }
        }
    }

    fn replace_tail(
        &mut self,
        remove: u32,
        frame: FrameView<'_>,
        source: u32,
        inset: Option<IntRect>,
    ) {
        let bottom = inset
            .or(self.viewport)
            .map_or(frame.height, |r| r.bottom() as u32);
        let footer = frame.height - bottom;
        let mut strip = ScrollStrip::copy(
            FrameView {
                height: bottom,
                ..frame
            },
            source,
        );
        if let (Some(r), Some(side)) = (inset, &self.side_row) {
            let stride = frame.width as usize * 4;
            let left = r.x as usize * 4;
            let right = r.right() as usize * 4;
            // Replacing a floating control in the overlap must not erase the
            // original sidebar. Extend its background only on genuinely new rows.
            let footer = (frame.height - bottom) as usize;
            let overlap = tail_rows(self.strips.iter(), stride, remove as usize).skip(footer);
            let sides = std::iter::repeat_n(
                side.as_slice(),
                (strip.height + footer as u32 - remove) as usize,
            )
            .chain(overlap);
            for (row, rail) in strip.pixels_rgba.chunks_exact_mut(stride).rev().zip(sides) {
                row[..left].copy_from_slice(&rail[..left]);
                row[right..].copy_from_slice(&rail[right..]);
            }
        }
        let start = self.cache.index.starts[0] + (self.height - remove) as i32;
        let mut chrome = None;
        if footer > 0 && self.strips.back().is_some_and(|s| s.height == footer) {
            chrome = self.strips.pop_back();
            self.cache.index.starts.pop_back();
            self.truncate_tail(remove - footer, 0);
        } else {
            self.truncate_tail(remove, footer);
        }
        let end = start + strip.height as i32;
        if strip.height > 0 {
            self.cache
                .index
                .insert(strip.view(), 0..strip.height, start, false);
            self.cache.index.starts.push_back(start);
            self.strips.push_back(strip);
        }
        if footer > 0 {
            self.cache.index.starts.push_back(end);
            self.strips.push_back(if let Some(mut chrome) = chrome {
                chrome.read(frame, bottom);
                chrome
            } else {
                ScrollStrip::copy(frame, bottom)
            });
        }
        self.keep_strips_contiguous();
        self.content_revision += 1;
    }
    pub fn width(&self) -> u32 {
        self.last.width
    }
    pub fn total_height(&self) -> u32 {
        self.height
    }
    /// Current frame origin relative to the committed top.
    pub fn position(&self) -> u32 {
        self.position as u32
    }
    /// Last change that invalidated the stitched prefix, including header refreshes.
    pub fn head_revision(&self) -> u64 {
        self.head_revision
    }
    /// Rollbacks and sticky bar refreshes leave the last growth direction intact.
    pub fn last_growth_at_head(&self) -> bool {
        self.last_growth_at_head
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
    // Preview and export borrow a single slice. On wrap, leave half a
    // document of slack at each end so subsequent pushes are amortized
    // O(1) even when direction changes. Pixel allocations never move.
    fn keep_strips_contiguous(&mut self) {
        if self.strips.as_slices().1.is_empty() {
            return;
        }
        let n = self.strips.len();
        let mut centered = VecDeque::with_capacity(2 * n);
        centered.resize_with(n / 2, || ScrollStrip {
            width: 0,
            height: 0,
            pixels_rgba: Vec::new(),
        });
        centered.append(&mut self.strips);
        centered.drain(..n / 2);
        self.strips = centered;
    }

    pub fn strips(&self) -> &[ScrollStrip] {
        let (strips, rest) = self.strips.as_slices();
        debug_assert!(rest.is_empty());
        strips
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

// Newest row first. Reading a seam must never traverse the committed prefix.
fn tail_rows<'a>(
    strips: impl DoubleEndedIterator<Item = &'a ScrollStrip>,
    stride: usize,
    remove: usize,
) -> impl Iterator<Item = &'a [u8]> {
    strips
        .rev()
        .flat_map(move |s| s.pixels_rgba.chunks_exact(stride).rev())
        .take(remove)
}

#[test]
fn sidebar_tail_reads_only_the_strips_intersecting_the_seam() {
    let strip = |ys: &[u8]| ScrollStrip {
        pixels_rgba: ys.iter().flat_map(|&y| [y, 0, 0, 255]).collect(),
        width: 1,
        height: ys.len() as u32,
    };
    let prefix = strip(&[0]);
    let tail = [strip(&[1, 2, 3]), strip(&[4, 5])];
    for prefix_len in [0, 4096] {
        let mut visited = 0;
        let strips = std::iter::repeat_n(&prefix, prefix_len)
            .chain(&tail)
            .inspect(|_| visited += 1);
        // Row 5 is the footer. The previous two side pixels cross strips.
        let sides: Vec<_> = tail_rows(strips, 4, 3).skip(1).map(|row| row[0]).collect();
        assert_eq!(sides, [4, 3]);
        assert_eq!(visited, 2);
    }
}

#[cfg(test)]
#[path = "scroll_chat_tests.rs"]
mod chat_tests;

#[test]
fn widened_prepend_repairs_corner_postings_before_cross_page_recovery() {
    let pixels: Vec<_> = (0..784)
        .flat_map(|y| {
            (0..320).flat_map(move |x| {
                if x >= 160 && y >= 576 {
                    return [255; 4];
                }
                let n = (y * 7919) ^ (x * 173);
                [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
            })
        })
        .collect();
    let frame = |y: usize| FrameView::rgba(320, 144, &pixels[y * 1280..]);
    let mut session = ScrollSession::new(frame(640), 1000, false).unwrap();
    session.append_frame(frame(576)).unwrap();
    assert_eq!(
        session.active_viewport(),
        Some(IntRect::new(0, 0, 160, 144))
    );
    let mut badge = frame(512).pixels[..144 * 1280].to_vec();
    for row in &mut badge.as_chunks_mut::<1280>().0[..8] {
        row[..48 * 4].fill(255);
    }
    session
        .append_frame(FrameView::rgba(320, 144, &badge))
        .unwrap();
    assert_eq!(
        session.active_viewport(),
        Some(IntRect::new(0, 0, 320, 144))
    );
    let old = session.cache.index.key(&badge[..1280], PixelFormat::Rgba);
    assert!(session.cache.index.locations[&old].contains(&-128));
    for y in (0..512).step_by(64).rev() {
        assert_ne!(
            session.append_frame(frame(y)).unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
    }
    let index = &session.cache.index;
    assert!(!index.locations.contains_key(&old));
    assert!(index.locations.values().all(|rows| rows.iter().is_sorted()));
    for y in 0..8 {
        let key = index.key(frame(512).row(y), PixelFormat::Rgba);
        assert!(index.locations[&key].contains(&(y as i32 - 128)));
    }
    assert_ne!(
        session.append_frame(frame(512)).unwrap(),
        ScrollMatchOutcome::NoOverlap
    );
    assert_eq!(session.position(), 512);
    assert!(
        session
            .strips()
            .iter()
            .flat_map(|s| &s.pixels_rgba)
            .eq(&pixels)
    );
}

#[test]
fn twenty_thousand_pixels_of_small_steps_move_only_linear_strip_metadata() {
    // Exercise the storage path separately from matching. Count moves of
    // the initial strip, weighting each relocation by the current length.
    for step in [1, 4] {
        for prepend in [true, false] {
            let pixels = [42; 8 * 16 * 4];
            let frame = FrameView::rgba(8, 16, &pixels);
            let viewport = IntRect::new(0, 4, 8, 12);
            let mut session = ScrollSession::new(frame, MAX_SCROLL_HEIGHT, false).unwrap();
            session.cache.index.initialize(frame, viewport);
            let mut moved = 0;
            let mut relocations = 0;
            let start = std::time::Instant::now();
            for _ in 0..20_000 / step {
                let original = |s: &ScrollSession| {
                    let i = if prepend { s.strips.len() - 1 } else { 0 };
                    std::ptr::from_ref(&s.strips[i])
                };
                let before = original(&session);
                if prepend {
                    session.replace_head(4, frame, step, None);
                } else {
                    session.replace_tail(0, frame, 16 - step, Some(viewport));
                }
                if original(&session) != before {
                    moved += session.strips.len();
                    relocations += 1;
                }
                session.height += step;
            }
            eprintln!(
                "prepend={prepend} step={step} {:?}, {relocations} relocations",
                start.elapsed()
            );
            let starts = &session.cache.index.starts;
            assert!(moved < 5 * starts.len(), "{moved} elements moved");
            assert_eq!(session.strips().len(), starts.len());
            assert_eq!(session.total_height(), 20_016);
            assert!(starts.iter().is_sorted());
            let middle = starts[0] + 10_000;
            let i = starts.partition_point(|&y| y <= middle) - 1;
            assert!(middle < starts[i] + session.strips()[i].height as i32);
            assert_eq!(
                session.cache.index.locations.values().next().unwrap().len(),
                20_012
            );
        }
    }
}
