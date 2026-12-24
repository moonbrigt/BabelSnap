use super::{
    Mode, Result,
    annotations::{self, EMOJI, Gesture, STROKES, TOOLS, Tool},
    coordinator::{Output, SessionLease},
    image::{self, SelectionImage, Source},
};
use crate::{CaptureOverlay, I18n, PinWindow, view_model};
use bs_core::{AnnotationStyle, IntPoint, IntRect};
use bs_platform::CapturedFrame;
use slint::{ComponentHandle, SharedString};
use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

struct Editor {
    image: SelectionImage,
    start: Option<IntPoint>,
    gesture: Option<Gesture>,
    next_id: u64,
    last_preview: Instant,
}
impl Editor {
    fn region(&self, ui: &CaptureOverlay) {
        let r = self.image.rect;
        let b = self.image.source.bounds();
        ui.set_sx(r.x as f32 / b.width as f32);
        ui.set_sy(r.y as f32 / b.height as f32);
        ui.set_sw(r.width as f32 / b.width as f32);
        ui.set_sh(r.height as f32 / b.height as f32);
    }
    fn preview(&mut self, ui: &CaptureOverlay) -> Result<()> {
        let r = self.image.rect;
        if r.is_empty() {
            return Ok(());
        }
        let mut doc = self.image.document.offset_copy(0, 0);
        if let Some(g) = &self.gesture {
            doc.push_gesture(g.item(self.next_id));
        }
        let rgba = self.image.source.preview(r, &doc)?;
        ui.set_marked(image::display(&CapturedFrame {
            width: r.width as _,
            height: r.height as _,
            rgba,
        }));
        self.last_preview = Instant::now();
        Ok(())
    }
    fn pointer(&mut self, ui: &CaptureOverlay, phase: i32, x: f32, y: f32) -> Result<()> {
        let b = self.image.source.bounds();
        let p = IntPoint::new(
            (x.clamp(0., 1.) * b.width as f32).round() as _,
            (y.clamp(0., 1.) * b.height as f32).round() as _,
        );
        if phase == 0 {
            if let Some(&tool) = TOOLS.get(ui.get_tool() as usize) {
                if !self.image.rect.contains(p) {
                    return Ok(());
                }
                let content = match tool {
                    Tool::Emoji => ui.get_emoji(),
                    Tool::Text => ui.get_content(),
                    _ => SharedString::default(),
                };
                if matches!(tool, Tool::Text | Tool::Emoji) && content.is_empty() {
                    ui.set_error(
                        view_model::tr(
                            ui.global::<I18n>().get_english(),
                            "请先输入文字或选择表情",
                            "Enter text or choose an emoji first.",
                        )
                        .into(),
                    );
                    return Ok(());
                }
                self.gesture = Some(Gesture {
                    tool,
                    points: vec![p],
                    style: AnnotationStyle {
                        color: annotations::color(ui.get_color_index() as usize),
                        stroke_width: STROKES[ui.get_stroke_index() as usize],
                        font_size: if tool == Tool::Text {
                            annotations::FONT_SIZES[ui.get_font_size_index() as usize]
                        } else {
                            AnnotationStyle::default().font_size
                        },
                        ..Default::default()
                    },
                    content: content.to_string(),
                });
            } else {
                self.image.document = Default::default();
                self.image.rect = IntRect::from_points(p, p);
                ui.set_can_undo(false);
                ui.set_marked(Default::default());
                self.region(ui);
            }
            self.start = Some(p);
            ui.set_error("".into());
            return Ok(());
        }
        let Some(start) = self.start else {
            return Ok(());
        };
        if let Some(g) = &mut self.gesture {
            let r = self.image.rect;
            let end = IntPoint::new(
                p.x.clamp(r.x, r.right() - 1),
                p.y.clamp(r.y, r.bottom() - 1),
            );
            if g.points.last() != Some(&end) {
                g.points.push(end);
            }
            if phase == 2 {
                self.image.document.push_gesture(g.item(self.next_id));
                self.next_id += 1;
                self.gesture = None;
                ui.set_can_undo(!self.image.document.items().is_empty());
            }
            if phase == 2 || self.last_preview.elapsed() >= Duration::from_millis(32) {
                self.preview(ui)?;
            }
        } else {
            self.image.rect = IntRect::from_points(start, p);
            self.region(ui);
        }
        if phase == 2 {
            self.start = None;
        }
        Ok(())
    }
}

