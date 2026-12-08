#[cfg(windows)]
pub use bs_capture::overlay_ui::{EMOJI, TOOLS, color};
pub use bs_capture::overlay_ui::{STROKES, Tool};
use bs_core::{AnnotationItem, AnnotationKind, AnnotationStyle, IntPoint, IntRect};
#[cfg(not(windows))]
mod slint_palette {
    use super::Tool;
    use bs_core::RgbaColor;
    pub const TOOLS: [Tool; 7] = [
        Tool::Rectangle,
        Tool::Ellipse,
        Tool::Arrow,
        Tool::Brush,
        Tool::Mosaic,
        Tool::Text,
        Tool::Emoji,
    ];
    pub const TOOL_LABELS: [&str; 7] = ["矩形", "椭圆", "箭头", "画笔", "马赛克", "文字", "表情"];
    pub const EMOJI: [&str; 5] = ["👍", "❤️", "😀", "⭐", "✅"];
    pub const COLORS: [(u8, u8, u8); 5] = [
        (246, 66, 60),
        (7, 193, 96),
        (46, 118, 230),
        (255, 255, 255),
        (29, 32, 36),
    ];
    pub fn color(i: usize) -> RgbaColor {
        let (r, g, b) = COLORS[i];
        RgbaColor { r, g, b, a: 255 }
    }
}
#[cfg(not(windows))]
pub use slint_palette::{EMOJI, TOOL_LABELS, TOOLS, color};
pub struct Gesture {
    pub tool: Tool,
    pub points: Vec<IntPoint>,
    pub style: AnnotationStyle,
    pub content: String,
}
impl Gesture {
    pub fn item(&self, id: u64) -> AnnotationItem {
        let start = self.points[0];
        let end = *self.points.last().unwrap();
        let rect = IntRect::from_points(start, end);
        let kind = match self.tool {
            Tool::Rectangle => AnnotationKind::Rectangle { rect },
            Tool::Ellipse => AnnotationKind::Ellipse { rect },
            Tool::Arrow => AnnotationKind::Arrow { start, end },
            Tool::Brush => AnnotationKind::Brush {
                points: self.points.clone(),
            },
            Tool::Mosaic => AnnotationKind::Mosaic {
                points: self.points.clone(),
                stroke_width: self.style.stroke_width * 6.,
                block_size: self.style.mosaic_block_size,
            },
            Tool::Text => AnnotationKind::Text {
                origin: start,
                text: self.content.clone(),
                font_size: self.style.font_size,
            },
            Tool::Emoji => AnnotationKind::Emoji {
                center: start,
                glyph: self.content.clone(),
                size: self.style.font_size * 1.6,
            },
        };
        AnnotationItem {
            id,
            kind,
            style: self.style,
        }
    }
}
