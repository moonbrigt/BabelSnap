use super::{
    native::*,
    win_overlay::Editor,
    win_text::{Surface, edit_viewport},
};
use bs_capture::CaptureRenderer;
use bs_capture::overlay_ui::{Backdrop, OverlayPainter, Pixmap, Scene};
use bs_core::{AnnotationItem, IntPoint, IntRect};
use std::collections::BTreeMap;
use windows_sys::Win32::{Foundation::HWND, Graphics::Gdi::*};

struct Painted {
    preview: IntRect,
    selection: IntRect,
    items: BTreeMap<u64, AnnotationItem>,
}

pub struct Canvas {
    painter: OverlayPainter,
    offset: Option<(i32, i32)>,
    backdrop: Option<Backdrop>,
    frame: Pixmap,
    surface: Surface,
    previous: Option<Painted>,
    decorations: Vec<IntRect>,
    damage: Vec<IntRect>,
    #[cfg(test)]
    composited_pixels: usize,
}
impl Canvas {
    pub fn new(area: IntRect) -> Result<Self> {
        let frame = Pixmap::new(area.width as _, area.height as _).ok_or("截图画布不可用")?;
        Ok(Self {
            frame,
            painter: Default::default(),
            offset: None,
            backdrop: None,
            surface: Surface::new(area.width, area.height)?,
            previous: None,
            decorations: Vec::with_capacity(10),
            damage: Vec::with_capacity(28),
            #[cfg(test)]
            composited_pixels: 0,
        })
    }
    pub fn sample(&self, p: IntPoint) -> Option<[u8; 3]> {
        self.backdrop.as_ref()?.sample(p)
    }
    #[cfg(test)]
    pub(super) fn review_frame(&self) -> bs_platform::CapturedFrame {
        bs_platform::CapturedFrame {
            width: self.frame.width(),
            height: self.frame.height(),
            rgba: self.frame.data().to_vec(),
        }
    }
    pub fn paint(&mut self, hwnd: HWND, s: &Editor) -> Result<()> {
        self.render(s, true)?;
        self.update_surface();
        unsafe {
            // The message loop requests an internal paint, which carries no update
            // rectangle. Merge our damage with any real window exposure.
            for &area in &self.damage {
                InvalidateRect(hwnd, &rect(area), 0);
            }
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let r = ps.rcPaint;
            let displayed = if r.right > r.left && r.bottom > r.top {
                let displayed = self.blit(
                    dc,
                    self.surface.dc,
                    IntRect::new(r.left, r.top, r.right - r.left, r.bottom - r.top),
                );
                GdiFlush();
                displayed
            } else {
                true
            };
            EndPaint(hwnd, &ps);
            displayed
                .then_some(())
                .ok_or_else(|| "截图画布绘制失败".into())
        }
    }

