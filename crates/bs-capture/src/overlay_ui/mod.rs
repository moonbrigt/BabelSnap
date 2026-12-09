//! Physical-pixel layout shared by the Win32 host and raster previews.
mod backdrop;
pub use backdrop::Backdrop;
mod icons;
mod paint;
pub mod palette;
#[cfg(test)]
mod review;
mod scroll;
use bs_core::{AnnotationItem, AnnotationKind, ArrowEndpoint, IntPoint, IntRect, ResizeHandle};
pub use paint::{OverlayPainter, Pixmap, Scene};
pub use scroll::{ScrollBar, ScrollButton, scroll_hint, scroll_preview};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Rectangle,
    Ellipse,
    Emoji,
    Arrow,
    Brush,
    Mosaic,
    Text,
}
pub const TOOLS: [Tool; 7] = [
    Tool::Rectangle,
    Tool::Ellipse,
    Tool::Emoji,
    Tool::Arrow,
    Tool::Brush,
    Tool::Mosaic,
    Tool::Text,
];
pub const TOOL_LABELS: [&str; 7] = ["矩形", "椭圆", "表情", "箭头", "画笔", "马赛克", "文字"];
pub const EMOJI: [&str; 18] = [
    "😀", "😂", "😊", "😍", "😎", "🤔", "😮", "😢", "😡", "🥳", "👍", "👏", "🙏", "💪", "❤️", "⭐",
    "🔥", "✅",
];
const EMOJI_NAMES: [&str; 18] = [
    "微笑", "笑哭", "开心", "喜爱", "酷", "思考", "惊讶", "难过", "生气", "庆祝", "赞", "鼓掌",
    "感谢", "加油", "爱心", "星星", "火焰", "完成",
];
pub const COLORS: [(u8, u8, u8); 6] = [
    (250, 81, 81),
    (255, 190, 0),
    (7, 193, 96),
    (16, 174, 255),
    (51, 51, 51),
    (255, 255, 255),
];
const COLOR_NAMES: [&str; 6] = ["红色", "黄色", "绿色", "蓝色", "深灰色", "白色"];
pub const STROKES: [f32; 3] = [2., 4., 8.];
pub fn dark_input_background(c: bs_core::RgbaColor) -> bool {
    u32::from(c.r) * 299 + u32::from(c.g) * 587 + u32::from(c.b) * 114 > 146000
}
pub fn color(i: usize) -> bs_core::RgbaColor {
    let (r, g, b) = COLORS[i];
    bs_core::RgbaColor { r, g, b, a: 255 }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Scroll,
    Copy,
    Save,
    Pin,
    SilentOcr,
    Ocr,
    Translate,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Desktop,
    Pinned,
    Scroll,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Tool(Tool),
    Action(Action),
    Undo,
    Cancel,
    Stroke(usize),
    Fill,
    Color(usize),
    Emoji(usize),
}
#[derive(Clone, Copy)]
pub struct Cell {
    pub area: IntRect,
    pub button: Button,
    pub enabled: bool,
    pub label: &'static str,
}
#[derive(Clone, Copy)]
pub struct Options {
    pub source: SourceKind,
    pub tool: Option<Tool>,
    pub can_undo: bool,
    pub marked: bool,
    pub filled: bool,
}
#[derive(Default)]
pub struct Layout {
    pub cells: Vec<Cell>,
    pub translation_active: bool,
    pub editor: bool,
    pub main: IntRect,
    pub secondary: IntRect,
    separators: Vec<IntRect>,
}
pub fn px(value: f32, scale: f32) -> i32 {
    (value * scale).round() as i32
}
fn fit(start: i32, length: i32, min: i32, max: i32) -> i32 {
    start.clamp(min, (max - length).max(min))
}
impl Layout {
    pub fn translation_state(
        &mut self,
        pending: bool,
        translated: bool,
        cached: bool,
        waiting: bool,
    ) {
        self.translation_active = pending || translated;
        for c in &mut self.cells {
            if pending || waiting {
                c.enabled = c.button == Button::Cancel;
            } else if translated {
                c.enabled &= matches!(
                    c.button,
                    Button::Cancel
                        | Button::Action(
                            Action::Copy
                                | Action::Save
                                | Action::Pin
                                | Action::Ocr
                                | Action::Translate
                        )
                );
            }
            if c.button == Button::Action(Action::Translate) {
                if translated {
                    c.label = "查看原文";
                } else if cached {
                    c.label = "查看译图";
                }
            }
        }
    }
    /// Anchor editor messages below both tool rows, including a wrapped style palette.
    fn status_area(
        &self,
        screen: IntRect,
        width: i32,
        scale: f32,
        tooltip: Option<IntRect>,
    ) -> Option<IntRect> {
        let top = if self.editor {
            self.main.bottom().max(self.secondary.bottom())
        } else {
            screen.y
        };
        let gap = px(8., scale);
        let mut area = IntRect::new(
            screen.x + (screen.width - width) / 2,
            top + gap,
            width,
            px(28., scale),
        );
        if let Some(tip) = tooltip.filter(|tip| tip.intersect(area).is_some()) {
            area.y = tip.bottom() + gap;
        }
        (area.bottom() <= screen.bottom()).then_some(area)
    }

