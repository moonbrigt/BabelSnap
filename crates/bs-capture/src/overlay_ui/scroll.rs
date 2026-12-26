use super::{paint::*, palette::*, *};
use bs_core::ScrollSession;
use tiny_skia::{PixmapPaint, Transform};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollButton {
    Toggle,
    Edit,
    Save,
    Cancel,
    Done,
}

const BUTTONS: [ScrollButton; 5] = [
    ScrollButton::Toggle,
    ScrollButton::Edit,
    ScrollButton::Save,
    ScrollButton::Cancel,
    ScrollButton::Done,
];

pub struct ScrollBar {
    pub bounds: IntRect,
    card: IntRect,
    buttons: [IntRect; 5],
    auto_available: bool,
    scale: f32,
}

impl ScrollBar {
    pub fn new(region: IntRect, screen: IntRect, scale: f32) -> Self {
        let d = |n| px(n, scale);
        let gap = d(8.);
        let w = d(350.).min(screen.width.max(1));
        let h = d(46.).min(screen.height.max(1));
        let x = fit(region.right() - w, w, screen.x, screen.right());
        let below = region.bottom() + gap;
        let above = region.y - gap - h;
        let y = fit(region.bottom() - h - gap, h, screen.y, screen.bottom());
        let face = [
            IntRect::new(x, below, w, h),
            IntRect::new(x, above, w, h),
            IntRect::new(region.x - gap - w, y, w, h),
            IntRect::new(region.right() + gap, y, w, h),
        ]
        .into_iter()
        .find(|&r| fits(r, screen) && r.intersect(region).is_none())
        .unwrap_or(IntRect::new(x, y, w, h));
        // Clip the shadow to the work area and leave the capture region clean.
        let spread = d(16.);
        let mut left = (face.x - spread).max(screen.x);
        let mut top = (face.y - d(12.)).max(screen.y);
        let mut right = (face.right() + spread).min(screen.right());
        let mut bottom = (face.bottom() + d(20.)).min(screen.bottom());
        if face.y >= region.bottom() {
            top = top.max(region.bottom() + 1).min(face.y);
        } else if face.bottom() <= region.y {
            bottom = bottom.min(region.y - 1).max(face.bottom());
        } else if face.x >= region.right() {
            left = left.max(region.right() + 1).min(face.x);
        } else if face.right() <= region.x {
            right = right.min(region.x - 1).max(face.right());
        }
        let bounds = IntRect::new(left, top, right - left, bottom - top);
        let card = IntRect::new(face.x - left, face.y - top, w, h);
        let mut left = card.x + d(6.);
        let cells = (card.width - 2 * d(6.) - 4 * d(4.)).max(5);
        let mut used = 0;
        let buttons = [86, 51, 51, 51, 51].map(|weight| {
            let width = (cells * (used + weight) / 290 - cells * used / 290).max(1);
            used += weight;
            let area = IntRect::new(left, card.y + d(6.), width, card.height - d(12.));
            left += width + d(4.);
            area
        });
        Self {
            bounds,
            card,
            buttons,
            auto_available: true,
            scale,
        }
    }

    /// Screen coordinates of the controls exclude the non-interactive shadow.
    pub fn contains_card(&self, screen_point: IntPoint) -> bool {
        self.card.contains(IntPoint::new(
            screen_point.x - self.bounds.x,
            screen_point.y - self.bounds.y,
        ))
    }

    pub fn hit(&self, p: IntPoint) -> Option<ScrollButton> {
        self.buttons
            .iter()
            .position(|r| r.contains(p))
            .map(|i| BUTTONS[i])
            .filter(|button| *button != ScrollButton::Toggle || self.auto_available)
    }

    pub fn set_auto_available(&mut self, enabled: bool) -> bool {
        std::mem::replace(&mut self.auto_available, enabled) != enabled
    }

    pub fn render(
        &self,
        painter: &mut OverlayPainter,
        automatic: bool,
        hover: Option<ScrollButton>,
    ) -> Option<Pixmap> {
        self.render_localized(painter, automatic, hover, false)
    }

