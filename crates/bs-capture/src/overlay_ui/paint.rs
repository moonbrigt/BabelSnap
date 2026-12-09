use super::palette::*;
use super::*;
use crate::fonts::{Fonts, Glyph};
use bs_core::{AnnotationStyle, RgbaColor};
pub use tiny_skia::Pixmap;
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, PixmapMut, PixmapPaint, Rect, Stroke,
    StrokeDash, Transform,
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
pub(super) fn dot(pm: &mut Pixmap, x: f32, y: f32, r: f32, c: Ink) {
    if let Some(p) = PathBuilder::from_circle(x, y, r) {
        pm.fill_path(&p, &ink(c), FillRule::Winding, Transform::identity(), None)
    }
}
pub(super) fn card(pm: &mut Pixmap, r: IntRect, s: f32, rad: f32) {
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
    border(&mut pm.as_mut(), r, rad * s, TOOL_LINE, s, false);
}
pub(super) fn white_card(pm: &mut Pixmap, r: IntRect, s: f32, rad: f32) {
    box_fill(pm, r, 0., PAPER);
    border(
        &mut pm.as_mut(),
        inset(r, 1),
        rad * s,
        LINE_STRONG,
        1.,
        false,
    );
}
fn square_handle(pm: &mut PixmapMut<'_>, p: IntPoint, side: f32, color: Ink) {
    if let Some(rect) = Rect::from_xywh(p.x as f32 - side / 2., p.y as f32 - side / 2., side, side)
    {
        pm.fill_rect(rect, &ink(color), Transform::identity(), None);
    }
}
fn edit_decoration(
    pm: &mut Pixmap,
    mut r: IntRect,
    clip: Option<&std::ops::Range<i32>>,
    scale: f32,
) {
    let mut pm = if let Some(clip) = clip {
        let top = clip.start.max(0) as u32;
        let bottom = (clip.end.max(0) as u32).min(pm.height());
        if top >= bottom {
            return;
        }
        let width = pm.width();
        let stride = width as usize * 4;
        // Give the rasterizer only the rows between the crop handle bands.
        r.y -= top as i32;
        PixmapMut::from_bytes(
            &mut pm.data_mut()[top as usize * stride..bottom as usize * stride],
            width,
            bottom - top,
        )
        .expect("complete rows of the existing pixmap")
    } else {
        pm.as_mut()
    };
    border(&mut pm, r, 0., MUTED, scale, true);
    for y in [r.y, r.bottom()] {
        for x in [r.x, r.right()] {
            square_handle(&mut pm, IntPoint::new(x, y), 4.5 * scale, MUTED);
        }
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
    pub edit_clip: Option<std::ops::Range<i32>>,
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
        let label = if matches!(c.button, Button::Tool(_)) {
            format!(
                "{} · 再点或右键退出 / Click again or right-click to exit",
                c.label
            )
            .into()
        } else {
            std::borrow::Cow::Borrowed(c.label)
        };
        let w = (self.width(&label, 15. * ui.scale) + d(16.)).min(screen.width);
        let h = d(26.);
        let y = if c.area.y - d(8.) - h >= screen.y {
            c.area.y - d(8.) - h
        } else {
            c.area.bottom() + d(8.)
        };
        Some((
            IntRect::new(
                fit(
                    c.area.x + (c.area.width - w) / 2,
                    w,
                    screen.x,
                    screen.right(),
                ),
                fit(y, h, screen.y, screen.bottom()),
                w,
                h,
            ),
            label,
        ))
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
        let shadow = px(20., ui.scale) + 2;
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
            add(inset(magnifier_bounds(ui), -shadow));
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
        let s = ui.scale;
        let d = |n: f32| px(n, s);
        let r = ui.region;
        let screen = ui.screen;
        if !r.is_empty() && !ui.layout.editor {
            border(&mut pm.as_mut(), r, 0., ACCENT, 1.8 * s, false);
            for (p, _) in handles(r) {
                square_handle(&mut pm.as_mut(), p, 5.5 * s, ACCENT);
            }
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
            border(
                &mut pm.as_mut(),
                item.bounds(),
                2. * s,
                ACCENT,
                1.25 * s,
                true,
            );
            for (p, _) in item_handles(item) {
                square_handle(&mut pm.as_mut(), p, 4.5 * s, ACCENT);
            }
        }
        if let Some(r) = ui.edit {
            edit_decoration(pm, r, ui.edit_clip.as_ref(), s);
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
            if let Some((area, label)) = self.tooltip(ui) {
                self.pill(pm, area, &label, s, INK, 6.);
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
                    border(&mut pm.as_mut(), r, 2. * s, color, 1.28 * s, false)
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
                    border(
                        &mut pm.as_mut(),
                        inset(r, px(1., s)),
                        6. * s,
                        ACCENT,
                        1.5 * s,
                        false,
                    );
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
        let r = magnifier_bounds(ui);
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
                    &mut pm.as_mut(),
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
        border(&mut pm.as_mut(), center, 0., ACCENT, 2. * s, false);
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

fn magnifier_bounds(ui: &Scene<'_>) -> IntRect {
    let d = |v| px(v, ui.scale);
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
    fn shadow_rings_match_the_original_filled_contours() {
        for r in [
            IntRect::new(18, 15, 200, 220),
            IntRect::new(-8, 3, 130, 100),
            IntRect::new(2, 2, 15, 12),
        ] {
            for scale in [1., 1.25, 1.5, 1.75, 2., 3.] {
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
                        &mut full,
                        inset(shadow, -px(n as f32, scale)),
                        (6. + n as f32) * scale,
                        [16, 24, 40, 1 + (16 - n) / 5],
                    );
                }
                box_fill(&mut full, r, 6. * scale, PAPER);
                border(&mut full.as_mut(), r, 6. * scale, TOOL_LINE, scale, false);
                card(&mut fast, r, scale, 6.);
                assert!(fast.data() == full.data(), "bounds {r:?}, scale {scale}");
            }
        }
    }
}
