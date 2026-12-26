//! Physical-pixel layout shared by the Win32 host and raster previews.
mod backdrop;
mod commands;
pub use backdrop::{Backdrop, mask_desktop_bgra};
pub use commands::{COMMANDS, Group, OverlayOp, command_index};
mod icons;
mod paint;
pub mod palette;
#[cfg(test)]
mod review;
mod scroll;
use bs_core::{AnnotationItem, AnnotationKind, ArrowEndpoint, IntPoint, IntRect, ResizeHandle};
pub use paint::{OverlayPainter, Pixmap, PixmapMut, Scene};
pub use scroll::{ScrollBar, ScrollButton, ScrollPreviewCache, scroll_hint, scroll_preview};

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
const TOOLS_EN: [&str; 7] = [
    "Rectangle",
    "Ellipse",
    "Emoji",
    "Arrow",
    "Brush",
    "Mosaic",
    "Text",
];
impl Tool {
    pub fn label(self, english: bool) -> &'static str {
        let index = TOOLS
            .iter()
            .position(|&tool| tool == self)
            .expect("all tools have a label");
        if english {
            TOOLS_EN[index]
        } else {
            TOOL_LABELS[index]
        }
    }
}
pub const EMOJI: [&str; 18] = [
    "😀", "😂", "😊", "😍", "😎", "🤔", "😮", "😢", "😡", "🥳", "👍", "👏", "🙏", "💪", "❤️", "⭐",
    "🔥", "✅",
];
const EMOJI_NAMES: [&str; 18] = [
    "微笑", "笑哭", "开心", "喜爱", "酷", "思考", "惊讶", "难过", "生气", "庆祝", "赞", "鼓掌",
    "感谢", "加油", "爱心", "星星", "火焰", "完成",
];
const EMOJI_NAMES_EN: [&str; 18] = [
    "Smile",
    "Tears of joy",
    "Happy",
    "Love",
    "Cool",
    "Thinking",
    "Surprised",
    "Sad",
    "Angry",
    "Celebrate",
    "Thumbs up",
    "Applause",
    "Thanks",
    "Strength",
    "Heart",
    "Star",
    "Fire",
    "Done",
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
const COLOR_NAMES_EN: [&str; 6] = ["Red", "Yellow", "Green", "Blue", "Dark gray", "White"];
pub const STROKES: [f32; 5] = [1., 2., 4., 8., 12.];
pub const FONT_SIZES: [f32; STROKES.len()] = [14., 18., 22., 30., 38.];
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
    english: bool,
    pub shortcut_labels: Option<std::sync::Arc<[String]>>,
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
    pub fn shortcut(&self, op: OverlayOp) -> &str {
        let Some(i) = COMMANDS.iter().position(|c| c.op == op) else {
            return "";
        };
        self.shortcut_labels
            .as_deref()
            .and_then(|labels| labels.get(i))
            .map_or(COMMANDS[i].default, String::as_str)
    }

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
                    c.label = if self.english {
                        "Show original"
                    } else {
                        "查看原图"
                    };
                } else if cached {
                    c.label = if self.english {
                        "Show translation"
                    } else {
                        "查看译图"
                    };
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
        if screen.is_empty() {
            return None;
        }
        let width = width.min(screen.width);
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
        // Moving below one obstacle can put the message on the next toolbar row.
        let mut obstacles = [self.main, self.secondary, tooltip.unwrap_or_default()];
        obstacles.sort_unstable_by_key(|r| r.y);
        for obstacle in obstacles {
            if area.intersect(obstacle).is_some() {
                area.y = obstacle.bottom() + gap;
            }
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
        Self::localized(region, screen, scale, o, false)
    }

    pub fn empty(english: bool) -> Self {
        Self {
            english,
            ..Self::default()
        }
    }

    pub fn localized(
        region: IntRect,
        screen: IntRect,
        scale: f32,
        o: Options,
        english: bool,
    ) -> Self {
        if region.is_empty() {
            return Self::empty(english);
        }
        let tr = |zh, en| if english { en } else { zh };
        use self::Action as A;
        use Button::*;
        let d = |n: i32| px(n as f32, scale);
        let entry = |button, group| (button, commands::title(button, english), true, group);
        let mut main: Vec<_> = TOOLS.into_iter().map(|t| entry(Tool(t), 0)).collect();
        if o.source != SourceKind::Pinned {
            main.extend([entry(Action(A::Translate), 1), entry(Action(A::Ocr), 1)]);
            if o.source == SourceKind::Desktop {
                main.push((
                    Action(A::Scroll),
                    if o.marked {
                        tr("请先撤销标注再长截图", "Undo annotations to scroll capture")
                    } else {
                        commands::title(Action(A::Scroll), english)
                    },
                    !o.marked,
                    1,
                ));
            }
        }
        main.push((Undo, commands::title(Undo, english), o.can_undo, 2));
        main.push(entry(Action(A::Save), 2));
        if o.source != SourceKind::Pinned {
            main.push(entry(Action(A::Pin), 2));
        }
        main.extend([
            entry(Cancel, 2),
            (
                Action(A::Copy),
                if o.source == SourceKind::Pinned {
                    tr("完成", "Done")
                } else {
                    commands::title(Action(A::Copy), english)
                },
                true,
                2,
            ),
        ]);
        let mut layout = Self {
            english,
            ..Default::default()
        };
        let mut secondary = Vec::new();
        if let Some(t) = o.tool {
            if t == self::Tool::Emoji {
                secondary.extend(
                    (if english { EMOJI_NAMES_EN } else { EMOJI_NAMES })
                        .iter()
                        .enumerate()
                        .map(|(i, &s)| (Emoji(i), s, true, 0)),
                );
            } else {
                let labels = [
                    tr("极细", "Extra thin"),
                    tr("小", "Small"),
                    tr("中", "Medium"),
                    tr("大", "Large"),
                    tr("特大", "Extra large"),
                ];
                secondary.extend((0..STROKES.len()).map(|i| (Stroke(i), labels[i], true, 0)));
                if matches!(t, self::Tool::Rectangle | self::Tool::Ellipse) {
                    secondary.push((
                        Fill,
                        if o.filled {
                            tr("切换为空心", "Outline only")
                        } else {
                            tr("切换为实心", "Fill shape")
                        },
                        true,
                        0,
                    ))
                }
                if t != self::Tool::Mosaic {
                    secondary.extend(
                        (if english { COLOR_NAMES_EN } else { COLOR_NAMES })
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
        // A tall narrow selection may leave room only to the left or right.
        // Align both rows to the same edge and reserve the wider row.
        let widest = m.2.max(s.2);
        let right = if below + height > screen.bottom()
            && !reverse
            && o.source != SourceKind::Pinned
            && region.right() + d(8) + widest <= screen.right()
        {
            region.right() + d(8) + widest
        } else if below + height > screen.bottom()
            && !reverse
            && o.source != SourceKind::Pinned
            && region.x - d(8) - widest >= screen.x
        {
            region.x - d(8)
        } else {
            fit(region.right() - m.2, m.2, screen.x, screen.right()) + m.2
        };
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
                        tr("取消", "Cancel")
                    } else {
                        tr("完成", "Done")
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