async fn edit(source: Source, mode: Mode, english: bool) -> Result<Option<(i32, SelectionImage)>> {
    let ui = CaptureOverlay::new().map_err(|e| e.to_string())?;
    ui.global::<I18n>().set_english(english);
    let bounds = source.bounds();
    let pinned = matches!(source, Source::Pinned(_));
    let rgba = match &source {
        Source::Desktop(d) => &d.rgba,
        Source::Pinned(f) => &f.rgba,
        #[cfg(test)]
        Source::Scroll(_) => return Err("截图编辑器不支持滚动会话".into()),
    };
    ui.set_desktop(slint::Image::from_rgba8(
        slint::SharedPixelBuffer::clone_from_slice(rgba, bounds.width as _, bounds.height as _),
    ));
    ui.set_aspect(bounds.width as f32 / bounds.height as f32);
    ui.set_pinned(pinned);
    ui.set_one_step(mode != Mode::Normal);
    ui.set_tools(view_model::list(
        TOOLS.map(|tool| SharedString::from(tool.label(english))),
    ));
    ui.set_glyphs(view_model::list(EMOJI.map(SharedString::from)));
    ui.set_emoji(EMOJI[0].into());
    if pinned {
        ui.set_tool(0);
    }
    let editor = Rc::new(RefCell::new(Some(Editor {
        image: SelectionImage {
            rect: if pinned { bounds } else { Default::default() },
            source,
            document: Default::default(),
        },
        start: None,
        gesture: None,
        next_id: 1,
        last_preview: Instant::now(),
    })));
    editor.borrow().as_ref().unwrap().region(&ui);
    let state = editor.clone();
    let weak = ui.as_weak();
    ui.on_pointer(move |phase, x, y| {
        if let Some(ui) = weak.upgrade()
            && let Some(state) = state.borrow_mut().as_mut()
        {
            if let Err(e) = state.pointer(&ui, phase, x, y) {
                ui.set_error(e.into());
            } else if phase == 2 && mode != Mode::Normal && !state.image.rect.is_empty() {
                ui.invoke_finish(5);
            }
        }
    });
    let weak = ui.as_weak();
    let state = editor.clone();
    ui.on_undo(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut slot = state.borrow_mut();
        let Some(state) = slot.as_mut() else {
            return;
        };
        state.image.document.undo();
        ui.set_can_undo(!state.image.document.items().is_empty());
        if let Err(e) = state.preview(&ui) {
            ui.set_error(e.into());
        }
    });
    let (tx, rx) = oneshot::channel();
    let tx = RefCell::new(Some(tx));
    ui.on_finish(move |action| {
        if let Some(tx) = tx.borrow_mut().take() {
            let _ = tx.send(action);
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_finish(-1);
        }
        slint::CloseRequestResponse::HideWindow
    });
    ui.window().set_fullscreen(!pinned);
    ui.show().map_err(|e| e.to_string())?;
    let action = rx.await.unwrap_or(-1);
    ui.hide().map_err(|e| e.to_string())?;
    drop(ui);
    if action < 0 {
        return Ok(None);
    }
    let state = editor.borrow_mut().take().ok_or("截图编辑器已关闭")?;
    Ok(Some((action, state.image)))
}

pub(super) async fn capture(
    source: Source,
    directory: &Path,
    mode: Mode,
    english: bool,
) -> Result<Output> {
    let Some((action, mut selected)) = edit(source, mode, english).await? else {
        return Ok(Output::Cancelled);
    };
    let origin = match &selected.source {
        Source::Desktop(desktop) => IntPoint::new(desktop.bounds.x, desktop.bounds.y),
        _ => IntPoint::default(),
    };
    let bounds = IntRect::new(
        origin.x + selected.rect.x,
        origin.y + selected.rect.y,
        selected.rect.width,
        selected.rect.height,
    );
    Ok(match action {
        0 => {
            image::copy(&selected.materialize()?)?;
            Output::Notice(view_model::tr(english, "已复制截图", "Screenshot copied").into())
        }
        1 => Output::Notice(format!(
            "{} {}",
            view_model::tr(english, "已保存到", "Saved to"),
            image::save(directory, |out| selected.write(out))?.display()
        )),
        2 => Output::Pin {
            frame: selected.materialize()?,
            translated: None,
            origin: IntPoint::new(bounds.x, bounds.y),
        },
        3 | 4 => {
            let frame = selected.materialize()?;
            if action == 3 {
                Output::Ocr(frame)
            } else {
                Output::Translate(frame)
            }
        }
        5 => Output::SilentOcr(
            selected.materialize()?,
            bounds,
            super::silent_ocr::ConfirmedClipboard::capture(),
        ),
        _ => Output::Cancelled,
    })
}
pub(super) fn bind_pin_editor(ui: &PinWindow, frame: Rc<RefCell<Arc<CapturedFrame>>>) {
    let weak = ui.as_weak();
    ui.on_edit(move || {
        let Some(ui) = weak.upgrade() else { return };
        let english = ui.global::<I18n>().get_english();
        let Some(lease) = SessionLease::acquire() else {
            return;
        };
        let source = Source::Pinned(frame.borrow().clone());
        let frame = frame.clone();
        let weak = weak.clone();
        let _ = slint::spawn_local(async move {
            let result = edit(source, Mode::Normal, english)
                .await
                .and_then(|selected| selected.map(|(_, image)| image.materialize()).transpose());
            if let Some(ui) = weak.upgrade() {
                match result {
                    Ok(Some(image)) => {
                        ui.set_photo(image::display(&image));
                        frame.replace(Arc::new(image));
                    }
                    Err(e) => ui.set_message(e.into()),
                    _ => {}
                }
            }
            drop(lease);
        });
    });
}
