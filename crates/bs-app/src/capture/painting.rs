use super::{native::*, win_overlay::Editor, win_text::edit_viewport};
use bs_capture::CaptureRenderer;
use bs_capture::overlay_ui::{Backdrop, Layout, OverlayPainter, PixmapMut, Scene};
use bs_core::{AnnotationDocument, IntPoint, IntRect};
use bs_platform::{
    CaptureSurface, PlatformBundle, ScreenCapturer,
    diagnostics::{Stage, Trace},
};
use std::collections::BTreeMap;
use windows_sys::Win32::{
    Foundation::HWND, Graphics::Gdi::*, UI::WindowsAndMessaging::IsWindowVisible,
};

struct Painted {
    preview: IntRect,
    selection: IntRect,
    initial_drag: bool,
    layers: AnnotationDocument,
}

/// The frozen window border and its handles do not change when only the lens
/// moves. Retain precisely the rectangle obscured by the last lens and shadow.
struct LensPatch {
    monitor: IntRect,
    scale: f32,
    area: IntRect,
    pixels: Vec<u8>,
}

impl LensPatch {
    fn remember(&mut self, frame: &PixmapMut<'_>, area: IntRect) {
        self.area = area;
        let stride = frame.width() as usize * 4;
        self.pixels.clear();
        for y in area.y..area.bottom() {
            let start = y as usize * stride + area.x as usize * 4;
            self.pixels
                .extend_from_slice(&frame.as_ref().data()[start..start + area.width as usize * 4]);
        }
    }
}

pub struct Canvas {
    painter: OverlayPainter,
    offset: Option<(i32, i32)>,
    preview_pixels: Vec<u8>,
    // Disjoint damage in the shared DIB. Keep the original regions for GDI invalidation.
    tiles: Vec<IntRect>,
    surface: CaptureSurface,
    raw_desktop: bool,
    previous: Option<Painted>,
    pub(super) toolbar: Option<(IntRect, Layout)>,
    lens: Option<LensPatch>,
    decorations: Vec<IntRect>,
    damage: Vec<IntRect>,
    #[cfg(test)]
    composited_pixels: usize,
}
// Coordinates are relative to the physical desktop, including its negative origin.
fn matching_candidates(
    desktop: IntRect,
    targets: Option<(IntRect, Vec<IntRect>)>,
    enumerate: impl FnOnce(IntRect) -> Vec<IntRect>,
) -> Vec<IntRect> {
    match targets {
        Some((bounds, targets)) if bounds == desktop => targets,
        _ => enumerate(desktop),
    }
}

impl Canvas {
    pub(super) fn grab(trace: Trace) -> Result<(bs_platform::DesktopSnapshot, Self, Vec<IntRect>)> {
        // Collect snap targets alongside BitBlt and pixel conversion, before
        // creating the overlay. DCs and the DIB stay on the overlay thread.
        std::thread::scope(|scope| {
            let warm = std::thread::Builder::new().spawn_scoped(scope, || {
                let targets = PlatformBundle
                    .virtual_desktop_bounds()
                    .ok()
                    .map(|bounds| (bounds, bs_platform::capture_window_candidates(bounds)));
                let mut painter = OverlayPainter::default();
                if let Some(p) = bs_platform::cursor_position() {
                    let scale =
                        monitor_scale(windows_sys::Win32::Foundation::POINT { x: p.x, y: p.y });
                    let screen = monitor_bounds(IntRect::new(p.x, p.y, 1, 1), IntRect::default());
                    painter.prepare_desktop(screen, scale);
                }
                (painter, targets)
            });
            let (snapshot, surface) = CaptureSurface::desktop().map_err(|e| e.to_string())?;
            trace.step(Stage::DesktopGrab);
            let mut canvas = Self::with_surface(snapshot.bounds, surface)?;
            canvas.raw_desktop = true;
            let targets = if let Ok(worker) = warm {
                let (painter, targets) = worker.join().map_err(|_| "截图画布不可用")?;
                canvas.painter = painter;
                targets
            } else {
                None
            };
            let candidates = matching_candidates(
                snapshot.bounds,
                targets,
                bs_platform::capture_window_candidates,
            );
            trace.step(Stage::WindowCandidates);
            Ok((snapshot, canvas, candidates))
        })
    }