    fn blit(&mut self, dc: HDC, source: HDC, r: IntRect) -> bool {
        unsafe {
            if BitBlt(dc, r.x, r.y, r.width, r.height, source, r.x, r.y, SRCCOPY) != 0 {
                return true;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.frame.width() as i32,
                    biHeight: -(self.frame.height() as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let saved = SaveDC(dc);
            if saved == 0 {
                return false;
            }
            // Keep the DIB's full top-down coordinates and clip the destination to the damage.
            let displayed = match IntersectClipRect(dc, r.x, r.y, r.right(), r.bottom()) {
                0 => false,
                NULLREGION => true,
                _ => {
                    let width = self.frame.width() as i32;
                    let height = self.frame.height() as i32;
                    let lines = StretchDIBits(
                        dc,
                        0,
                        0,
                        width,
                        height,
                        0,
                        0,
                        width,
                        height,
                        self.surface.pixels().as_ptr().cast(),
                        &info,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                    lines != 0 && lines != GDI_ERROR
                }
            };
            RestoreDC(dc, saved);
            displayed
        }
    }

    #[cfg(test)]
    pub(super) fn paint_test_fallback(&mut self, dc: HDC, s: &Editor, area: IntRect) {
        self.render(s, true).unwrap();
        self.update_surface();
        // A null source DC makes the real BitBlt fail while keeping the destination valid.
        assert!(self.blit(dc, std::ptr::null_mut(), area));
        unsafe { GdiFlush() };
    }

    #[cfg(test)]
    pub(super) fn paint_test_frame(&mut self, dc: HDC, s: &Editor, partial: bool) {
        self.render(s, partial).unwrap();
        if partial {
            self.update_surface();
            for i in 0..self.damage.len() {
                assert!(self.blit(dc, self.surface.dc, self.damage[i]));
            }
        } else {
            // The original Win32 presentation path for the full repaint reference.
            for pixel in self.frame.data_mut().as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            dib(dc, s.screen.width, s.screen.height, self.frame.data());
        }
        unsafe { GdiFlush() };
    }

    fn render(&mut self, s: &Editor, allow_partial: bool) -> Result<()> {
        let bounds = IntRect::new(0, 0, s.screen.width, s.screen.height);
        if self.offset != Some((s.offset_x, s.offset)) {
            let view = IntRect::new(s.offset_x, s.offset, s.screen.width, s.screen.height)
                .clamp_to(s.image.source.bounds());
            self.backdrop = Some(
                Backdrop::new(
                    s.screen,
                    view.width as _,
                    view.height as _,
                    s.image.source.pixels(view),
                )
                .map_err(|e| e.to_string())?,
            );
            self.offset = Some((s.offset_x, s.offset));
            self.previous = None;
        }
        let backdrop = self.backdrop.as_ref().ok_or("截图画布不可用")?;
        let r = s.local_selection();
        let preview = s.preview_region();
        let doc = s.preview_doc();
        let translated = s.visible_translation();
        let layout = s.toolbar();
        let local = doc.offset_copy(-s.offset_x, -s.offset);
        let scale = s.scale();
        let scene = Scene {
            screen: s.monitor(),
            region: preview,
            screen_pointer: s.screen_pointer(),
            scale,
            pointer: s.pointer,
            layout: &layout,
            tool: s.tool,
            style: s.style,
            emoji: s.emoji,
            selected: local.items().iter().find(|i| Some(i.id) == s.selected),
            edit: s.edit_box,
            edit_clip: s.edit_box.and(s.crop_bounds).map(|_| {
                let viewport = edit_viewport(s, r.clamp_to(bounds), scale);
                viewport.y..viewport.bottom()
            }),
            status: if s.status.is_empty() && s.crop_bounds.is_some() {
                "拖动上下边缘裁剪"
            } else {
                &s.status
            },
            magnifier: r.is_empty() || s.dragging_selection(),
            toolbar: !r.is_empty() && !s.dragging(),
        };
        let current = Painted {
            preview: if s.pinned() { bounds } else { preview },
            selection: r,
            items: local
                .items()
                .iter()
                .map(|item| (item.id, item.clone()))
                .collect(),
        };
        let partial = allow_partial && translated.is_none();
        self.damage.clear();
        self.damage.append(&mut self.decorations);
        if partial {
            self.painter.selection_damage(&scene, |r| {
                self.decorations.extend(r.intersect(bounds));
            });
            if let Some(full) = s.crop_bounds {
                self.decorations.extend(
                    OverlayPainter::crop_damage(full, r, scene.scale)
                        .into_iter()
                        .filter_map(|area| area.intersect(bounds)),
                );
            }
        }
        if let Some(previous) = self.previous.as_ref().filter(|_| partial) {
            self.damage.extend_from_slice(&self.decorations);
            self.damage.extend(
                bs_platform::compute_dim_mask_rects(previous.preview, current.preview)
                    .into_iter()
                    .chain(bs_platform::compute_dim_mask_rects(
                        current.preview,
                        previous.preview,
                    ))
                    .filter_map(|r| r.intersect(bounds)),
            );
            annotation_damage(
                &mut self.painter,
                previous,
                &current,
                local.items(),
                |area| {
                    self.damage.extend(area.intersect(bounds));
                },
            );
        } else {
            self.damage.clear();
            self.damage.push(bounds);
        }
        self.previous = partial.then_some(current);
        #[cfg(test)]
        {
            self.composited_pixels = 0;
        }
        let marked_areas = partial.then(|| {
            local
                .items()
                .iter()
                .map(|item| self.painter.annotation_damage(item))
                .collect::<Vec<_>>()
        });
        let clip = backdrop.clip(r);
        for &area in &self.damage {
            backdrop.restore(
                &mut self.frame,
                area,
                if s.pinned() { bounds } else { preview },
            );
            let Some(repaint) = clip.and_then(|clip| clip.intersect(area)) else {
                continue;
            };
            if let Some(frame) = translated {
                copy_marked(&mut self.frame, repaint, r, &frame.rgba);
            } else if !doc.items().is_empty()
                && marked_areas
                    .as_ref()
                    .is_none_or(|areas| areas.iter().any(|area| area.intersect(repaint).is_some()))
            {
                let requested = IntRect::new(
                    repaint.x + s.offset_x,
                    repaint.y + s.offset,
                    repaint.width,
                    repaint.height,
                );
                let (sample, pixels) = s.image.source.composite_region(
                    s.image.rect,
                    requested,
                    &doc,
                    self.painter.fonts(),
                )?;
                #[cfg(test)]
                {
                    self.composited_pixels += sample.width as usize * sample.height as usize;
                }
                let sample = IntRect::new(
                    sample.x - s.offset_x,
                    sample.y - s.offset,
                    sample.width,
                    sample.height,
                );
                copy_marked(&mut self.frame, repaint, sample, &pixels);
            }
        }
        if let Some(full) = s.crop_bounds {
            self.painter
                .crop_edges(&mut self.frame, full, r, scene.scale);
        }
        self.painter
            .overlay(&mut self.frame, &scene, |p| backdrop.sample(p));
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn damage(&self) -> &[IntRect] {
        &self.damage
    }

    #[cfg(test)]
    pub(super) fn composited_pixels(&self) -> usize {
        self.composited_pixels
    }

    fn update_surface(&mut self) {
        let stride = self.frame.width() as usize * 4;
        let src = self.frame.data();
        let dst = self.surface.pixels();
        for &area in &self.damage {
            let x = area.x as usize * 4;
            let width = area.width as usize * 4;
            for y in area.y as usize..area.bottom() as usize {
                let start = y * stride + x;
                let row = start..start + width;
                for (dst, src) in dst[row.clone()]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src[row].as_chunks::<4>().0)
                {
                    *dst = [src[2], src[1], src[0], src[3]];
                }
            }
        }
    }
}

fn copy_marked(frame: &mut Pixmap, area: IntRect, clip: IntRect, pixels: &[u8]) {
    let frame_stride = frame.width() as usize * 4;
    let width = area.width as usize * 4;
    for y in area.y..area.bottom() {
        let dst = y as usize * frame_stride + area.x as usize * 4;
        let src = ((y - clip.y) as usize * clip.width as usize + (area.x - clip.x) as usize) * 4;
        frame.data_mut()[dst..dst + width].copy_from_slice(&pixels[src..src + width]);
    }
}

fn annotation_damage(
    painter: &mut OverlayPainter,
    previous: &Painted,
    current: &Painted,
    layers: &[AnnotationItem],
    mut add: impl FnMut(IntRect),
) {
    if previous.items.is_empty() && current.items.is_empty() {
        return;
    }
    let old = previous.selection;
    let new = current.selection;
    if (old.width, old.height) != (new.width, new.height) {
        // Cropping can change the sampling grid of every mosaic.
        add(old);
        add(new);
        return;
    }
    if old != new {
        // Moving the selection changes the mosaic grid origin. Invalidate every
        // annotation's old and new footprint, including its own mosaic cells.
        // The dim mask and decorations already contribute their own damage.
        let mut regions = Vec::new();
        for painted in [previous, current] {
            let selection = painted.selection;
            let bounds = IntRect::new(0, 0, selection.width, selection.height);
            for item in painted.items.values() {
                if let Some(area) = painter.annotation_damage(item).intersect(selection) {
                    if !matches!(item.kind, bs_core::AnnotationKind::Mosaic { .. }) {
                        merge_annotation_region(&mut regions, area);
                        continue;
                    }
                    let mut local = item.clone();
                    local.translate(-selection.x, -selection.y);
                    let area = CaptureRenderer::mosaic_damage(
                        translate_rect(area, -selection.x, -selection.y),
                        bounds,
                        &local,
                    );
                    merge_annotation_region(
                        &mut regions,
                        translate_rect(area, selection.x, selection.y),
                    );
                }
            }
        }
        regions.into_iter().for_each(add);
        return;
    }
    let selection = current.selection;
    let bounds = IntRect::new(0, 0, selection.width, selection.height);
    let mosaics: Vec<_> = layers
        .iter()
        .filter(|item| matches!(item.kind, bs_core::AnnotationKind::Mosaic { .. }))
        .map(|item| {
            let mut item = item.clone();
            item.translate(-selection.x, -selection.y);
            item
        })
        .collect();
    for (painted, other) in [(previous, current), (current, previous)] {
        for item in painted.items.values() {
            if other.items.get(&item.id) != Some(item)
                && let Some(area) = painter.annotation_damage(item).intersect(selection)
            {
                let mut area = translate_rect(area, -selection.x, -selection.y);
                for mosaic in &mosaics {
                    area = CaptureRenderer::mosaic_damage(area, bounds, mosaic);
                }
                add(translate_rect(area, selection.x, selection.y));
            }
        }
    }
}

fn merge_annotation_region(regions: &mut Vec<IntRect>, mut area: IntRect) {
    // Rasterize overlapping annotations together so a mosaic's local sample
    // cannot clip an underlay curve and overwrite its antialiased pixels.
    while let Some(i) = regions.iter().position(|r| r.intersect(area).is_some()) {
        let other = regions.swap_remove(i);
        area = IntRect::from_points(
            IntPoint::new(area.x.min(other.x), area.y.min(other.y)),
            IntPoint::new(
                area.right().max(other.right()),
                area.bottom().max(other.bottom()),
            ),
        );
    }
    regions.push(area);
}

fn translate_rect(r: IntRect, dx: i32, dy: i32) -> IntRect {
    IntRect::new(r.x + dx, r.y + dy, r.width, r.height)
}