    pub fn render_localized(
        &self,
        painter: &mut OverlayPainter,
        automatic: bool,
        hover: Option<ScrollButton>,
        english: bool,
    ) -> Option<Pixmap> {
        let mut pm = Pixmap::new(self.bounds.width as _, self.bounds.height as _)?;
        let s = self.scale;
        card(&mut pm.as_mut(), self.card, s, 6.);
        let labels = if english {
            [
                if automatic { "Pause" } else { "Auto-scroll" },
                "Edit",
                "Save",
                "Cancel",
                "Done",
            ]
        } else {
            [
                if automatic {
                    "暂停滚动"
                } else {
                    "自动滚动"
                },
                "编辑",
                "保存",
                "取消",
                "完成",
            ]
        };
        for ((button, r), label) in BUTTONS.into_iter().zip(self.buttons).zip(labels) {
            let locked = button == ScrollButton::Toggle && !self.auto_available;
            let hovered = hover == Some(button) && !locked;
            let (color, fill) = match button {
                ScrollButton::Done => (CONFIRM_GREEN, CONFIRM_FILL),
                ScrollButton::Cancel => (CANCEL_RED, CANCEL_FILL),
                _ if locked => (MUTED, SHELL),
                _ if hovered => (INK, HOVER),
                _ => (TOOL_INK, HOVER),
            };
            if hovered || locked {
                box_fill(&mut pm.as_mut(), r, 6. * s, fill);
            }
            painter.icon_label(
                &mut pm.as_mut(),
                r,
                label,
                icons::scroll_path(button, automatic),
                s,
                color,
            );
        }
        Some(pm)
    }
}

fn fits(r: IntRect, screen: IntRect) -> bool {
    r.intersect(screen) == Some(r)
}

fn free(r: IntRect, screen: IntRect, obstacles: &[IntRect]) -> bool {
    fits(r, screen) && obstacles.iter().all(|&b| r.intersect(b).is_none())
}

pub fn scroll_hint(
    painter: &mut OverlayPainter,
    region: IntRect,
    screen: IntRect,
    bar: IntRect,
    scale: f32,
    message: &str,
) -> Option<(IntRect, Pixmap)> {
    let gap = px(8., scale);
    let padding = px(14., scale);
    let font = (14. * scale).min(
        14. * scale * (screen.width - 2 * padding).max(1) as f32
            / painter.width(message, 14. * scale).max(1) as f32,
    );
    let w = (painter.width(message, font) + 2 * padding).min(screen.width);
    let h = px(34., scale).min(screen.height);
    let x = fit(
        region.x + (region.width - w) / 2,
        w,
        screen.x,
        screen.right(),
    );
    let y = fit(region.y, h, screen.y, screen.bottom());
    let r = [
        IntRect::new(x, region.y - h - gap, w, h),
        IntRect::new(x, region.bottom() + gap, w, h),
        IntRect::new(x, bar.bottom() + gap, w, h),
        IntRect::new(x, bar.y - h - gap, w, h),
        IntRect::new(region.x - gap - w, y, w, h),
        IntRect::new(region.right() + gap, y, w, h),
    ]
    .into_iter()
    .find(|&r| free(r, screen, &[region, bar]))
    .or_else(|| {
        let inside = IntRect::new(x, fit(region.y + gap, h, screen.y, screen.bottom()), w, h);
        [
            inside,
            IntRect::new(x, screen.y, w, h),
            IntRect::new(x, screen.bottom() - h, w, h),
        ]
        .into_iter()
        .find(|&r| free(r, screen, &[bar]))
    })?;
    let mut pm = Pixmap::new(w as _, h as _)?;
    let area = IntRect::new(0, 0, w, h);
    box_fill(&mut pm.as_mut(), area, 0., INK);
    painter.text(&mut pm.as_mut(), area, message, font, PAPER);
    Some((r, pm))
}