    pub fn new(area: IntRect) -> Result<Self> {
        let surface = CaptureSurface::blank(area.width, area.height).map_err(|e| e.to_string())?;
        Self::with_surface(area, surface)
    }

    pub(super) fn with_surface(area: IntRect, surface: CaptureSurface) -> Result<Self> {
        if surface.size() != (area.width, area.height) {
            return Err("截图画布尺寸无效".into());
        }
        Ok(Self {
            tiles: Vec::with_capacity(48),
            painter: Default::default(),
            offset: None,
            preview_pixels: Vec::new(),
            surface,
            raw_desktop: false,
            previous: None,
            toolbar: None,
            lens: None,
            decorations: Vec::with_capacity(10),
            damage: Vec::with_capacity(28),
            #[cfg(test)]
            composited_pixels: 0,
        })
    }
    pub fn sample(&self, s: &Editor) -> Option<[u8; 3]> {
        let view = s.image.source.bounds();
        let p = IntPoint::new(s.pointer.x + s.offset_x, s.pointer.y + s.offset);
        view.contains(p).then(|| {
            let pixels = s.image.source.pixels(IntRect::new(p.x, p.y, 1, 1));
            [pixels[0], pixels[1], pixels[2]]
        })
    }
    #[cfg(test)]
    pub(super) fn simulated_grab(s: &Editor) -> Self {
        let mut canvas = Self::new(s.screen).unwrap();
        let rgba = s.image.source.pixels(s.screen);
        for (dst, &[r, g, b, _]) in canvas
            .surface
            .pixels()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(rgba.as_chunks::<4>().0)
        {
            *dst = [b, g, r, 0];
        }
        canvas.raw_desktop = true;
        canvas
    }

    #[cfg(test)]
    pub(super) fn review_frame(&mut self) -> bs_platform::CapturedFrame {
        let (width, height) = self.surface.size();
        let mut rgba = self.surface.pixels().to_vec();
        swap_channels(
            &mut rgba,
            width as usize * 4,
            IntRect::new(0, 0, width, height),
        );
        bs_platform::CapturedFrame {
            width: width as u32,
            height: height as u32,
            rgba,
        }
    }
    pub(super) fn needs_full_exposure(&self, s: &Editor) -> bool {
        if !matches!(s.image.source, super::image::Source::Desktop(_)) {
            return false;
        }
        self.offset.is_none()
            || self.previous.as_ref().is_some_and(|old| {
                let selection = s.local_selection();
                // The system can deliver a move while the popup is appearing.
                // In that case the first paint already has a non-empty drag.
                (old.initial_drag && !s.dragging_selection())
                    || (old.selection.is_empty()
                        && !selection.is_empty()
                        && old.preview != selection)
            })
    }

    /// Returns whether a fresh window DC should be checked after this paint.
    pub fn paint(&mut self, hwnd: HWND, s: &Editor) -> Result<bool> {
        let expose = self.needs_full_exposure(s);
        let initial = self.offset.is_none();
        self.render(s, true)?;
        #[cfg(test)]
        let timer = std::time::Instant::now();
        self.update_surface();
        #[cfg(test)]
        super::win_overlay::frame_tests::stage("surface", timer);
        unsafe {
            if expose && IsWindowVisible(hwnd) != 0 {
                // A fast press and release can straddle two paints. Both the
                // initial popup and the first mask replacing a window preview
                // need a complete destination, even if the update region was
                // clipped. Reuse the incrementally composed surface.
                let dc = GetDC(hwnd);
                if dc.is_null() {
                    return Err("截图画布不可用".into());
                }
                let bounds = IntRect::new(0, 0, self.surface.size().0, self.surface.size().1);
                #[cfg(test)]
                let timer = std::time::Instant::now();
                let displayed = self.present(dc, bounds);
                #[cfg(test)]
                super::win_overlay::frame_tests::stage("present", timer);
                ReleaseDC(hwnd, dc);
                // Keep the initial exposure invalid until the complete surface
                // has been flushed. Do not mark a blank popup as painted.
                if displayed {
                    ValidateRect(hwnd, std::ptr::null());
                    if initial {
                        // Include the masked desktop in the first exposure check.
                        self.damage.clear();
                        self.damage.push(bounds);
                    }
                }
                return displayed
                    .then_some(true)
                    .ok_or_else(|| "截图画布绘制失败".into());
            }
            // The message loop requests an internal paint, which carries no update
            // rectangle. Merge our damage with any real window exposure.
            for &area in &self.damage {
                InvalidateRect(hwnd, &rect(area), 0);
            }
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let r = ps.rcPaint;
            let displayed = if r.right > r.left && r.bottom > r.top {
                self.present(
                    dc,
                    IntRect::new(r.left, r.top, r.right - r.left, r.bottom - r.top),
                )
            } else {
                true
            };
            EndPaint(hwnd, &ps);
            displayed
                .then_some(false)
                .ok_or_else(|| "截图画布绘制失败".into())
        }
    }