    pub fn hit(&self, p: IntPoint) -> Option<&Cell> {
        self.cells.iter().find(|c| c.area.contains(p))
    }
    pub fn contains(&self, p: IntPoint) -> bool {
        self.main.contains(p) || self.secondary.contains(p)
    }
    pub fn new(region: IntRect, screen: IntRect, scale: f32, o: Options) -> Self {
        if region.is_empty() {
            return Self::default();
        }
        use self::Action as A;
        use Button::*;
        let d = |n: i32| px(n as f32, scale);
        let mut main: Vec<_> = TOOLS
            .into_iter()
            .zip(TOOL_LABELS)
            .map(|(t, label)| (Tool(t), label, true, 0))
            .collect();
        if o.source != SourceKind::Pinned {
            main.extend([
                (Action(A::Translate), "翻译", true, 1),
                (Action(A::Ocr), "提取文字", true, 1),
            ]);
            if o.source == SourceKind::Desktop {
                main.push((
                    Action(A::Scroll),
                    if o.marked {
                        "请先撤销标注再长截图"
                    } else {
                        "长截图"
                    },
                    !o.marked,
                    1,
                ));
            }
        }
        main.push((Undo, "撤销 (Ctrl+Z)", o.can_undo, 2));
        if o.source == SourceKind::Pinned {
            main.push((Action(A::Save), "保存", true, 2));
        } else {
            main.extend([
                (Action(A::Save), "保存", true, 2),
                (Action(A::Pin), "钉图 (Ctrl+T)", true, 2),
            ]);
        }
        main.extend([
            (Cancel, "取消", true, 2),
            (
                Action(A::Copy),
                if o.source == SourceKind::Pinned {
                    "应用"
                } else {
                    "完成 / 复制"
                },
                true,
                2,
            ),
        ]);
        let mut layout = Self::default();
        let mut secondary = Vec::new();
        if let Some(t) = o.tool {
            if t == self::Tool::Emoji {
                secondary.extend(
                    EMOJI_NAMES
                        .iter()
                        .enumerate()
                        .map(|(i, &s)| (Emoji(i), s, true, 0)),
                );
            } else {
                secondary.extend(
                    ["小", "中", "大"]
                        .into_iter()
                        .enumerate()
                        .map(|(i, s)| (Stroke(i), s, true, 0)),
                );
                if matches!(t, self::Tool::Rectangle | self::Tool::Ellipse) {
                    secondary.push((
                        Fill,
                        if o.filled {
                            "切换为空心"
                        } else {
                            "切换为实心"
                        },
                        true,
                        0,
                    ))
                }
                if t != self::Tool::Mosaic {
                    secondary.extend(
                        COLOR_NAMES
                            .iter()
                            .enumerate()
                            .map(|(i, &s)| (Color(i), s, true, 1)),
                    );
                }
            }
        }
        let mut panel = |entries: Vec<(Button, &'static str, bool, u8)>, emoji: bool| {
            let start = layout.cells.len();
            let sep = layout.separators.len();
            let pad = d(4);
            let height = d(33).max(1);
            // Compress a single row before wrapping; keep each hit target usable.
            let groups = entries
                .windows(2)
                .filter(|pair| pair[0].3 != pair[1].3)
                .count() as i32;
            let available = screen.width - 2 * pad - groups * d(9);
            let width_limit = if o.source == SourceKind::Pinned {
                screen.width - d(16)
            } else {
                screen.width
            };
            let cell_width =
                (available / (entries.len() as i32).max(1)).clamp(d(32).max(1), d(39).max(1));
            let top = if emoji { d(31) } else { pad };
            let (mut x, mut y, mut width) = (pad, top, 0);
            let mut group = 0;
            for (i, (button, label, enabled, g)) in entries.into_iter().enumerate() {
                let button_width = if o.source == SourceKind::Pinned
                    && matches!(button, Cancel | Action(A::Copy))
                {
                    d(60)
                } else {
                    cell_width
                };
                let gap = if g != group { d(9) } else { 0 };
                if i > 0 && ((emoji && i % 6 == 0) || x + gap + button_width + pad > width_limit) {
                    x = pad;
                    y += height
                } else if gap > 0 {
                    layout
                        .separators
                        .push(IntRect::new(x + gap / 2, y, d(1).max(1), height));
                    x += gap;
                }
                group = g;
                layout.cells.push(Cell {
                    button,
                    label,
                    enabled,
                    area: IntRect::new(x, y, button_width, height),
                });
                x += button_width;
                width = width.max(x + pad);
            }
            (
                start..layout.cells.len(),
                sep..layout.separators.len(),
                width,
                if width == 0 { 0 } else { y + height + pad },
            )
        };
        let m = panel(main, false);
        let s = panel(secondary, o.tool == Some(self::Tool::Emoji));
        let gap = if s.3 > 0 { d(6) } else { 0 };
        let height = m.3 + gap + s.3;
        let below = region.bottom() + d(8);
        let above = region.y - d(8) - height;
        let reverse = below + height > screen.bottom() && above >= screen.y;
        let top = if reverse {
            above
        } else {
            fit(below, height, screen.y, screen.bottom())
        };
        let sy = if reverse { top } else { top + m.3 + gap };
        let my = if reverse { top + s.3 + gap } else { top };
        let right = fit(region.right() - m.2, m.2, screen.x, screen.right()) + m.2;
        for ((cells, seps, w, h), y, primary) in [(m, my, true), (s, sy, false)] {
            let x = fit(right - w, w, screen.x, screen.right());
            for c in &mut layout.cells[cells] {
                c.area.x += x;
                c.area.y += y;
            }
            for r in &mut layout.separators[seps] {
                r.x += x;
                r.y += y;
            }
            let r = IntRect::new(x, y, w, h);
            if primary {
                layout.main = r
            } else {
                layout.secondary = r
            }
        }
        if o.source == SourceKind::Pinned {
            layout.editor = true;
            let old_main = layout.main;
            let old_styles = layout.secondary;
            let position = |r: &mut IntRect, main: bool| {
                let from = if main { old_main } else { old_styles };
                r.x += screen.x + d(8) - from.x;
                r.y += screen.y + if main { d(4) } else { d(8) + old_main.height } - from.y;
            };
            for c in &mut layout.cells {
                let main = old_main.contains(IntPoint::new(c.area.x, c.area.y));
                position(&mut c.area, main);
                if matches!(c.button, Cancel | Action(A::Copy)) {
                    if old_main.height == d(33) + 2 * d(4) {
                        // Preserve spacing even when the editor is barely wide enough for one row.
                        c.area.x = c
                            .area
                            .x
                            .max(screen.right() - d(if c.button == Cancel { 140 } else { 74 }));
                    }
                    c.label = if c.button == Cancel {
                        "取消"
                    } else {
                        "完成"
                    };
                }
            }
            for sep in &mut layout.separators {
                let main = old_main.contains(IntPoint::new(sep.x, sep.y));
                position(sep, main);
            }
            layout.main = IntRect::new(screen.x, screen.y, screen.width, old_main.height + d(8));
            position(&mut layout.secondary, false);
        }
        layout
    }
}
pub fn handles(r: IntRect) -> [(IntPoint, ResizeHandle); 8] {
    use ResizeHandle::*;
    let (x, y, m, n, b, e) = (
        r.x,
        r.y,
        r.x + r.width / 2,
        r.y + r.height / 2,
        r.right(),
        r.bottom(),
    );
    [
        (x, y, TopLeft),
        (m, y, Top),
        (b, y, TopRight),
        (b, n, Right),
        (b, e, BottomRight),
        (m, e, Bottom),
        (x, e, BottomLeft),
        (x, n, Left),
    ]
    .map(|(x, y, h)| (IntPoint::new(x, y), h))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditHandle {
    Box(ResizeHandle),
    Endpoint(ArrowEndpoint),
}
pub fn item_handles(item: &AnnotationItem) -> Vec<(IntPoint, EditHandle)> {
    match &item.kind {
        AnnotationKind::Arrow { start, end } => vec![
            (*start, EditHandle::Endpoint(ArrowEndpoint::Start)),
            (*end, EditHandle::Endpoint(ArrowEndpoint::End)),
        ],
        AnnotationKind::Emoji { .. } => handles(item.bounds())
            .into_iter()
            .step_by(2)
            .map(|(p, h)| (p, EditHandle::Box(h)))
            .collect(),
        AnnotationKind::Rectangle { .. }
        | AnnotationKind::Ellipse { .. }
        | AnnotationKind::Text { .. }
        | AnnotationKind::LaidOutText { .. } => handles(item.bounds())
            .into_iter()
            .map(|(p, h)| (p, EditHandle::Box(h)))
            .collect(),
        _ => vec![],
    }
}
