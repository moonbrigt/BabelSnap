mod outline;

use super::palette::*;
use super::*;
use crate::fonts::{Fonts, Glyph};
use bs_core::{AnnotationStyle, RgbaColor};
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, PixmapPaint, Rect, Stroke, StrokeDash,
    Transform,
};
pub use tiny_skia::{Pixmap, PixmapMut};

fn ink(c: Ink) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], c[3]);
    p
}
pub(super) fn inset(r: IntRect, n: i32) -> IntRect {
    IntRect::new(r.x + n, r.y + n, r.width - 2 * n, r.height - 2 * n)
}
fn rounded(r: IntRect, radius: f32) -> Option<Path> {
    let rect = Rect::from_xywh(r.x as _, r.y as _, r.width as _, r.height as _)?;
    if radius <= 0. {
        return Some(PathBuilder::from_rect(rect));
    }
    let (x, y, b, e) = (rect.x(), rect.y(), rect.right(), rect.bottom());
    let n = radius.min(rect.width() / 2.).min(rect.height() / 2.);
    let k = n * 0.5522848;
    let mut p = PathBuilder::new();
    p.move_to(x + n, y);
    p.line_to(b - n, y);
    p.cubic_to(b - n + k, y, b, y + n - k, b, y + n);
    p.line_to(b, e - n);
    p.cubic_to(b, e - n + k, b - n + k, e, b - n, e);
    p.line_to(x + n, e);
    p.cubic_to(x + n - k, e, x, e - n + k, x, e - n);
    p.line_to(x, y + n);
    p.cubic_to(x, y + n - k, x + n - k, y, x + n, y);
    p.close();
    p.finish()
}
pub(super) fn box_fill(pm: &mut PixmapMut<'_>, r: IntRect, rad: f32, c: Ink) {
    if let Some(path) = rounded(r, rad) {
        pm.fill_path(
            &path,
            &ink(c),
            FillRule::Winding,
            Transform::identity(),
            None,
        )
    }
}
fn border(pm: &mut PixmapMut<'_>, r: IntRect, rad: f32, c: Ink, w: f32, dash: bool) {
    if let Some(p) = rounded(r, rad) {
        pm.stroke_path(
            &p,
            &ink(c),
            &Stroke {
                width: w,
                dash: if dash {
                    StrokeDash::new(vec![3. * w, 2. * w], 0.)
                } else {
                    None
                },
                ..Default::default()
            },
            Transform::identity(),
            None,
        )
    }
}
pub(super) fn dot(pm: &mut PixmapMut<'_>, x: f32, y: f32, r: f32, c: Ink) {
    if let Some(p) = PathBuilder::from_circle(x, y, r) {
        pm.fill_path(&p, &ink(c), FillRule::Winding, Transform::identity(), None)
    }
}
pub(super) fn card(pm: &mut PixmapMut<'_>, r: IntRect, s: f32, rad: f32) {
    let mut shadow = r;
    shadow.y += px(4., s);
    // The opaque face covers this interior in every shadow pass. Leave room for
    // the rounded corners, the shadow offset, and antialiasing at the hole edge.
    let inner = inset(r, ((rad + 4.) * s).ceil() as i32 + 1);
    let hole = Rect::from_xywh(
        inner.x as _,
        inner.y as _,
        inner.width as _,
        inner.height as _,
    );
    for n in (1..=16).rev() {
        let Some(contour) = rounded(inset(shadow, -px(n as f32, s)), (rad + n as f32) * s) else {
            continue;
        };
        let mut ring = PathBuilder::new();
        ring.push_path(&contour);
        if let Some(hole) = hole {
            ring.push_rect(hole);
        }
        if let Some(path) = ring.finish() {
            pm.fill_path(
                &path,
                &ink([16, 24, 40, 1 + (16 - n) / 5]),
                FillRule::EvenOdd,
                Transform::identity(),
                None,
            );
        }
    }
    box_fill(pm, r, rad * s, PAPER);
    border(pm, r, rad * s, TOOL_LINE, s, false);
}
pub(super) fn white_card(pm: &mut PixmapMut<'_>, r: IntRect, s: f32, rad: f32) {
    box_fill(pm, r, 0., PAPER);
    border(pm, inset(r, 1), rad * s, LINE_STRONG, 1., false);
}
fn square_handle(pm: &mut PixmapMut<'_>, p: IntPoint, side: f32, color: Ink) {
    if let Some(rect) = Rect::from_xywh(p.x as f32 - side / 2., p.y as f32 - side / 2., side, side)
    {
        pm.fill_rect(rect, &ink(color), Transform::identity(), None);
    }
}
fn edit_decoration(
    pm: &mut PixmapMut<'_>,
    mut r: IntRect,
    clip: Option<&std::ops::Range<i32>>,
    scale: f32,
) {
    let top = clip.map_or(0, |band| band.start.max(0) as u32);
    let bottom = clip.map_or(pm.height(), |band| {
        (band.end.max(0) as u32).min(pm.height())
    });
    if top >= bottom {
        return;
    }
    let width = pm.width();
    let stride = width as usize * 4;
    // Give the rasterizer only the rows between the crop handle bands.
    r.y -= top as i32;
    let mut clipped = PixmapMut::from_bytes(
        &mut pm.data_mut()[top as usize * stride..bottom as usize * stride],
        width,
        bottom - top,
    )
    .expect("complete rows of the existing pixmap");
    let pm = &mut clipped;
    border(pm, r, 0., MUTED, scale, true);
    for y in [r.y, r.bottom()] {
        for x in [r.x, r.right()] {
            square_handle(pm, IntPoint::new(x, y), 4.5 * scale, MUTED);
        }
    }
}

#[derive(Default)]
pub struct OverlayPainter {
    fonts: Fonts,
    // Tinted, premultiplied bitmaps live only for this overlay session.
    chrome: std::collections::HashMap<(char, u32, Ink), Option<Pixmap>>,
    dimensions: Option<DimensionLabel>,
    lens_shell: Panel,
    toolbar_shell: Panel,
}