    fn present(&mut self, dc: HDC, area: IntRect) -> bool {
        let displayed = self.blit(dc, self.surface.dc(), area);
        if unsafe { GdiFlush() } != 0 {
            return displayed;
        }
        // BitBlt may have been accepted into a batch which later failed.
        self.present_dib(dc, area)
    }

    fn present_dib(&mut self, dc: HDC, area: IntRect) -> bool {
        let displayed = self.stretch(dc, area);
        unsafe { GdiFlush() != 0 && displayed }
    }

    /// Check the redirected window surface on a fresh DC after exposure.
    /// A successful GDI call can still leave the previous desktop there.
    pub(super) fn verify_exposure(&mut self, hwnd: HWND) -> Result<()> {
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return Ok(());
            }
            let dc = GetDC(hwnd);
            if dc.is_null() {
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return Ok(());
            }
            let result = self.repair_exposure(dc);
            ReleaseDC(hwnd, dc);
            result.map(|_| ())
        }
    }

    pub(super) fn repair_exposure(&mut self, dc: HDC) -> Result<bool> {
        let bounds = IntRect::new(0, 0, self.surface.size().0, self.surface.size().1);
        let Some(previous) = &self.previous else {
            return Ok(false);
        };
        let r = previous.preview;
        let probes = [
            IntPoint::new(r.x, r.y),
            IntPoint::new(bounds.width / 16, bounds.height / 16),
            IntPoint::new(bounds.width / 2, bounds.height / 2),
            IntPoint::new(bounds.width * 15 / 16, bounds.height * 15 / 16),
        ];
        // A small off-centre window may miss every fixed point. Probe the
        // largest changed area too, unless the initial frame already covers it.
        let changed = self
            .damage
            .iter()
            .max_by_key(|a| i64::from(a.width) * i64::from(a.height))
            .filter(|&&area| area != bounds)
            .map(|a| IntPoint::new(a.x + a.width / 2, a.y + a.height / 2));
        // Re-exposure must use the entire BGRA presentation cache, even
        // if the most recent update only touched a decoration.
        let data = self.surface.pixels();
        let stale = probes
            .into_iter()
            .chain(changed)
            .filter(|p| bounds.contains(*p))
            .any(|p| {
                let offset = (p.y as usize * bounds.width as usize + p.x as usize) * 4;
                let actual = unsafe { GetPixel(dc, p.x, p.y) };
                actual != CLR_INVALID
                    && actual != rgb(data[offset + 2], data[offset + 1], data[offset])
            });
        if !stale {
            return Ok(false);
        }
        // Submit the cached pixels directly instead of repeating the transfer
        // from the compatible DC. No rerender or new invalidation is needed.
        self.present_dib(dc, bounds)
            .then_some(true)
            .ok_or_else(|| "截图画布绘制失败".into())
    }

    fn blit(&mut self, dc: HDC, source: HDC, r: IntRect) -> bool {
        unsafe {
            if BitBlt(dc, r.x, r.y, r.width, r.height, source, r.x, r.y, SRCCOPY) != 0 {
                return true;
            }
        }
        self.stretch(dc, r)
    }

    fn stretch(&mut self, dc: HDC, r: IntRect) -> bool {
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.surface.size().0,
                    biHeight: -(self.surface.size().1),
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
                    let width = self.surface.size().0;
                    let height = self.surface.size().1;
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
        assert_ne!(unsafe { GdiFlush() }, 0);
    }

    #[cfg(test)]
    pub(super) fn paint_test_frame(&mut self, dc: HDC, s: &Editor, partial: bool) {
        let expose = self.offset.is_none() || self.needs_full_exposure(s);
        self.render(s, partial).unwrap();
        if partial {
            self.update_surface();
            if expose {
                assert!(self.present(dc, IntRect::new(0, 0, s.screen.width, s.screen.height)));
                return;
            }
            for i in 0..self.damage.len() {
                assert!(self.blit(dc, self.surface.dc(), self.damage[i]));
            }
        } else {
            // The original Win32 presentation path for the full repaint reference.
            let pixels = self.surface.pixels();
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            dib(dc, s.screen.width, s.screen.height, pixels);
        }
        assert_ne!(unsafe { GdiFlush() }, 0);
    }

    fn render(&mut self, s: &Editor, allow_partial: bool) -> Result<()> {
        self.toolbar = None;
        let bounds = IntRect::new(0, 0, s.screen.width, s.screen.height);
        let view = IntRect::new(s.offset_x, s.offset, s.screen.width, s.screen.height)
            .clamp_to(s.image.source.bounds());
        let changed = self.offset != Some((s.offset_x, s.offset));
        if changed {
            self.offset = Some((s.offset_x, s.offset));
            self.previous = None;
        }
        let pixels = match &s.image.source {
            super::image::Source::Desktop(snap) if view == s.image.source.bounds() => &snap.rgba,
            source => {
                if changed {
                    self.preview_pixels = source.pixels(view);
                }
                &self.preview_pixels
            }
        };
        let backdrop = Backdrop::new(s.screen, view.width as _, view.height as _, pixels)
            .map_err(|e| e.to_string())?;
        let r = s.local_selection();
        let preview = s.preview_region();
        let doc = s.preview_doc();
        let translated = s.visible_translation();
        let layout = s.paint_layout();
        let local = doc.offset_copy(-s.offset_x, -s.offset);
        let scale = s.scale();
        let mut scene = Scene {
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
                crate::view_model::tr(
                    s.english,
                    "拖动上下边缘裁剪",
                    "Drag the top or bottom edge to crop",
                )
            } else {
                &s.status
            },
            magnifier: r.is_empty() || s.dragging_selection(),
            toolbar: !r.is_empty() && !s.dragging(),
        };
        let current = Painted {
            preview: if s.pinned() { bounds } else { preview },
            selection: r,
            initial_drag: s.dragging_selection()
                && self.previous.as_ref().is_none_or(|old| old.initial_drag),
            layers: local.offset_copy(0, 0),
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
        let hover = partial
            && r.is_empty()
            && !s.dragging()
            && scene.status.is_empty()
            && scene.edit.is_none()
            && local.items().is_empty()
            && matches!(s.image.source, super::image::Source::Desktop(_));
        let lens = hover
            .then(|| OverlayPainter::lens_damage(&scene).intersect(bounds))
            .flatten();
        // GDI has been flushed before the CPU touches the DIB. Only the
        // dirty patches are temporarily RGBA; present() sees BGRA again.
        let (width, height) = self.surface.size();
        let mut target = PixmapMut::from_bytes(self.surface.pixels(), width as u32, height as u32)
            .ok_or("截图画布不可用")?;
        if let Some(area) = lens
            && let Some(patch) = &mut self.lens
            && patch.monitor == scene.screen
            && patch.scale == scale
            && self
                .previous
                .as_ref()
                .is_some_and(|old| old.preview == current.preview)
        {
            self.damage.clear();
            self.damage.extend([patch.area, area]);
            disjoint_damage(&self.damage, &mut self.tiles);
            // Reveal the old lens underlay before caching its replacement.
            // The lens rectangles may overlap, including on a stationary pointer.
            swap_channels(target.data_mut(), bounds.width as usize * 4, area);
            copy_marked(&mut target, patch.area, patch.area, &patch.pixels);
            patch.remember(&target, area);
            self.painter
                .lens_into(&mut target, &scene, |p| backdrop.sample(p));
            return Ok(());
        }
        let mask_grab = std::mem::take(&mut self.raw_desktop)
            && partial
            && view == bounds
            && local.items().is_empty()
            && matches!(s.image.source, super::image::Source::Desktop(_));
        if mask_grab {
            #[cfg(test)]
            let timer = std::time::Instant::now();
            bs_capture::overlay_ui::mask_desktop_bgra(
                target.data_mut(),
                bounds.width as usize,
                preview,
            );
            #[cfg(test)]
            super::win_overlay::frame_tests::stage("mask", timer);
            self.damage.extend_from_slice(&self.decorations);
        } else if let Some(previous) = self.previous.as_ref().filter(|_| partial) {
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
            annotation_damage(&mut self.painter, previous, &current, |area| {
                self.damage.extend(area.intersect(bounds));
            });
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
        #[cfg(test)]
        let timer = std::time::Instant::now();
        disjoint_damage(&self.damage, &mut self.tiles);
        // Annotation sampling must keep the original damage extents. Splitting
        // them at decoration edges can change the rasterizer's clipping and
        // mosaic sampling grid. The final channel conversion stays disjoint.
        let patches = if local.items().is_empty() {
            &self.tiles
        } else {
            &self.damage
        };
        for &area in patches {
            backdrop.restore_into(&mut target, area, if s.pinned() { bounds } else { preview });
            let Some(repaint) = clip.and_then(|clip| clip.intersect(area)) else {
                continue;
            };
            if let Some(frame) = translated {
                copy_marked(&mut target, repaint, r, &frame.rgba);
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
                copy_marked(&mut target, repaint, sample, &pixels);
            }
        }
        #[cfg(test)]
        super::win_overlay::frame_tests::stage("restore", timer);
        #[cfg(test)]
        let timer = std::time::Instant::now();
        if let Some(full) = s.crop_bounds {
            self.painter
                .crop_edges_into(&mut target, full, r, scene.scale);
        }
        if let Some(area) = lens {
            scene.magnifier = false;
            self.painter
                .overlay_into(&mut target, &scene, |p| backdrop.sample(p));
            let mut patch = LensPatch {
                monitor: scene.screen,
                scale,
                area,
                pixels: Vec::new(),
            };
            patch.remember(&target, area);
            self.lens = Some(patch);
            self.painter
                .lens_into(&mut target, &scene, |p| backdrop.sample(p));
        } else {
            self.lens = None;
            self.painter
                .overlay_into(&mut target, &scene, |p| backdrop.sample(p));
        }
        #[cfg(test)]
        super::win_overlay::frame_tests::stage("chrome", timer);
        if scene.toolbar {
            self.toolbar = Some((r, layout));
        }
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
        let stride = self.surface.size().0 as usize * 4;
        let pixels = self.surface.pixels();
        for &area in &self.tiles {
            swap_channels(pixels, stride, area);
        }
    }
}

