use super::{native::*, win_overlay::Editor};
use bs_capture::overlay_ui::{Backdrop, OverlayPainter, Pixmap, Scene};
use bs_core::{IntPoint, IntRect};
use windows_sys::Win32::{Foundation::HWND, Graphics::Gdi::*};

pub struct Canvas {
    painter: OverlayPainter,
    offset: Option<(i32, i32)>,
    backdrop: Option<Backdrop>,
    frame: Pixmap,
}
impl Canvas {
    pub fn new(area: IntRect) -> Result<Self> {
        let frame = Pixmap::new(area.width as _, area.height as _).ok_or("截图画布不可用")?;
        Ok(Self {
            frame,
            painter: Default::default(),
            offset: None,
            backdrop: None,
        })
    }
    pub fn sample(&self, p: IntPoint) -> Option<[u8; 3]> {
        self.backdrop.as_ref()?.sample(p)
    }
    #[cfg(test)]
    pub(super) fn review_frame(&self) -> bs_platform::CapturedFrame {
        let mut rgba = self.frame.data().to_vec();
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        bs_platform::CapturedFrame {
            width: self.frame.width(),
            height: self.frame.height(),
            rgba,
        }
    }
    pub fn paint(&mut self, hwnd: HWND, s: &Editor) -> Result<()> {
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
        }
        let backdrop = self.backdrop.as_ref().ok_or("截图画布不可用")?;
        let r = s.local_selection();
        let preview = s.preview_region();
        let doc = s.preview_doc();
        let marked = if let Some(frame) = s.visible_translation() {
            backdrop.clip(r).map(|clip| {
                let x = (clip.x - r.x) as usize * 4;
                let bytes = clip.width as usize * 4;
                frame
                    .rgba
                    .chunks_exact(frame.width as usize * 4)
                    .skip((clip.y - r.y) as usize)
                    .take(clip.height as usize)
                    .flat_map(|row| row[x..x + bytes].iter().copied())
                    .collect()
            })
        } else {
            backdrop
                .clip(r)
                .filter(|_| !doc.items().is_empty())
                .map(|clip| {
                    s.image.source.preview(
                        IntRect::new(
                            clip.x + s.offset_x,
                            clip.y + s.offset,
                            clip.width,
                            clip.height,
                        ),
                        &doc,
                    )
                })
                .transpose()?
        };
        if s.pinned() {
            backdrop
                .compose(&mut self.frame, s.screen, None)
                .map_err(|e| e.to_string())?;
            if let Some(marked) = marked {
                for (y, row) in marked.chunks_exact(r.width as usize * 4).enumerate() {
                    let start = ((r.y as usize + y) * s.screen.width as usize + r.x as usize) * 4;
                    self.frame.data_mut()[start..start + row.len()].copy_from_slice(row);
                }
            }
        } else {
            backdrop
                .compose(&mut self.frame, preview, marked.as_deref())
                .map_err(|e| e.to_string())?;
        }
        let layout = s.toolbar();
        if let Some(full) = s.crop_bounds {
            self.painter.crop_edges(&mut self.frame, full, r, s.scale());
        }
        let local = doc.offset_copy(-s.offset_x, -s.offset);
        let scene = Scene {
            screen: s.monitor(),
            region: preview,
            screen_pointer: s.screen_pointer(),
            scale: s.scale(),
            pointer: s.pointer,
            layout: &layout,
            tool: s.tool,
            style: s.style,
            emoji: s.emoji,
            selected: local.items().iter().find(|i| Some(i.id) == s.selected),
            edit: s.edit_box,
            status: if s.status.is_empty() && s.crop_bounds.is_some() {
                "拖动上下边缘裁剪"
            } else {
                &s.status
            },
            magnifier: r.is_empty() || s.dragging_selection(),
            toolbar: !r.is_empty() && !s.dragging(),
        };
        self.painter
            .overlay(&mut self.frame, &scene, |p| backdrop.sample(p));
        for p in self.frame.data_mut().as_chunks_mut::<4>().0 {
            p.swap(0, 2)
        }
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            dib(dc, s.screen.width, s.screen.height, self.frame.data());
            EndPaint(hwnd, &ps);
        }
        Ok(())
    }
}
