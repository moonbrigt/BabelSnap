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
    }

    pub fn render(
        &self,
        painter: &mut OverlayPainter,
        automatic: bool,
        hover: Option<ScrollButton>,
    ) -> Option<Pixmap> {
        let mut pm = Pixmap::new(self.bounds.width as _, self.bounds.height as _)?;
        let s = self.scale;
        card(&mut pm, self.card, s, 6.);
        for ((button, r), label) in BUTTONS.into_iter().zip(self.buttons).zip([
            if automatic {
                "停止滚动"
            } else {
                "自动滚动"
            },
            "编辑",
            "保存",
            "取消",
            "完成",
        ]) {
            let hovered = hover == Some(button);
            let (color, fill) = match button {
                ScrollButton::Done => (CONFIRM_GREEN, CONFIRM_FILL),
                ScrollButton::Cancel => (CANCEL_RED, CANCEL_FILL),
                _ if hovered => (INK, HOVER),
                _ => (TOOL_INK, HOVER),
            };
            if hovered {
                box_fill(&mut pm, r, 6. * s, fill);
            }
            painter.icon_label(
                &mut pm,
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
    box_fill(&mut pm, area, 0., INK);
    painter.text(&mut pm, area, message, font, PAPER);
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
        let iw = (width * zoom).round().max(1.) as i32;
        let ih = (height * zoom).round().max(1.) as i32;
        let label = format!("{} × {}", session.width(), session.total_height());
        let label_width = painter.width(&label, 11. * scale) + d(8.);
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
                    let bounds = IntRect::new(x, fit(region.bottom() - h, h, top, bottom), w, h);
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
    white_card(&mut pm, card, scale, 10.);
    let thumb = thumbnail(session, iw as u32, ih as u32)?;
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
    painter.text(&mut pm, label_area, &label, font, MUTED);
    Some((bounds, pm))
}

fn thumbnail(session: &ScrollSession, width: u32, height: u32) -> Option<Pixmap> {
    let mut image = Pixmap::new(width, height)?;
    let source_width = session.width() as usize;
    let source_height = session.total_height() as usize;
    let (width, height) = (width as usize, height as usize);
    let nx = source_width.div_ceil(width).clamp(1, 4);
    let ny = source_height.div_ceil(height).clamp(1, 4);
    let mut strips = session.strips().iter();
    let mut part = strips.next()?;
    let mut top = 0;
    let mut sums = vec![[0u32; 3]; width];
    for (y, dest) in image.data_mut().chunks_exact_mut(width * 4).enumerate() {
        sums.fill([0; 3]);
        for sy in 0..ny {
            let row = ((2 * (y * ny + sy) + 1) * source_height) / (2 * height * ny);
            while row >= top + part.height as usize {
                top += part.height as usize;
                part = strips.next()?;
            }
            let start = (row - top) * source_width * 4;
            for (x, rgb) in sums.iter_mut().enumerate() {
                for sx in 0..nx {
                    let col = ((2 * (x * nx + sx) + 1) * source_width) / (2 * width * nx);
                    let pixel = &part.pixels_rgba[start + col * 4..];
                    for channel in 0..3 {
                        rgb[channel] += u32::from(pixel[channel]);
                    }
                }
            }
        }
        for (pixel, rgb) in dest.as_chunks_mut::<4>().0.iter_mut().zip(&sums) {
            let samples = (nx * ny) as u32;
            *pixel = [
                ((rgb[0] + samples / 2) / samples) as u8,
                ((rgb[1] + samples / 2) / samples) as u8,
                ((rgb[2] + samples / 2) / samples) as u8,
                255,
            ];
        }
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::FrameView;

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
        let full = IntRect::new(24, 145, 1072, 430);
        assert!(layout(&mut painter, full).y > full.bottom());
    }
}