// Only the opaque paper and shadow are invariant. Buttons, focus, sampled
// colours and text must still be drawn for the current scene.
#[derive(Default)]
struct Panel {
    scale: f32,
    pixels: Option<Pixmap>,
}

impl Panel {
    fn pad(scale: f32) -> i32 {
        px(20., scale) + 2
    }

    fn prepare(&mut self, width: i32, height: i32, scale: f32) {
        let pad = Self::pad(scale);
        let face = IntRect::new(pad, pad, width, height);
        let bounds = inset(face, -pad);
        let (w, h) = (bounds.width as u32, bounds.height as u32);
        if self.scale == scale
            && self
                .pixels
                .as_ref()
                .is_some_and(|p| p.width() == w && p.height() == h)
        {
            return;
        }
        self.scale = scale;
        // Unusual DPI / wrapping must not create a screen-sized cache.
        self.pixels = if u64::from(w) * u64::from(h) <= 512 * 1024 {
            Pixmap::new(w, h)
        } else {
            None
        };
        if let Some(pixels) = &mut self.pixels {
            card(&mut pixels.as_mut(), face, scale, 10.);
        }
    }

    fn draw(&mut self, pm: &mut PixmapMut<'_>, r: IntRect, scale: f32) {
        self.prepare(r.width, r.height, scale);
        if let Some(pixels) = &self.pixels {
            let pad = Self::pad(scale);
            pm.draw_pixmap(
                r.x - pad,
                r.y - pad,
                pixels.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        } else {
            card(pm, r, scale, 10.);
        }
    }
}

struct DimensionLabel {
    size: (i32, i32),
    scale: f32,
    width: i32,
    pixels: Pixmap,
}
pub struct Scene<'a> {
    pub screen: IntRect,
    pub region: IntRect,
    pub scale: f32,
    pub pointer: IntPoint,
    pub screen_pointer: IntPoint,
    pub layout: &'a Layout,
    pub tool: Option<Tool>,
    pub style: AnnotationStyle,
    pub emoji: usize,
    pub selected: Option<&'a AnnotationItem>,
    pub edit: Option<IntRect>,
    pub edit_clip: Option<std::ops::Range<i32>>,
    pub status: &'a str,
    pub magnifier: bool,
    pub toolbar: bool,
}
impl Scene<'_> {
    fn tooltip_bounds(&self, cell: IntRect, w: i32, h: i32, gap: i32) -> IntRect {
        let screen = self.screen;
        let main = self.layout.main;
        let styles = self.layout.secondary;
        let (left, top, right, bottom) = if styles.is_empty() {
            (main.x, main.y, main.right(), main.bottom())
        } else {
            (
                main.x.min(styles.x),
                main.y.min(styles.y),
                main.right().max(styles.right()),
                main.bottom().max(styles.bottom()),
            )
        };
        let rect = |x, y| {
            IntRect::new(
                fit(x, w, screen.x, screen.right()),
                fit(y, h, screen.y, screen.bottom()),
                w,
                h,
            )
        };
        let mut x = cell.x + (cell.width - w) / 2;
        // With a tall selection the toolbar can be to its left or right.
        if left >= self.region.right() {
            x = x.max(self.region.right() + gap);
        } else if right <= self.region.x {
            x = x.min(self.region.x - gap - w);
        }
        let y = cell.y + (cell.height - h) / 2;
        // Prefer the vertical positions. Clamp first so a small gap near an edge
        // can still keep the label outside both the image and the tool rows.
        [
            // A short second row can leave room next to the main row.
            rect(x, main.y - gap - h),
            rect(x, main.bottom() + gap),
            rect(x, top - gap - h),
            rect(x, bottom + gap),
            rect(
                if styles.is_empty() {
                    x
                } else {
                    styles.right() + gap
                },
                main.bottom() + gap,
            ),
            rect(left - gap - w, y),
            rect(right + gap, y),
        ]
        .into_iter()
        .filter(|r| r.intersect(main).is_none() && r.intersect(styles).is_none())
        .min_by_key(|r| {
            let covered = r.intersect(self.region).map_or(0, |a| a.width * a.height);
            let offset = (r.x - x).unsigned_abs();
            // The editor anchors its crop hint just below the lowest toolbar.
            let below_tools = self.layout.editor && !self.status.is_empty() && r.y >= bottom;
            (covered, below_tools, offset)
        })
        .unwrap_or_else(|| {
            // If the controls alone fill the screen, keep the hovered cell visible.
            let above = cell.y - gap - h;
            rect(
                x,
                if above >= screen.y {
                    above
                } else {
                    cell.bottom() + gap
                },
            )
        })
    }
}

