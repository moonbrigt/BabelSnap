use super::palette::*;
use super::*;
use crate::fonts::{Fonts, Glyph};
use bs_core::{AnnotationStyle, RgbaColor};
pub use tiny_skia::Pixmap;
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, PixmapPaint, Rect, Stroke, StrokeDash,
    Transform,
};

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
pub(super) fn box_fill(pm: &mut Pixmap, r: IntRect, rad: f32, c: Ink) {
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
fn border(pm: &mut Pixmap, r: IntRect, rad: f32, c: Ink, w: f32, dash: bool) {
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
pub(super) fn dot(pm: &mut Pixmap, x: f32, y: f32, r: f32, c: Ink) {
    if let Some(p) = PathBuilder::from_circle(x, y, r) {
        pm.fill_path(&p, &ink(c), FillRule::Winding, Transform::identity(), None)
    }
}
pub(super) fn card(pm: &mut Pixmap, r: IntRect, s: f32, rad: f32) {
    let mut shadow = r;
    shadow.y += px(4., s);
    // Nested translucent contours accumulate to ~32/255 at the lower edge.
    for n in (1..=16).rev() {
        box_fill(
            pm,
            inset(shadow, -px(n as f32, s)),
            (rad + n as f32) * s,
            [16, 24, 40, 1 + (16 - n) / 5],
        );
    }
    box_fill(pm, r, rad * s, PAPER);
    border(pm, r, rad * s, TOOL_LINE, s, false);
}
pub(super) fn white_card(pm: &mut Pixmap, r: IntRect, s: f32, rad: f32) {
    box_fill(pm, r, 0., PAPER);
    border(pm, inset(r, 1), rad * s, LINE_STRONG, 1., false);
}
fn square_handle(pm: &mut Pixmap, p: IntPoint, side: f32, color: Ink) {
    if let Some(rect) = Rect::from_xywh(p.x as f32 - side / 2., p.y as f32 - side / 2., side, side)
    {
        pm.fill_rect(rect, &ink(color), Transform::identity(), None);
    }
}
#[derive(Default)]
pub struct OverlayPainter {
    fonts: Fonts,
    dimensions: Option<DimensionLabel>,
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
    pub status: &'a str,
    pub magnifier: bool,
    pub toolbar: bool,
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
    pub fn crop_edges(&mut self, pm: &mut Pixmap, full: IntRect, selected: IntRect, scale: f32) {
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
            .map(|ch| self.fonts.text(ch, size).advance)
            .sum::<f32>()
            .ceil() as _
    }
    pub(super) fn text(&mut self, pm: &mut Pixmap, r: IntRect, text: &str, size: f32, c: Ink) {
        let mut x = (r.x + (r.width - self.width(text, size)) / 2) as f32;
        let y = r.y + (r.height - size.ceil() as i32) / 2;
        for ch in text.chars() {
            let g = self.fonts.text(ch, size);
            if !ch.is_whitespace()
                && let Some(gp) = glyph_pm(g, c)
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
        pm: &mut Pixmap,
        r: IntRect,
        label: &str,
        path: Option<Path>,
        s: f32,
        color: Ink,
    ) {
        let size = 13. * s;
        let text_width = self.width(label, size);
        let side = px(14., s);
        let gap = px(4., s);
        let left = r.x + (r.width - text_width - gap - side) / 2;
        if let Some(path) = path {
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
    fn pill(&mut self, pm: &mut Pixmap, r: IntRect, label: &str, s: f32, c: Ink, rad: f32) {
        box_fill(pm, r, rad * s, c);
        self.text(pm, r, label, 15. * s, PAPER)
    }
    fn dimensions(&mut self, pm: &mut Pixmap, region: IntRect, screen: IntRect, s: f32) {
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
            let Some(mut glyphs) = Pixmap::new((w + 2 * pad) as u32, (h + 2 * pad) as u32) else {
                return;
            };
            self.text(
                &mut glyphs,
                IntRect::new(pad, pad, w, h),
                &label,
                13. * s,
                PAPER,
            );
            // Extend the glyph mask with radial falloff. Taking the maximum keeps
            // the outline even at joins and avoids offset copies of thin strokes.
            let mut pixels = glyphs.clone();
            pixels.data_mut().fill(0);
            let stride = glyphs.width() as usize;
            for dy in -pad..=pad {
                for dx in -pad..=pad {
                    let distance = (dx as f32).hypot(dy as f32) / s;
                    let falloff = (1. - (distance - 0.75).max(0.) / 1.75).max(0.);
                    if falloff == 0. {
                        continue;
                    }
                    for y in pad..pad + h {
                        for x in pad..pad + w {
                            let src = (y as usize * stride + x as usize) * 4 + 3;
                            let dst = ((y + dy) as usize * stride + (x + dx) as usize) * 4 + 3;
                            let alpha = (glyphs.data()[src] as f32 * 0.84 * falloff) as u8;
                            pixels.data_mut()[dst] = pixels.data()[dst].max(alpha);
                        }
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
        let Some(label) = &self.dimensions else {
            return;
        };
        let gap = px(5., s);
        let above = region.y - h - gap;
        let (x, y) = if above >= screen.y {
            (region.x, above)
        } else {
            (region.x + gap, region.y + gap)
        };
        pm.draw_pixmap(
            fit(x, label.width, screen.x, screen.right()) - pad,
            fit(y, h, screen.y, screen.bottom()) - pad,
            label.pixels.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }
    pub fn overlay(
        &mut self,
        pm: &mut Pixmap,
        ui: &Scene<'_>,
        sample: impl Fn(IntPoint) -> Option<[u8; 3]>,
    ) {
        let s = ui.scale;
        let d = |n: f32| px(n, s);
        let r = ui.region;
        let screen = ui.screen;
        if !r.is_empty() && !ui.layout.editor {
            border(pm, r, 0., ACCENT, 1.8 * s, false);
            for (p, _) in handles(r) {
                square_handle(pm, p, 5.5 * s, ACCENT);
            }
            self.dimensions(pm, r, screen, s);
        }
        if let Some(item) = ui.selected {
            border(pm, item.bounds(), 2. * s, ACCENT, 1.25 * s, true);
            for (p, _) in item_handles(item) {
                square_handle(pm, p, 4.5 * s, ACCENT);
            }
        }
        if let Some(r) = ui.edit {
            let gray = MUTED;
            border(pm, r, 0., gray, s, true);
            for (x, y) in [
                (r.x, r.y),
                (r.right(), r.y),
                (r.x, r.bottom()),
                (r.right(), r.bottom()),
            ] {
                square_handle(pm, IntPoint::new(x, y), 4.5 * s, gray);
            }
        }
        let mut tooltip = None;
        if ui.toolbar && !ui.layout.main.is_empty() {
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
                card(pm, ui.layout.main, s, 6.);
            }
            if !ui.layout.secondary.is_empty() {
                card(pm, ui.layout.secondary, s, 6.);
            }
            if ui.tool == Some(Tool::Emoji) {
                let p = ui.layout.secondary;
                let w = self.width("常用表情", 15. * s);
                self.text(
                    pm,
                    IntRect::new(p.x + d(12.), p.y + d(4.), w, d(24.)),
                    "常用表情",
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
            if let Some(c) = ui.layout.hit(ui.pointer) {
                let w = self.width(c.label, 15. * s) + d(16.);
                let h = d(26.);
                let y = if c.area.y - d(8.) - h >= screen.y {
                    c.area.y - d(8.) - h
                } else {
                    c.area.bottom() + d(8.)
                };
                let area = IntRect::new(
                    fit(
                        c.area.x + (c.area.width - w) / 2,
                        w,
                        screen.x,
                        screen.right(),
                    ),
                    fit(y, h, screen.y, screen.bottom()),
                    w,
                    h,
                );
                self.pill(pm, area, c.label, s, INK, 6.);
                tooltip = Some(area);
            }
        }
        if ui.magnifier
            && let Some(rgb) = sample(ui.pointer)
        {
            self.magnifier(pm, ui, rgb, sample);
        }
        if !ui.status.is_empty() {
            let width = self.width(ui.status, 15. * s) + d(20.);
            if let Some(area) = ui.layout.status_area(screen, width, s, tooltip) {
                self.pill(pm, area, ui.status, s, INK, 6.);
            }
        }
    }
    fn button(&mut self, pm: &mut Pixmap, c: &Cell, ui: &Scene<'_>) {
        let s = ui.scale;
        let r = c.area;
        let x = r.x as f32 + r.width as f32 / 2.;
        let y = r.y as f32 + r.height as f32 / 2.;
        let hovered = c.enabled && r.contains(ui.pointer);
        let active = (ui.layout.translation_active
            && c.button == Button::Action(Action::Translate))
            || matches!(c.button,Button::Tool(t) if Some(t)==ui.tool);
        let (mut color, hover_fill) = match c.button {
            Button::Cancel => (CANCEL_RED, CANCEL_FILL),
            Button::Action(Action::Copy) => (CONFIRM_GREEN, CONFIRM_FILL),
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
                let color = if ui.style.stroke_width == STROKES[i] {
                    ACCENT
                } else {
                    color
                };
                if ui.tool == Some(Tool::Text) {
                    self.text(pm, r, "A", (16. + i as f32 * 4.) * s, color);
                } else {
                    dot(pm, x, y, (3. + 2. * i as f32) * s, color);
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
                if let Some(gp) = glyph_pm(g, INK) {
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
    fn magnifier(
        &mut self,
        pm: &mut Pixmap,
        ui: &Scene<'_>,
        rgb: [u8; 3],
        sample: impl Fn(IntPoint) -> Option<[u8; 3]>,
    ) {
        let s = ui.scale;
        let d = |v| px(v, s);
        let p = ui.pointer;
        let screen = ui.screen;
        let (w, h) = (d(160.), d(176.));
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
        let r = IntRect::new(
            place(p.x, w, screen.x, screen.right()),
            place(p.y, h, screen.y, screen.bottom()),
            w,
            h,
        );
        card(pm, r, s, 6.);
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
                box_fill(pm, cell, 0., [a, b, c, 255]);
                border(
                    pm,
                    cell,
                    0.,
                    if u16::from(a) + u16::from(b) + u16::from(c) > 384 {
                        [24, 24, 27, 46]
                    } else {
                        [255, 255, 255, 70]
                    },
                    s * 0.75,
                    false,
                );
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
            [37, 99, 235, 145],
        );
        box_fill(
            pm,
            IntRect::new(center.x + center.width / 2, y, d(1.).max(1), unit(9)),
            0.,
            [37, 99, 235, 145],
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
            ("按 C 复制色值".into(), 9., 152., 12., [122, 130, 144, 255]),
        ] {
            let width = self.width(&label, size * s);
            self.text(
                pm,
                IntRect::new(r.x + d(xx), r.y + d(yy), width, d(20.)),
                &label,
                size * s,
                ink,
            );
        }
    }
}