/// Build a bounded thumbnail directly from the stitched strips. Sampling work
/// and allocations stay bounded as the source grows.
pub fn scroll_preview(
    painter: &mut OverlayPainter,
    session: &ScrollSession,
    region: IntRect,
    screen: IntRect,
    bar: IntRect,
    hint: Option<IntRect>,
    scale: f32,
) -> Option<(IntRect, Pixmap)> {
    ScrollPreviewCache::new(region, screen, bar, scale).render(painter, session, hint, false)
}

/// One cache per live session. Retain only a bounded thumbnail and reuse the
/// verified prefix when the tail advances. Source strips stay at full resolution.
pub struct ScrollPreviewCache {
    region: IntRect,
    screen: IntRect,
    bar: IntRect,
    scale: f32,
    previous: Option<Thumbnail>,
}

struct Thumbnail {
    source_height: usize,
    head_revision: u64,
    first: usize,
    image: Pixmap,
}

fn preview_prefix(clipped: bool, head: bool, english: bool) -> &'static str {
    match (clipped, head, english) {
        (false, _, _) => "",
        (true, true, true) => "Top · ",
        (true, true, false) => "首段 · ",
        (true, false, true) => "End · ",
        (true, false, false) => "末段 · ",
    }
}

impl ScrollPreviewCache {
    pub fn new(region: IntRect, screen: IntRect, bar: IntRect, scale: f32) -> Self {
        Self {
            region,
            screen,
            bar,
            scale,
            previous: None,
        }
    }

    fn scaled_height(&self, session: &ScrollSession, width: usize) -> usize {
        (session.total_height() as usize * width).div_ceil(session.width() as usize)
    }