// In-place RGBA/BGRA conversion must never toggle a pixel twice, even when
// a lens, handles, a selection and its decorations cover the same spot.
fn disjoint_damage(regions: &[IntRect], tiles: &mut Vec<IntRect>) {
    tiles.clear();
    for (index, &area) in regions.iter().enumerate() {
        let start = tiles.len();
        tiles.push(area);
        for &previous in &regions[..index] {
            if tiles.len() == start {
                break;
            }
            if area.intersect(previous).is_none() {
                continue;
            }
            // Only fragments of the current area need clipping. New strips
            // are already disjoint from this previous rectangle.
            for i in (start..tiles.len()).rev() {
                if let Some(covered) = tiles[i].intersect(previous) {
                    let tile = tiles.swap_remove(i);
                    tiles.extend(
                        bs_platform::compute_dim_mask_rects(tile, covered)
                            .into_iter()
                            .filter(|r| !r.is_empty()),
                    );
                }
            }
        }
    }
}

fn swap_channels(pixels: &mut [u8], stride: usize, area: IntRect) {
    let x = area.x as usize * 4;
    let width = area.width as usize * 4;
    for y in area.y as usize..area.bottom() as usize {
        let start = y * stride + x;
        for pixel in pixels[start..start + width].as_chunks_mut::<4>().0 {
            *pixel = u32::from_le_bytes(*pixel)
                .swap_bytes()
                .rotate_right(8)
                .to_le_bytes();
        }
    }
}