fn glyph_pm(g: &Glyph, c: Ink) -> Option<Pixmap> {
    let mut pm = Pixmap::new(g.width, g.height)?;
    for (i, p) in pm.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (rgb, a) = if g.color {
            let v = &g.pixels[4 * i..4 * i + 4];
            (&v[..3], v[3])
        } else {
            (&c[..3], g.pixels[i])
        };
        let a = (u16::from(a) * u16::from(c[3]) / 255) as u8;
        for j in 0..3 {
            p[j] = ((u16::from(rgb[j]) * u16::from(a) + 127) / 255) as u8
        }
        p[3] = a;
    }
    Some(pm)
}
impl OverlayPainter {
    /// Initialize system font discovery concurrently with the first screen
    /// grab. Rasterization remains lazy and falls back to the calling thread.
    pub fn prepare_fonts() {
        static START: std::sync::Once = std::sync::Once::new();
        START.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("capture-fonts".into())
                .spawn(Fonts::prepare);
        });
    }
    pub fn crop_edges(&mut self, pm: &mut Pixmap, full: IntRect, selected: IntRect, scale: f32) {
        self.crop_edges_into(&mut pm.as_mut(), full, selected, scale);
    }

    pub fn crop_edges_into(
        &mut self,
        pm: &mut PixmapMut<'_>,
        full: IntRect,
        selected: IntRect,
        scale: f32,
    ) {
        for (y, height) in [
            (full.y, selected.y - full.y),
            (selected.bottom(), full.bottom() - selected.bottom()),
        ] {
            box_fill(
                pm,
                IntRect::new(full.x, y, full.width, height),
                0.,
                [24, 24, 27, 120],
            );
        }
        let width = px(32., scale).min(full.width);
        let height = px(5., scale).max(3);
        for y in [selected.y, selected.bottom()] {
            box_fill(pm, IntRect::new(full.x, y - 1, full.width, 2), 0., ACCENT);
            box_fill(
                pm,
                IntRect::new(
                    full.x + (full.width - width) / 2,
                    y - height / 2,
                    width,
                    height,
                ),
                2. * scale,
                ACCENT,
            );
        }
    }
    pub(super) fn width(&mut self, text: &str, size: f32) -> i32 {
        text.chars()
            .map(|ch| self.fonts.chrome(ch, size).advance)
            .sum::<f32>()
            .ceil() as _
    }
    pub(super) fn text(
        &mut self,
        pm: &mut PixmapMut<'_>,
        r: IntRect,
        text: &str,
        size: f32,
        c: Ink,
    ) {
        let x = r.x + (r.width - self.width(text, size)) / 2;
        self.text_from(pm, IntRect { x, ..r }, text, size, c);
    }
    fn text_from(&mut self, pm: &mut PixmapMut<'_>, r: IntRect, text: &str, size: f32, c: Ink) {
        let mut x = r.x as f32;
        let y = r.y + (r.height - size.ceil() as i32) / 2;
        for ch in text.chars() {
            let g = self.fonts.chrome(ch, size);
            if self.chrome.len() >= 192 {
                self.chrome.clear();
            }
            if !ch.is_whitespace()
                && let Some(gp) = self
                    .chrome
                    .entry((ch, size.to_bits(), c))
                    .or_insert_with(|| glyph_pm(g, c))
            {
                pm.draw_pixmap(
                    x.round() as i32 + g.left,
                    y + g.top,
                    gp.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            x += g.advance;
        }
    }
    pub(super) fn icon_label(
        &mut self,
        pm: &mut PixmapMut<'_>,
        r: IntRect,
        label: &str,
        path: Option<Path>,
        s: f32,
        color: Ink,
    ) {
        let size = 13. * s;
        let text_width = self.width(label, size);
        let show_icon = text_width + px(22., s) <= r.width;
        let side = if show_icon { px(14., s) } else { 0 };
        let gap = if show_icon { px(4., s) } else { 0 };
        let left = r.x + (r.width - text_width - gap - side) / 2;
        if let Some(path) = path.filter(|_| show_icon) {
            let k = side as f32 / 24.;
            let top = r.y as f32 + (r.height - side) as f32 / 2.;
            pm.stroke_path(
                &path,
                &ink(color),
                &Stroke {
                    width: 1.3 * s / k,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                Transform::from_row(k, 0., 0., k, left as f32, top),
                None,
            );
        }
        self.text(
            pm,
            IntRect::new(left + side + gap, r.y, text_width, r.height),
            label,
            size,
            if matches!(color, CONFIRM_GREEN | CANCEL_RED) {
                TOOL_INK
            } else {
                color
            },
        );
    }
    fn pill(&mut self, pm: &mut PixmapMut<'_>, r: IntRect, label: &str, s: f32, c: Ink, rad: f32) {
        box_fill(pm, r, rad * s, c);
        let size = 15. * s;
        let width = self.width(label, size);
        let available = (r.width - px(16., s)).max(1);
        if width <= available && r.height >= px(22., s) {
            let x = r.x + (r.width - width) / 2;
            self.text_from(pm, IntRect { x, ..r }, label, size, PAPER);
            return;
        }
        // A narrow monitor can be surrounded by other monitors in the same
        // DIB. Fit the entire shortcut, then clip glyph bearings to this pill.
        if let Some(mut line) = Pixmap::new(r.width as u32, r.height as u32) {
            let fit = (available as f32 / width.max(1) as f32).min(1.);
            self.text(
                &mut line.as_mut(),
                IntRect::new(0, 0, r.width, r.height),
                label,
                size * fit,
                PAPER,
            );
            pm.draw_pixmap(
                r.x,
                r.y,
                line.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }
    fn dimension_bounds(&mut self, region: IntRect, screen: IntRect, s: f32) -> Option<IntRect> {
        let size = (region.width, region.height);
        let h = px(18., s);
        let pad = px(2.5, s).max(1);
        if self
            .dimensions
            .as_ref()
            .is_none_or(|old| old.size != size || old.scale != s)
        {
            let label = format!("{} × {}", size.0, size.1);
            let w = self.width(&label, 13. * s);
            let mut glyphs = Pixmap::new((w + 2 * pad) as u32, (h + 2 * pad) as u32)?;
            self.text(
                &mut glyphs.as_mut(),
                IntRect::new(pad, pad, w, h),
                &label,
                13. * s,
                PAPER,
            );
            // Extend the glyph mask with radial falloff. Taking the maximum keeps
            // the outline even at joins and avoids offset copies of thin strokes.
            let mut pixels = Pixmap::new(glyphs.width(), glyphs.height())?;
            let stride = glyphs.width() as usize;
            let mut kernel = Vec::new();
            for dy in -pad..=pad {
                for dx in -pad..=pad {
                    let distance = (dx as f32).hypot(dy as f32) / s;
                    let falloff = (1. - (distance - 0.75).max(0.) / 1.75).max(0.);
                    if falloff == 0. {
                        continue;
                    }
                    kernel.push(((dy + pad) as usize * stride + (dx + pad) as usize, falloff));
                }
            }
            let output = pixels.data_mut();
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let top_left = y * stride + x;
                    let src = top_left + pad as usize * (stride + 1);
                    let coverage = glyphs.data()[src * 4 + 3];
                    if coverage == 0 {
                        continue;
                    }
                    for &(offset, falloff) in &kernel {
                        let alpha = (coverage as f32 * 0.84 * falloff) as u8;
                        let dst = &mut output[(top_left + offset) * 4 + 3];
                        *dst = (*dst).max(alpha);
                    }
                }
            }
            pixels.draw_pixmap(
                0,
                0,
                glyphs.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            self.dimensions = Some(DimensionLabel {
                size,
                scale: s,
                width: w,
                pixels,
            });
        }
        let label = self.dimensions.as_ref()?;
        let gap = px(5., s);
        let above = region.y - h - gap;
        let (x, y) = if above >= screen.y {
            (region.x, above)
        } else {
            (region.x + gap, region.y + gap)
        };
        Some(IntRect::new(
            fit(x, label.width, screen.x, screen.right()) - pad,
            fit(y, h, screen.y, screen.bottom()) - pad,
            label.pixels.width() as i32,
            label.pixels.height() as i32,
        ))
    }

    fn tooltip(&mut self, ui: &Scene<'_>) -> Option<(IntRect, std::borrow::Cow<'static, str>)> {
        let c = ui.layout.hit(ui.pointer)?;
        let screen = ui.screen;
        let d = |n| px(n, ui.scale);
        let key = ui.layout.shortcut(OverlayOp::Button(c.button));
        let mut name = match (ui.tool, c.button) {
            (Some(Tool::Text), Button::Stroke(i)) => {
                std::borrow::Cow::Owned(format!("{} px", FONT_SIZES[i]))
            }
            _ => std::borrow::Cow::Borrowed(c.label),
        };
        if !key.is_empty() {
            name = format!("{name} ({key})").into();
        }
        let label = if matches!(c.button, Button::Tool(_)) {
            let hint = if ui.layout.english {
                "Click again or right-click to exit"
            } else {
                "再点或右键退出"
            };
            format!("{name} · {hint}").into()
        } else {
            name
        };
        let w = (self.width(&label, 15. * ui.scale) + d(16.)).min(screen.width);
        let h = d(26.).min(screen.height);
        Some((ui.tooltip_bounds(c.area, w, h, d(8.)), label))
    }

    pub fn fonts(&mut self) -> &mut Fonts {
        &mut self.fonts
    }

    pub fn annotation_damage(&mut self, item: &AnnotationItem) -> IntRect {
        use AnnotationKind::*;
        let bounds = item.bounds();
        let pad = match &item.kind {
            Rectangle { .. } | Ellipse { .. } | Brush { .. } => item.style.stroke_width / 2.,
            Arrow { .. } => (item.style.stroke_width * 4.).max(6.),
            Mosaic { stroke_width, .. } => stroke_width / 2.,
            LaidOutText { .. } => 0.,
            Text { font_size, .. } => *font_size,
            Emoji {
                center,
                glyph,
                size,
            } => {
                let glyph = self.fonts.emoji(glyph, *size);
                let w = glyph.width as i32;
                let h = glyph.height as i32;
                return IntRect::new(center.x - w / 2, center.y - h / 2, w, h);
            }
        };
        inset(bounds, -(pad.ceil() as i32 + 2))
    }

    pub fn crop_damage(full: IntRect, selected: IntRect, scale: f32) -> [IntRect; 2] {
        let pad = px(5., scale).max(3).saturating_add(1) / 2 + 1;
        [
            IntRect::new(
                full.x,
                full.y.min(selected.y - pad),
                full.width,
                (selected.y - full.y).max(0) + 2 * pad,
            ),
            IntRect::new(
                full.x,
                selected.bottom() - pad,
                full.width,
                (full.bottom() - selected.bottom()).max(0) + 2 * pad,
            ),
        ]
    }

    /// Areas restored before replaying translucent overlay decorations.
    pub fn selection_damage(&mut self, ui: &Scene<'_>, mut add: impl FnMut(IntRect)) {
        let r = ui.region;
        let pad = (3. * ui.scale).ceil() as i32 + 2;
        if !r.is_empty() && !ui.layout.editor {
            let wide = r.width + 2 * pad;
            for y in [r.y, r.bottom()] {
                add(IntRect::new(r.x - pad, y - pad, wide, 2 * pad));
            }
            for x in [r.x, r.right()] {
                add(IntRect::new(x - pad, r.y, 2 * pad, r.height));
            }
            if let Some(bounds) = self.dimension_bounds(r, ui.screen, ui.scale) {
                add(bounds);
            }
        }
        if let Some(item) = ui.selected {
            add(inset(item.bounds(), -(px(6., ui.scale) + 2)));
        }
        if let Some(edit) = ui.edit {
            add(inset(edit, -(px(6., ui.scale) + 2)));
        }
        let shadow = Panel::pad(ui.scale);
        if ui.toolbar && !ui.layout.main.is_empty() {
            for bar in [ui.layout.main, ui.layout.secondary] {
                if !bar.is_empty() {
                    add(inset(bar, -shadow));
                }
            }
            if let Some((bounds, _)) = self.tooltip(ui) {
                add(inset(bounds, -pad));
            }
        }
        if ui.magnifier {
            add(Self::lens_damage(ui));
        }
        if !ui.status.is_empty() {
            let width = self.width(ui.status, 15. * ui.scale) + px(20., ui.scale);
            let tooltip = ui
                .toolbar
                .then(|| self.tooltip(ui))
                .flatten()
                .map(|(area, _)| area);
            if let Some(area) = ui.layout.status_area(ui.screen, width, ui.scale, tooltip) {
                add(inset(area, -shadow));
            }
        }
    }
    pub fn overlay(
        &mut self,
        pm: &mut Pixmap,
        ui: &Scene<'_>,
        sample: impl Fn(IntPoint) -> Option<[u8; 3]>,
    ) {
        self.overlay_into(&mut pm.as_mut(), ui, sample);
    }

    pub fn overlay_into(
        &mut self,
        pm: &mut PixmapMut<'_>,
        ui: &Scene<'_>,
        sample: impl Fn(IntPoint) -> Option<[u8; 3]>,
    ) {
        let s = ui.scale;
        let d = |n: f32| px(n, s);
        let r = ui.region;
        let screen = ui.screen;
        if !r.is_empty() && !ui.layout.editor {
            // The pair stays visible on light and dark screenshots, including gray-on-gray.
            outline::draw(pm, r, s);
            if let Some(bounds) = self.dimension_bounds(r, screen, s)
                && let Some(label) = &self.dimensions
            {
                pm.draw_pixmap(
                    bounds.x,
                    bounds.y,
                    label.pixels.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
        }
        if let Some(item) = ui.selected {
            border(pm, item.bounds(), 2. * s, ACCENT, 1.25 * s, true);
            for (p, _) in item_handles(item) {
                square_handle(pm, p, 4.5 * s, ACCENT);
            }
        }
        if let Some(r) = ui.edit {
            edit_decoration(pm, r, ui.edit_clip.as_ref(), s);
        }
        let toolbar = ui.toolbar && !ui.layout.main.is_empty();
        if toolbar {
            if ui.layout.editor {
                box_fill(pm, ui.layout.main, 0., PAPER);
                let bottom = ui.layout.main.bottom();
                box_fill(
                    pm,
                    IntRect::new(ui.layout.main.x, bottom - 1, ui.layout.main.width, 1),
                    0.,
                    LINE,
                );
            } else {
                self.toolbar_shell.draw(pm, ui.layout.main, s);
            }
            if !ui.layout.secondary.is_empty() {
                card(pm, ui.layout.secondary, s, 10.);
            }
            if ui.tool == Some(Tool::Emoji) {
                let p = ui.layout.secondary;
                let heading = if ui.layout.english {
                    "Emoji"
                } else {
                    "常用表情"
                };
                let w = self.width(heading, 15. * s);
                self.text(
                    pm,
                    IntRect::new(p.x + d(12.), p.y + d(4.), w, d(24.)),
                    heading,
                    15. * s,
                    INK,
                );
            }
            for &sep in &ui.layout.separators {
                box_fill(pm, sep, 0., TOOL_LINE);
            }
            for c in &ui.layout.cells {
                self.button(pm, c, ui);
            }
        }
        // A floating panel's shadow can cross the selection. Keep exposed
        // handles above the shadow, but never paint over a control.
        if !r.is_empty() && !ui.layout.editor {
            for (point, _) in handles(r) {
                if toolbar
                    && [ui.layout.main, ui.layout.secondary]
                        .into_iter()
                        .any(|bar| !bar.is_empty() && inset(bar, -d(3.)).contains(point))
                {
                    continue;
                }
                square_handle(pm, point, 5.5 * s, ACCENT);
            }
        }
        let mut tooltip = None;
        if toolbar && let Some((area, label)) = self.tooltip(ui) {
            self.pill(pm, area, &label, s, INK, 6.);
            tooltip = Some(area);
        }
        if ui.magnifier {
            self.lens_into(pm, ui, sample);
        }
        if !ui.status.is_empty() {
            let width = self.width(ui.status, 15. * s) + d(20.);
            if let Some(area) = ui.layout.status_area(screen, width, s, tooltip) {
                self.pill(pm, area, ui.status, s, INK, 6.);
            }
        }
    }
    fn button(&mut self, pm: &mut PixmapMut<'_>, c: &Cell, ui: &Scene<'_>) {
        let s = ui.scale;
        let r = c.area;
        let x = r.x as f32 + r.width as f32 / 2.;
        let y = r.y as f32 + r.height as f32 / 2.;
        let hovered = c.enabled && r.contains(ui.pointer);
        let active = (ui.layout.translation_active
            && c.button == Button::Action(Action::Translate))
            || matches!(c.button, Button::Tool(t) if Some(t) == ui.tool)
            || matches!(c.button, Button::Stroke(i) if ui.style.stroke_width == STROKES[i]);
        let (mut color, hover_fill) = match c.button {
            Button::Cancel => (CANCEL_RED, CANCEL_FILL),
            Button::Action(Action::Copy) => (CONFIRM_GREEN, CONFIRM_FILL),
            _ if active && matches!(c.button, Button::Tool(_) | Button::Action(_)) => {
                (PAPER, PRIMARY_BG)
            }
            _ if active => (ACCENT, TINT),
            _ if hovered => (INK, HOVER),
            _ => (TOOL_INK, HOVER),
        };
        if active || hovered {
            box_fill(pm, r, 6. * s, hover_fill);
        }
        if !c.enabled && !active {
            color[3] = 97;
        }
        if ui.layout.editor && matches!(c.button, Button::Cancel | Button::Action(Action::Copy)) {
            self.icon_label(pm, r, c.label, icons::path(c.button), s, color);
            return;
        }
        match c.button {
            Button::Stroke(i) => {
                if ui.tool == Some(Tool::Text) {
                    self.text(pm, r, "A", (12. + i as f32 * 4.) * s, color);
                } else {
                    dot(pm, x, y, [1.75, 3., 5., 7., 9.5][i] * s, color);
                }
            }
            Button::Fill => {
                let n = px(13., s);
                let r = IntRect::new(x as i32 - n / 2, y as i32 - n / 2, n, n);
                if ui.style.filled {
                    box_fill(pm, r, 2. * s, ACCENT)
                } else {
                    border(pm, r, 2. * s, color, 1.28 * s, false)
                }
            }
            Button::Color(i) => {
                let RgbaColor { r, g, b, .. } = super::color(i);
                if ui.style.color == super::color(i) {
                    dot(pm, x, y, 11. * s, ACCENT);
                    dot(pm, x, y, 9.5 * s, PAPER);
                }
                dot(
                    pm,
                    x,
                    y,
                    7.5 * s,
                    if i == 5 { LINE_STRONG } else { [r, g, b, 255] },
                );
                dot(pm, x, y, 6.5 * s, [r, g, b, 255]);
            }
            Button::Emoji(i) => {
                if i == ui.emoji {
                    border(pm, inset(r, px(1., s)), 6. * s, ACCENT, 1.5 * s, false);
                }
                let g = self.fonts.emoji(EMOJI[i], 21. * s);
                if let Some(gp) = glyph_pm(&g, INK) {
                    pm.draw_pixmap(
                        x as i32 - g.width as i32 / 2,
                        y as i32 - g.height as i32 / 2,
                        gp.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                }
            }
            _ => {
                if let Some(path) = icons::path(c.button) {
                    let side = (17.5 * s).min(r.width as f32);
                    let k = side / 24.;
                    pm.stroke_path(
                        &path,
                        &ink(color),
                        &Stroke {
                            width: 1.28 * s / k,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Default::default()
                        },
                        Transform::from_row(k, 0., 0., k, x - side / 2., y - side / 2.),
                        None,
                    );
                }
            }
        }
    }
    /// Build only the scale-dependent chrome. No desktop pixels or text
    /// are needed, so the Windows host can overlap this with BitBlt.
    pub fn prepare_lens(&mut self, scale: f32) {
        let (w, h) = lens_size(scale);
        self.lens_shell.prepare(w, h, scale);
    }

    pub fn prepare_desktop(&mut self, screen: IntRect, scale: f32) {
        self.prepare_lens(scale);
        let bar = Layout::new(
            screen,
            screen,
            scale,
            Options {
                source: SourceKind::Desktop,
                tool: None,
                can_undo: false,
                marked: false,
                filled: false,
            },
        )
        .main;
        if !bar.is_empty() {
            self.toolbar_shell.prepare(bar.width, bar.height, scale);
        }
    }

    pub fn lens_damage(ui: &Scene<'_>) -> IntRect {
        inset(magnifier_bounds(ui), -Panel::pad(ui.scale))
    }

    pub fn lens(
        &mut self,
        pm: &mut Pixmap,
        ui: &Scene<'_>,
        sample: impl Fn(IntPoint) -> Option<[u8; 3]>,
    ) {
        self.lens_into(&mut pm.as_mut(), ui, sample);
    }

    pub fn lens_into(
        &mut self,
        pm: &mut PixmapMut<'_>,
        ui: &Scene<'_>,
        sample: impl Fn(IntPoint) -> Option<[u8; 3]>,
    ) {
        let s = ui.scale;
        let d = |v| px(v, s);
        let p = ui.pointer;
        let Some(rgb) = sample(p) else { return };
        let r = magnifier_bounds(ui);
        self.lens_shell.draw(pm, r, s);
        let (x, y) = (r.x + d(5.), r.y + d(5.));
        let unit = |v: i32| d(v as f32 * 10.);
        for j in 0..9 {
            for i in 0..15 {
                let [a, b, c] =
                    sample(IntPoint::new(p.x + i - 7, p.y + j - 4)).unwrap_or([24, 24, 27]);
                let cell = IntRect::new(
                    x + unit(i),
                    y + unit(j),
                    unit(i + 1) - unit(i),
                    unit(j + 1) - unit(j),
                );
                magnified_cell(pm, cell, [a, b, c], s);
            }
        }
        let center = IntRect::new(
            x + unit(7),
            y + unit(4),
            unit(8) - unit(7),
            unit(5) - unit(4),
        );
        box_fill(
            pm,
            IntRect::new(x, center.y + center.height / 2, unit(15), d(1.).max(1)),
            0.,
            [ACCENT[0], ACCENT[1], ACCENT[2], 145],
        );
        box_fill(
            pm,
            IntRect::new(center.x + center.width / 2, y, d(1.).max(1), unit(9)),
            0.,
            [ACCENT[0], ACCENT[1], ACCENT[2], 145],
        );
        border(pm, center, 0., ACCENT, 2. * s, false);
        let [a, b, c] = rgb;
        let swatch_x = (r.x + d(14.)) as f32;
        let swatch_y = (r.y + d(125.)) as f32;
        dot(pm, swatch_x, swatch_y, 5.5 * s, LINE_STRONG);
        dot(pm, swatch_x, swatch_y, 4.5 * s, [a, b, c, 255]);
        for (label, xx, yy, size, ink) in [
            (
                format!("{}, {}", ui.screen_pointer.x, ui.screen_pointer.y),
                9.,
                98.,
                13.,
                TOOL_INK,
            ),
            (format!("#{a:02X}{b:02X}{c:02X}"), 24., 115., 14., INK),
            (format!("RGB({a}, {b}, {c})"), 9., 133., 13., TOOL_INK),
            (
                match (ui.layout.english, ui.layout.shortcut(OverlayOp::PickColor)) {
                    (_, "") => String::new(),
                    (true, key) => format!("{key} to copy color"),
                    (false, key) => format!("按 {key} 复制色值"),
                },
                9.,
                152.,
                12.,
                TOOL_INK,
            ),
        ] {
            let size = if yy == 152. && !label.is_empty() {
                let width = self.width(&label, size * s);
                size * (d(144.) as f32 / width.max(1) as f32).min(1.)
            } else {
                size
            };
            self.text_from(
                pm,
                IntRect::new(r.x + d(xx), r.y + d(yy), d(144.), d(20.)),
                &label,
                size * s,
                ink,
            );
        }
    }
}

/// The magnifier contains 135 opaque, pixel-aligned samples. Draw each grid line once
/// on the inside edge, avoiding two vector paths per sample on every mouse move.
fn magnified_cell(pm: &mut PixmapMut<'_>, cell: IntRect, rgb: [u8; 3], scale: f32) {
    let width = pm.width() as usize;
    let Some(clip) = cell.intersect(IntRect::new(0, 0, width as i32, pm.height() as i32)) else {
        return;
    };
    let [r, g, b] = rgb;
    let (line, alpha) = if u16::from(r) + u16::from(g) + u16::from(b) > 384 {
        (24u16, 46u16)
    } else {
        (255u16, 70u16)
    };
    let [x, y, z] = rgb.map(|v| ((u16::from(v) * (255 - alpha) + line * alpha + 127) / 255) as u8);
    let tint = [x, y, z, 255];
    let edge = px(0.75, scale).max(1);
    let left = (cell.x + edge - clip.x).clamp(0, clip.width) as usize;
    let pixels = pm.data_mut().as_chunks_mut::<4>().0;
    for row in clip.y..clip.bottom() {
        let start = row as usize * width + clip.x as usize;
        let span = &mut pixels[start..start + clip.width as usize];
        if row < cell.y + edge {
            span.fill(tint);
        } else {
            span[..left].fill(tint);
            span[left..].fill([r, g, b, 255]);
        }
    }
}

fn lens_size(scale: f32) -> (i32, i32) {
    (px(160., scale), px(176., scale))
}

fn magnifier_bounds(ui: &Scene<'_>) -> IntRect {
    let d = |v| px(v, ui.scale);
    let p = ui.pointer;
    let screen = ui.screen;
    let (w, h) = lens_size(ui.scale);
    let place = |a, len, min, max| {
        fit(
            if a + d(20.) + len <= max {
                a + d(20.)
            } else {
                a - d(20.) - len
            },
            len,
            min,
            max,
        )
    };
    IntRect::new(
        place(p.x, w, screen.x, screen.right()),
        place(p.y, h, screen.y, screen.bottom()),
        w,
        h,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_panel_tracks_scale_size_and_origin_and_caps_retained_pixels() {
        let mut panel = Panel::default();
        for (x, w, scale) in [(22, 355, 1.), (12, 355, 1.), (37, 355, 1.5), (14, 297, 1.5)] {
            let face = IntRect::new(x, 25, w, 55);
            let mut reused = Pixmap::new(430, 124).unwrap();
            let mut fresh = reused.clone();
            panel.draw(&mut reused.as_mut(), face, scale);
            Panel::default().draw(&mut fresh.as_mut(), face, scale);
            assert!(panel.pixels.is_some());
            assert!(fresh.data() == reused.data());
        }
        panel.prepare(4096, 400, 4.);
        assert!(panel.pixels.is_none());
    }

    #[test]
    fn narrow_monitor_tooltips_never_touch_pixels_outside_damage() {
        let mut painter = OverlayPainter::default();
        for (width, scale) in [(720, 2.), (520, 1.5), (1280, 1.)] {
            // Off-centre monitor on a larger virtual desktop. The neighbours
            // already contain presented BGRA pixels, not an empty margin.
            let screen = IntRect::new(280, 0, width, 850);
            let region = IntRect::new(300, 180, width - 40, 230);
            let mut layout = Layout::localized(
                region,
                screen,
                scale,
                Options {
                    source: SourceKind::Desktop,
                    tool: None,
                    can_undo: false,
                    marked: false,
                    filled: false,
                },
                true,
            );
            let button = Button::Tool(Tool::Rectangle);
            let key = "Ctrl+Alt+Shift+F12";
            layout.shortcut_labels = Some(
                COMMANDS
                    .iter()
                    .map(|c| {
                        if c.op == OverlayOp::Button(button) {
                            key
                        } else {
                            c.default
                        }
                        .to_owned()
                    })
                    .collect(),
            );
            let cell = layout.cells.iter().find(|c| c.button == button).unwrap();
            let pointer = IntPoint::new(cell.area.x + 2, cell.area.y + 2);
            let scene = Scene {
                screen,
                region,
                scale,
                pointer,
                screen_pointer: pointer,
                layout: &layout,
                style: AnnotationStyle::default(),
                tool: None,
                emoji: 0,
                selected: None,
                edit: None,
                edit_clip: None,
                status: "An error occurred when processing the request. Select a translation model and retry.",
                toolbar: true,
                magnifier: false,
            };
            let (tip, label) = painter.tooltip(&scene).unwrap();
            assert!(label.contains(key));
            assert_eq!(tip.intersect(screen), Some(tip));
            let status_width = painter.width(scene.status, 15. * scale) + px(20., scale);
            let status = layout
                .status_area(screen, status_width, scale, Some(tip))
                .unwrap();
            assert_eq!(status.intersect(screen), Some(status));
            let mut damage = Vec::new();
            painter.selection_damage(&scene, |rect| damage.push(rect));
            let mut pm = Pixmap::new(1840, 850).unwrap();
            painter.overlay(&mut pm, &scene, |_| None);
            for (i, p) in pm
                .pixels()
                .iter()
                .enumerate()
                .filter(|(_, p)| p.alpha() != 0)
            {
                let point = IntPoint::new((i % 1840) as i32, (i / 1840) as i32);
                assert!(
                    damage.iter().any(|r| r.contains(point)),
                    "{point:?} {p:?}, {screen:?}, scale {scale}"
                );
            }
        }
    }

    #[test]
    fn disabled_undo_still_shows_its_configured_shortcut() {
        let screen = IntRect::new(0, 0, 1280, 720);
        let region = IntRect::new(120, 100, 800, 360);
        let mut layout = Layout::new(
            region,
            screen,
            1.,
            Options {
                source: SourceKind::Desktop,
                tool: None,
                marked: false,
                filled: false,
                can_undo: false,
            },
        );
        let undo = layout
            .cells
            .iter()
            .find(|c| c.button == Button::Undo)
            .unwrap();
        assert!(!undo.enabled);
        let pointer = IntPoint::new(undo.area.x + 1, undo.area.y + 1);
        let mut painter = OverlayPainter::default();
        for (key, expected) in [
            (None, "撤销 (Ctrl+Z)"),
            (Some("F8"), "撤销 (F8)"),
            (Some(""), "撤销"),
        ] {
            if let Some(key) = key {
                layout.shortcut_labels = Some(
                    COMMANDS
                        .iter()
                        .map(|c| {
                            if c.op == OverlayOp::Button(Button::Undo) {
                                key
                            } else {
                                c.default
                            }
                            .to_owned()
                        })
                        .collect(),
                );
            }
            let scene = Scene {
                screen,
                region,
                scale: 1.,
                pointer,
                screen_pointer: pointer,
                layout: &layout,
                tool: None,
                style: Default::default(),
                emoji: 0,
                selected: None,
                edit: None,
                edit_clip: None,
                status: "",
                toolbar: true,
                magnifier: false,
            };
            assert_eq!(painter.tooltip(&scene).unwrap().1, expected);
        }
    }

    #[test]
    fn hover_label_clears_selection_and_both_toolbar_rows() {
        let mut painter = OverlayPainter::default();
        for (screen, region, scale) in [
            (
                IntRect::new(0, 0, 1920, 1080),
                IntRect::new(495, 305, 550, 126),
                1.25,
            ),
            (
                IntRect::new(0, 0, 1920, 1080),
                IntRect::new(100, 0, 500, 1080),
                1.,
            ),
            (
                IntRect::new(0, 0, 1920, 1080),
                IntRect::new(466, 117, 800, 940),
                1.,
            ),
            // There is room below the bar if the gap shrinks to four pixels.
            (
                IntRect::new(0, 0, 1920, 1080),
                IntRect::new(500, 300, 800, 701),
                1.,
            ),
            (
                IntRect::new(-900, 22, 900, 920),
                IntRect::new(-800, 810, 680, 130),
                1.5,
            ),
            (
                IntRect::new(0, 0, 680, 900),
                IntRect::new(0, 12, 670, 150),
                2.,
            ),
        ] {
            for tool in [None, Some(Tool::Rectangle), Some(Tool::Emoji)] {
                let layout = Layout::new(
                    region,
                    screen,
                    scale,
                    Options {
                        source: SourceKind::Desktop,
                        tool,
                        marked: false,
                        filled: false,
                        can_undo: true,
                    },
                );
                for cell in &layout.cells {
                    let pointer = IntPoint::new(cell.area.x + 1, cell.area.y + 1);
                    let scene = Scene {
                        screen,
                        region,
                        scale,
                        pointer,
                        screen_pointer: pointer,
                        layout: &layout,
                        tool,
                        style: Default::default(),
                        emoji: 0,
                        selected: None,
                        edit: None,
                        edit_clip: None,
                        status: "",
                        toolbar: true,
                        magnifier: false,
                    };
                    let (tip, label) = painter.tooltip(&scene).unwrap();
                    assert_eq!(tip.intersect(screen), Some(tip));
                    let status = layout
                        .status_area(screen, px(132., scale), scale, Some(tip))
                        .unwrap();
                    for obstacle in [tip, layout.main, layout.secondary] {
                        assert!(
                            status.intersect(obstacle).is_none(),
                            "{label} status {status:?} covers {obstacle:?}"
                        );
                    }
                    for area in [region, layout.main, layout.secondary] {
                        assert!(
                            tip.intersect(area).is_none(),
                            "{label} {tip:?} covers {area:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn editor_tip_uses_the_space_next_to_the_emoji_palette() {
        let mut painter = OverlayPainter::default();
        for (w, h, region) in [
            (680, 360, IntRect::new(12, 120, 656, 228)),
            (608, 244, IntRect::new(12, 120, 584, 112)),
            (608, 244, IntRect::new(299, 156, 10, 76)),
        ] {
            let screen = IntRect::new(0, 0, w, h);
            let tool = Some(Tool::Emoji);
            let layout = Layout::new(
                region,
                screen,
                1.,
                Options {
                    source: SourceKind::Pinned,
                    tool,
                    marked: false,
                    filled: false,
                    can_undo: true,
                },
            );
            assert!([Action::Copy, Action::Save].into_iter().all(|action| {
                layout
                    .cells
                    .iter()
                    .any(|c| c.button == Button::Action(action))
            }));
            for cell in layout.cells.iter().map(|c| c.area) {
                let pointer = IntPoint::new(cell.x + cell.width / 2, cell.y + cell.height / 2);
                let scene = Scene {
                    screen,
                    region,
                    scale: 1.,
                    pointer,
                    screen_pointer: pointer,
                    layout: &layout,
                    tool,
                    style: Default::default(),
                    emoji: 0,
                    selected: None,
                    edit: None,
                    edit_clip: None,
                    status: "拖动上下边缘裁剪",
                    toolbar: true,
                    magnifier: false,
                };
                let (tip, label) = painter.tooltip(&scene).unwrap();
                let status = layout
                    .status_area(screen, 144, 1., Some(tip))
                    .unwrap_or_else(|| {
                        panic!("crop hint hidden by {label} {tip:?} in {screen:?} with {region:?}")
                    });
                for area in [status, region, layout.main, layout.secondary] {
                    assert!(
                        tip.intersect(area).is_none(),
                        "{label} {tip:?} covers {area:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn magnified_grid_keeps_exact_interior_colors_and_clips_at_screen_edges() {
        for scale in [1., 1.25, 2., 3.] {
            let mut frame = Pixmap::new(40, 20).unwrap();
            let size = px(10., scale);
            let sample = [253, 225, 196];
            for cell in [
                IntRect::new(-3, -2, size, size),
                IntRect::new(33, 12, size, size),
            ] {
                magnified_cell(&mut frame.as_mut(), cell, sample, scale);
            }
            let pixels = frame.data().as_chunks::<4>().0;
            assert_eq!(pixels[3 * 40 + 2], [253, 225, 196, 255]);
            assert_eq!(pixels[18 * 40 + 38], [253, 225, 196, 255]);
            assert_eq!(pixels[5 * 40 + 29], [0; 4]);
            assert_ne!(pixels[12 * 40 + 33], [253, 225, 196, 255]);
        }
    }

    #[test]
    fn shadow_rings_match_the_original_filled_contours() {
        for r in [
            IntRect::new(18, 15, 200, 220),
            IntRect::new(-8, 3, 130, 100),
            IntRect::new(2, 2, 15, 12),
        ] {
            for scale in [1., 1.25, 1.5, 1.75, 2., 3.] {
                for radius in [6., 10.] {
                    let mut full = Pixmap::new(252, 254).unwrap();
                    for (i, pixel) in full
                        .data_mut()
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .enumerate()
                    {
                        *pixel = [
                            i as u8 / 2,
                            (i >> 2) as u8 / 2,
                            (i >> 4) as u8 / 2,
                            128 + (i >> 9) as u8,
                        ];
                    }
                    let mut fast = full.clone();
                    let mut shadow = r;
                    shadow.y += px(4., scale);
                    for n in (1..=16).rev() {
                        box_fill(
                            &mut full.as_mut(),
                            inset(shadow, -px(n as f32, scale)),
                            (radius + n as f32) * scale,
                            [16, 24, 40, 1 + (16 - n) / 5],
                        );
                    }
                    box_fill(&mut full.as_mut(), r, radius * scale, PAPER);
                    border(
                        &mut full.as_mut(),
                        r,
                        radius * scale,
                        TOOL_LINE,
                        scale,
                        false,
                    );
                    card(&mut fast.as_mut(), r, scale, radius);
                    assert!(
                        fast.data() == full.data(),
                        "bounds {r:?}, scale {scale}, radius {radius}"
                    );
                }
            }
        }
    }
}