    pub fn render(
        &mut self,
        painter: &mut OverlayPainter,
        session: &ScrollSession,
        hint: Option<IntRect>,
        english: bool,
    ) -> Option<(IntRect, Pixmap)> {
        let (region, screen, bar, scale) = (self.region, self.screen, self.bar, self.scale);
        let d = |n| px(n, scale);
        let gap = d(8.);
        let footer = d(23.);
        let pad = d(7.);
        let h_limit = d(480.).min((screen.height as f32 * 0.72) as i32);
        let w_limit = d(160.).min(screen.width);
        let max_card = |painter: &mut OverlayPainter, w: i32, h: i32| {
            let (width, height) = (session.width() as f64, session.total_height() as f64);
            let max_w = w.min(w_limit) - 2 * pad;
            let max_h = h.min(h_limit) - footer - 2 * pad;
            if max_w < 1 || max_h < 1 {
                return None;
            }
            let zoom = (f64::from(max_w) / width)
                .min(f64::from(max_h) / height)
                .min(1.);
            // Keep the newest lines legible once a full overview would collapse
            // to a narrow sliver. Always label the true, uncropped dimensions.
            let min_width = max_w.min(d(84.)).min(width as i32).max(1);
            let iw = ((width * zoom).floor() as i32).clamp(min_width, max_w);
            let rows = self.scaled_height(session, iw as usize);
            let ih = rows.min(max_h as usize) as i32;
            let prefix = preview_prefix(rows > ih as usize, session.last_growth_at_head(), english);
            let label = format!("{prefix}{} × {}", session.width(), session.total_height());
            let label_width = painter.width(&label, 11. * scale) + d(8.);
            // Prefer another side over a leftover sliver that would force
            // the dimensions and the edge indicator below readable size.
            if max_w < label_width.min(w_limit - 2 * pad) {
                return None;
            }
            let fw = (iw.max(label_width).min(max_w)) + 2 * pad;
            Some((fw, ih + footer + 2 * pad, iw, ih, label))
        };
        let mut obstacles = vec![region, bar];
        obstacles.extend(hint);
        let left = region.x - gap - screen.x;
        let right = screen.right() - region.right() - gap;
        let mut room = Vec::new();
        for (width, right_edge) in [(left, Some(region.x - gap)), (right, None)] {
            if width >= 60 {
                room.push((
                    IntRect::new(
                        right_edge.map_or(region.right() + gap, |x| x - width),
                        screen.y,
                        width,
                        screen.height,
                    ),
                    right_edge,
                    true,
                ));
            }
        }
        // Try the full space below and the space alongside any lower controls.
        let below = region.bottom() + gap;
        room.push((
            IntRect::new(screen.x, below, screen.width, screen.bottom() - below),
            None,
            false,
        ));
        for &item in &obstacles[1..] {
            room.extend([
                (
                    IntRect::new(screen.x, below, item.x - screen.x, screen.bottom() - below),
                    None,
                    false,
                ),
                (
                    IntRect::new(
                        item.right(),
                        below,
                        screen.right() - item.right(),
                        screen.bottom() - below,
                    ),
                    None,
                    false,
                ),
                (
                    IntRect::new(
                        screen.x,
                        item.bottom().max(below),
                        screen.width,
                        screen.bottom() - item.bottom().max(below),
                    ),
                    None,
                    false,
                ),
            ]);
        }
        let outside = room.into_iter().find_map(|(available, edge, side)| {
            let (w, h, iw, ih, label) = max_card(painter, available.width, available.height)?;
            let x = if side {
                edge.map_or(available.x, |x| x - w)
            } else {
                fit(
                    region.x + (region.width - w) / 2,
                    w,
                    available.x,
                    available.right(),
                )
            };
            let y = if side {
                fit(region.bottom() - h, h, available.y, available.bottom())
            } else {
                available.y
            };
            let other_positions = obstacles[1..]
                .iter()
                .flat_map(|obstacle| [obstacle.y - h, obstacle.bottom()])
                .filter(|_| side);
            let bounds = std::iter::once(y)
                .chain(other_positions)
                .map(|y| IntRect::new(x, y, w, h))
                .filter(|&r| free(r, screen, &obstacles))
                .min_by_key(|r| y.abs_diff(r.y))?;
            Some((bounds, iw, ih, label))
        });
        let (bounds, iw, ih, label) = outside.or_else(|| {
            // A bar above the selection or a hint below it must not consume the
            // entire thumbnail column. Only subtract controls crossing that column.
            for x in [screen.x + gap, screen.right() - w_limit - gap] {
                let mut top = screen.y + gap;
                let mut controls = obstacles[1..].to_vec();
                controls.sort_by_key(|r| r.y);
                for obstacle in controls
                    .into_iter()
                    .filter(|r| r.x < x + w_limit && r.right() > x)
                    .chain(std::iter::once(IntRect::new(
                        x,
                        screen.bottom(),
                        w_limit,
                        0,
                    )))
                {
                    let bottom = obstacle.y - gap;
                    if let Some((w, h, iw, ih, label)) = max_card(painter, w_limit, bottom - top) {
                        let bounds =
                            IntRect::new(x, fit(region.bottom() - h, h, top, bottom), w, h);
                        if free(bounds, screen, &obstacles[1..]) {
                            return Some((bounds, iw, ih, label));
                        }
                    }
                    top = top.max(obstacle.bottom() + gap);
                }
            }
            None
        })?;

        let mut pm = Pixmap::new(bounds.width as _, bounds.height as _)?;
        let card = IntRect::new(0, 0, bounds.width, bounds.height);
        white_card(&mut pm.as_mut(), card, scale, 10.);
        let thumb = self.thumbnail(session, iw as u32, ih as u32)?;
        pm.draw_pixmap(
            (bounds.width - iw) / 2,
            card.y + pad,
            thumb.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        let label_area = IntRect::new(card.x, card.bottom() - footer, card.width, footer - d(3.));
        let font = (11. * scale).min(
            11. * scale * (card.width - 2 * pad) as f32
                / painter.width(&label, 11. * scale).max(1) as f32,
        );
        painter.text(&mut pm.as_mut(), label_area, &label, font, MUTED);
        Some((bounds, pm))
    }

    fn thumbnail(&mut self, session: &ScrollSession, width: u32, height: u32) -> Option<&Pixmap> {
        let mut image = Pixmap::new(width, height)?;
        let source_width = session.width() as usize;
        let source_height = session.total_height() as usize;
        let (width, height) = (width as usize, height as usize);
        let first = if session.last_growth_at_head() {
            0
        } else {
            self.scaled_height(session, width).saturating_sub(height)
        };
        let stride = width * 4;
        let mut reuse = 0;
        if let Some(old) = &self.previous
            && old.head_revision == session.head_revision()
            && old.image.width() as usize == width
            && source_height >= old.source_height
            && first >= old.first
        {
            // Seam correction and a changing footer can replace any pixel of
            // the last viewport. Only rows above that viewport are immutable.
            let frozen = old
                .source_height
                .saturating_sub(self.region.height as usize);
            let offset = first - old.first;
            reuse = (frozen * width / source_width)
                .saturating_sub(first)
                .min((old.image.height() as usize).saturating_sub(offset))
                .min(height);
            if reuse > 0 {
                image.data_mut()[..reuse * stride]
                    .copy_from_slice(&old.image.data()[offset * stride..(offset + reuse) * stride]);
            }
        }
        let taps = source_width.div_ceil(width).clamp(1, 4);
        let sample = |index: usize| ((2 * index + 1) * source_width) / (2 * width * taps);
        let columns: Vec<_> = (0..width * taps).map(|i| sample(i) * 4).collect();
        // For a clipped head preview, start the reverse walk at the last
        // visible strip instead of traversing the entire off-screen tail.
        let mut visible = session.strips();
        let mut end = source_height;
        if session.last_growth_at_head() {
            let last_row = sample(height * taps - 1).min(source_height - 1);
            end = 0;
            for (i, strip) in visible.iter().enumerate() {
                end += strip.height as usize;
                if end > last_row {
                    visible = &visible[..=i];
                    break;
                }
            }
        }
        let mut strips = visible.iter().rev();
        let mut part = strips.next()?;
        let mut top = end - part.height as usize;
        let mut sums = vec![[0u32; 3]; width];
        for (y, dest) in image
            .data_mut()
            .chunks_exact_mut(stride)
            .enumerate()
            .skip(reuse)
            .rev()
        {
            sums.fill([0; 3]);
            for sy in (0..taps).rev() {
                let row = sample((first + y) * taps + sy).min(source_height - 1);
                while row < top {
                    part = strips.next()?;
                    top -= part.height as usize;
                }
                let start = (row - top) * source_width * 4;
                for (rgb, cols) in sums.iter_mut().zip(columns.chunks_exact(taps)) {
                    for &col in cols {
                        let pixel = &part.pixels_rgba[start + col..];
                        for channel in 0..3 {
                            rgb[channel] += u32::from(pixel[channel]);
                        }
                    }
                }
            }
            for (pixel, rgb) in dest.as_chunks_mut::<4>().0.iter_mut().zip(&sums) {
                let samples = (taps * taps) as u32;
                *pixel = [
                    ((rgb[0] + samples / 2) / samples) as u8,
                    ((rgb[1] + samples / 2) / samples) as u8,
                    ((rgb[2] + samples / 2) / samples) as u8,
                    255,
                ];
            }
        }
        self.previous = Some(Thumbnail {
            source_height,
            head_revision: session.head_revision(),
            first,
            image,
        });
        Some(&self.previous.as_ref()?.image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::FrameView;

    #[test]
    fn disconnected_session_disables_automatic_wheels_but_keeps_save_and_done() {
        let mut bar = ScrollBar::new(
            IntRect::new(30, 40, 640, 320),
            IntRect::new(0, 0, 1000, 700),
            1.,
        );
        let centers = bar
            .buttons
            .map(|r| IntPoint::new(r.x + r.width / 2, r.y + r.height / 2));
        assert!(bar.set_auto_available(false));
        assert_eq!(bar.hit(centers[0]), None);
        for i in 1..BUTTONS.len() {
            assert_eq!(bar.hit(centers[i]), Some(BUTTONS[i]));
        }
        assert!(bar.set_auto_available(true));
        assert_eq!(bar.hit(centers[0]), Some(ScrollButton::Toggle));
    }

    #[test]
    fn upward_preview_replaces_cached_rows_and_tracks_the_last_extended_edge() {
        let region = IntRect::new(300, 180, 96, 80);
        let screen = IntRect::new(0, 0, 800, 350);
        let build = || ScrollPreviewCache::new(region, screen, IntRect::default(), 1.);
        let mut cache = build();
        let mut painter = OverlayPainter::default();
        let pixels: Vec<_> = (0..640u32)
            .flat_map(|y| {
                (0..96u32).flat_map(move |x| {
                    let n = y.wrapping_mul(0x9e37_79b9) ^ x.wrapping_mul(0x85eb_ca6b);
                    [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
                })
            })
            .collect();
        let frame = |y: usize| FrameView::rgba(96, 80, &pixels[y * 384..]);
        let mut session = ScrollSession::new(frame(300), 640, false).unwrap();
        let mut earliest = 300;
        assert_eq!(preview_prefix(false, true, false), "");
        for y in [
            250, 200, 150, 100, 50, 0, 50, 100, 150, 200, 250, 300, 350, 400,
        ] {
            session.append_frame(frame(y)).unwrap();
            let head = y <= 300;
            assert_eq!(session.last_growth_at_head(), head);
            earliest = earliest.min(y);
            let start = if head { earliest } else { y - 20 };
            let image = cache.thumbnail(&session, 96, 100).unwrap();
            assert!(
                image.data() == &pixels[start * 384..(start + 100) * 384],
                "offset {y}"
            );
            if session.total_height() >= 300 {
                for (english, prefix) in [
                    (false, if head { "首段 · " } else { "末段 · " }),
                    (true, if head { "Top · " } else { "End · " }),
                ] {
                    assert_eq!(
                        preview_prefix(true, session.last_growth_at_head(), english),
                        prefix
                    );
                    let live = cache.render(&mut painter, &session, None, english).unwrap();
                    let cold = build()
                        .render(&mut painter, &session, None, english)
                        .unwrap();
                    assert_eq!(live.0, cold.0);
                    assert!(live.1.data() == cold.1.data());
                    assert_eq!(cache.previous.as_ref().unwrap().first == 0, head);
                }
            }
        }
    }

    #[test]
    fn advancing_tail_reuses_only_immutable_pixels_and_matches_a_cold_redraw() {
        let region = IntRect::new(300, 180, 216, 120);
        let build = || ScrollPreviewCache::new(region, region, region, 1.);
        let mut cache = build();
        let pixels: Vec<_> = (0..980u32)
            .flat_map(|y| {
                (0..216u32).flat_map(move |x| {
                    let v = y.wrapping_mul(0x9e37_79b9) ^ x.wrapping_mul(0x85eb_ca6b);
                    [v as u8, (v >> 12) as u8, (v >> 20) as u8, 255]
                })
            })
            .collect();
        let view = |top: usize| FrameView::rgba(216, 120, &pixels[top * 216 * 4..]);
        let mut session = ScrollSession::new(view(0), 980, false).unwrap();
        for y in (63..850).step_by(63) {
            session.append_frame(view(y)).unwrap();
            assert_eq!(session.total_height() as usize, y + 120);
            let h = cache.scaled_height(&session, 88).min(200) as u32;
            let live = cache.thumbnail(&session, 88, h).unwrap();
            let mut cold = build();
            let expected = cold.thumbnail(&session, 88, h).unwrap();
            assert!(live.data() == expected.data(), "thumbnail at offset {y}");
        }
    }

    #[test]
    fn all_five_buttons_fit_and_hit_at_high_dpi_on_secondary_screen() {
        let screen = IntRect::new(-1920, -180, 1920, 1080);
        let selection = IntRect::new(-1660, 50, 900, 590);
        let bar = ScrollBar::new(selection, screen, 1.5);
        assert!(free(bar.bounds, screen, &[selection]));
        assert_eq!(bar.bounds.y + bar.card.y, selection.bottom() + 12);
        assert_eq!(bar.bounds.x + bar.card.right(), selection.right());
        for (button, area) in BUTTONS.into_iter().zip(bar.buttons) {
            assert_eq!(area.intersect(bar.card), Some(area));
            assert_eq!(
                bar.hit(IntPoint::new(
                    area.x + area.width / 2,
                    area.y + area.height / 2
                )),
                Some(button)
            );
        }
        assert_eq!(bar.hit(IntPoint::new(0, 0)), None);
        let bottom = IntRect::new(-1660, 650, 900, 245);
        let above = ScrollBar::new(bottom, screen, 1.5);
        assert!(free(above.bounds, screen, &[bottom]));
        assert!(above.bounds.bottom() < bottom.y);
    }

    #[test]
    fn full_screen_selection_keeps_controls_in_the_work_area() {
        let selection = IntRect::new(-1920, 0, 1920, 1080);
        let work = IntRect::new(-1920, 0, 1920, 1024);
        let bar = ScrollBar::new(selection, work, 1.5);
        assert_eq!(bar.bounds.intersect(work), Some(bar.bounds));
        assert_eq!(bar.bounds.bottom(), work.bottom());
        let face_left = bar.bounds.x + bar.card.x;
        let middle_y = bar.bounds.y + bar.card.y + bar.card.height / 2;
        let shadow_point = IntPoint::new(face_left - 8, middle_y);
        assert!(bar.bounds.contains(shadow_point) && selection.contains(shadow_point));
        assert!(!bar.contains_card(shadow_point));
        assert!(bar.contains_card(IntPoint::new(face_left + 8, middle_y)));
        assert_eq!(bar.bounds.intersect(selection), Some(bar.bounds));
        assert!(
            bar.buttons
                .iter()
                .all(|button| button.intersect(bar.card) == Some(*button))
        );
        let mut painter = OverlayPainter::default();
        let hint = scroll_hint(
            &mut painter,
            selection,
            work,
            bar.bounds,
            1.5,
            "滚动鼠标截取长图",
        )
        .unwrap()
        .0;
        let rgba = [220, 230, 240, 255].repeat(600 * 480);
        let session = ScrollSession::new(FrameView::rgba(600, 480, &rgba), 900, false).unwrap();
        let preview = scroll_preview(
            &mut painter,
            &session,
            selection,
            work,
            bar.bounds,
            Some(hint),
            1.5,
        )
        .unwrap()
        .0;
        assert!(free(preview, work, &[bar.bounds, hint]));
    }

    #[test]
    fn preview_uses_left_then_right_then_clear_space_below() {
        let frame = [50, 90, 110, 255].repeat(820 * 480);
        let session = ScrollSession::new(FrameView::rgba(820, 480, &frame), 900, false).unwrap();
        let screen = IntRect::new(0, 0, 1120, 830);
        let mut painter = OverlayPainter::default();
        let layout = |painter: &mut OverlayPainter, selected| {
            let bar = ScrollBar::new(selected, screen, 1.);
            let hint = scroll_hint(
                painter,
                selected,
                screen,
                bar.bounds,
                1.,
                "滚动鼠标截取长图",
            )
            .unwrap()
            .0;
            let preview = scroll_preview(
                painter,
                &session,
                selected,
                screen,
                bar.bounds,
                Some(hint),
                1.,
            )
            .unwrap()
            .0;
            assert!(free(preview, screen, &[selected, bar.bounds, hint]));
            assert!(preview.width <= 160 && preview.height <= 480);
            preview
        };
        let left = IntRect::new(180, 210, 810, 450);
        let preview = layout(&mut painter, left);
        assert!(preview.right() <= left.x);
        assert_eq!(preview.bottom(), left.bottom());
        let right = IntRect::new(30, 210, 810, 450);
        assert!(layout(&mut painter, right).x >= right.right());
        let narrow = IntRect::new(68, 210, 810, 450);
        assert!(layout(&mut painter, narrow).x >= narrow.right());
        let full = IntRect::new(24, 145, 1072, 430);
        assert!(layout(&mut painter, full).y > full.bottom());
    }
}