fn copy_marked(frame: &mut PixmapMut<'_>, area: IntRect, clip: IntRect, pixels: &[u8]) {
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
    mut add: impl FnMut(IntRect),
) {
    let layers = current.layers.items();
    if previous.layers.items().is_empty() && layers.is_empty() {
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
            for item in painted.layers.items() {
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
    if std::ptr::eq(previous.layers.items(), layers) {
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
        let by_id: BTreeMap<_, _> = other.layers.items().iter().map(|i| (i.id, i)).collect();
        for item in painted.layers.items() {
            if by_id.get(&item.id).copied() != Some(item)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_candidates_require_the_same_physical_desktop() {
        let desktop = IntRect::new(-1920, -100, 3840, 1180);
        let stale = IntRect::new(0, 0, 3840, 1180);
        let target = IntRect::new(1920, 100, 120, 90);
        assert_eq!(
            matching_candidates(desktop, Some((desktop, vec![target])), |_| panic!(
                "must not enumerate twice"
            )),
            [target]
        );
        for unavailable in [None, Some((stale, vec![stale]))] {
            assert_eq!(
                matching_candidates(desktop, unavailable, |bounds| {
                    assert_eq!(bounds, desktop);
                    vec![target]
                }),
                [target]
            );
        }
    }

    #[test]
    fn in_place_damage_covers_exactly_the_union_once() {
        let mut tiles = Vec::new();
        let mut regions = Vec::new();
        let bounds = IntRect::new(0, 0, 50, 30);
        for i in 0..48 {
            let area = IntRect::new((i * 13) % 49, (i * 17) % 29, 1 + i % 19, 1 + i % 13);
            regions.push(area.intersect(bounds).unwrap());
            disjoint_damage(&regions, &mut tiles);
            let mut counts = [0u8; 50 * 30];
            for tile in &tiles {
                assert_eq!(tile.intersect(bounds), Some(*tile));
                for y in tile.y..tile.bottom() {
                    for x in tile.x..tile.right() {
                        counts[(y * 50 + x) as usize] += 1;
                    }
                }
            }
            for (index, count) in counts.into_iter().enumerate() {
                let p = IntPoint::new(index as i32 % 50, index as i32 / 50);
                assert_eq!(
                    count,
                    u8::from(regions.iter().any(|r| r.contains(p))),
                    "{p:?}"
                );
            }
        }
    }

    #[test]
    fn surface_reorders_only_damaged_pixels_without_changing_alpha() {
        let mut canvas = Canvas::new(IntRect::new(0, 0, 259, 6)).unwrap();
        let patch = IntRect::new(1, 1, 257, 4);
        let pixels = canvas.surface.pixels();
        pixels.fill(7);
        for (i, p) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if !patch.contains(IntPoint::new((i % 259) as i32, (i / 259) as i32)) {
                continue;
            }
            let v = i as u8;
            *p = [v, v.rotate_left(2), !v, v.reverse_bits()];
        }
        let source = pixels.to_vec();
        let source = source.as_chunks::<4>().0;
        let overlap = IntRect::new(94, 2, 64, 2);
        disjoint_damage(&[overlap, patch, overlap], &mut canvas.tiles);
        canvas.update_surface();
        let pixels = canvas.surface.pixels().as_chunks::<4>().0;
        for (i, pixel) in pixels.iter().enumerate() {
            let p = IntPoint::new((i % 259) as i32, (i / 259) as i32);
            let [r, g, b, a] = source[i];
            let expected = if patch.contains(p) {
                [b, g, r, a]
            } else {
                [7; 4]
            };
            assert_eq!(*pixel, expected, "{p:?}");
        }
    }
}
