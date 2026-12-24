use super::{
    Action, Button, COLOR_NAMES, COLOR_NAMES_EN, EMOJI_NAMES, EMOJI_NAMES_EN, TOOL_LABELS, TOOLS,
    TOOLS_EN,
};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayOp {
    Button(Button),
    Redo,
    Delete,
    PickColor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Output,
    Annotate,
    Edit,
}

pub struct CommandInfo {
    pub id: &'static str,
    pub op: OverlayOp,
    pub group: Group,
    title: [&'static str; 2],
    pub default: &'static str,
    pub alias: &'static str,
}

impl CommandInfo {
    pub fn title(&self, english: bool) -> &'static str {
        self.title[usize::from(english)]
    }

    pub fn style_option(&self) -> bool {
        matches!(
            self.op,
            OverlayOp::Button(Button::Stroke(_) | Button::Emoji(_) | Button::Color(_))
        )
    }
}

/// Stable IDs survive reordering and language changes. The toolbar uses this same
/// list for labels and bindings. Secondary choices only exist for applicable tools.
pub static COMMANDS: LazyLock<Vec<CommandInfo>> = LazyLock::new(|| {
    use Action::*;
    use Group::*;
    use OverlayOp::Button as Press;
    let mut commands = Vec::new();
    let mut add = |id, op, group, zh, en, default, alias| {
        commands.push(CommandInfo {
            id,
            op,
            group,
            title: [zh, en],
            default,
            alias,
        });
    };
    for (id, action, zh, en, key) in [
        ("translate", Translate, "翻译图片", "Translate image", ""),
        ("ocr", Ocr, "提取文字", "Extract text", ""),
        ("scroll", Scroll, "长截图", "Scroll capture", ""),
        ("pin", Pin, "钉图", "Pin", "Ctrl+T"),
        ("copy", Copy, "复制", "Copy", "Ctrl+C"),
        ("save", Save, "另存为", "Save as", "Ctrl+S"),
    ] {
        add(
            id,
            Press(Button::Action(action)),
            Output,
            zh,
            en,
            key,
            if action == Copy { "Enter" } else { "" },
        );
    }
    let tools = [
        ("rectangle", "1"),
        ("ellipse", "2"),
        ("emoji", "3"),
        ("arrow", "4"),
        ("brush", "5"),
        ("mosaic", "6"),
        ("text", "7"),
    ];
    for (i, (id, key)) in tools.into_iter().enumerate() {
        add(
            id,
            Press(Button::Tool(TOOLS[i])),
            Annotate,
            TOOL_LABELS[i],
            TOOLS_EN[i],
            key,
            "",
        );
    }
    add(
        "fill",
        Press(Button::Fill),
        Annotate,
        "切换填充",
        "Toggle fill",
        "",
        "",
    );
    for (i, (id, zh, en)) in [
        ("stroke-extra-small", "极细线", "Extra thin stroke"),
        ("stroke-small", "细线", "Thin stroke"),
        ("stroke-medium", "中线", "Medium stroke"),
        ("stroke-large", "粗线", "Thick stroke"),
        ("stroke-extra-large", "特粗线", "Extra thick stroke"),
    ]
    .into_iter()
    .enumerate()
    {
        add(id, Press(Button::Stroke(i)), Annotate, zh, en, "", "");
    }
    for (i, id) in ["red", "yellow", "green", "blue", "gray", "white"]
        .into_iter()
        .enumerate()
    {
        add(
            id,
            Press(Button::Color(i)),
            Annotate,
            COLOR_NAMES[i],
            COLOR_NAMES_EN[i],
            "",
            "",
        );
    }
    for (i, id) in [
        "smile", "joy", "happy", "love", "cool", "thinking", "surprise", "sad", "angry", "party",
        "like", "clap", "thanks", "strong", "heart", "star", "fire", "check",
    ]
    .into_iter()
    .enumerate()
    {
        add(
            id,
            Press(Button::Emoji(i)),
            Annotate,
            EMOJI_NAMES[i],
            EMOJI_NAMES_EN[i],
            "",
            "",
        );
    }
    add(
        "undo",
        Press(Button::Undo),
        Edit,
        "撤销",
        "Undo",
        "Ctrl+Z",
        "",
    );
    add(
        "redo",
        OverlayOp::Redo,
        Edit,
        "重做",
        "Redo",
        "Ctrl+Y",
        "Ctrl+Shift+Z",
    );
    add(
        "delete",
        OverlayOp::Delete,
        Edit,
        "删除标注",
        "Delete annotation",
        "Delete",
        "Backspace",
    );
    add(
        "color",
        OverlayOp::PickColor,
        Edit,
        "复制色值",
        "Copy color",
        "C",
        "",
    );
    add(
        "cancel",
        Press(Button::Cancel),
        Edit,
        "取消",
        "Cancel",
        "Esc",
        "",
    );
    commands
});

pub fn command_index(button: Button) -> Option<usize> {
    COMMANDS
        .iter()
        .position(|info| info.op == OverlayOp::Button(button))
}

pub(super) fn title(button: Button, english: bool) -> &'static str {
    COMMANDS[command_index(button).expect("toolbar actions have command descriptors")]
        .title(english)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay_ui::{Layout, Options, SourceKind};
    use bs_core::IntRect;
    use std::collections::HashSet;

    #[test]
    fn every_toolbar_choice_has_exactly_one_stable_binding() {
        let mut ids = HashSet::new();
        let mut defaults = HashSet::new();
        for cmd in COMMANDS.iter() {
            assert!(ids.insert(cmd.id));
            assert!(!cmd.title(false).is_empty() && !cmd.title(true).is_empty());
            for key in [cmd.default, cmd.alias] {
                assert!(key.is_empty() || defaults.insert(key));
            }
        }
        for tool in TOOLS {
            let layout = Layout::new(
                IntRect::new(60, 80, 640, 240),
                IntRect::new(0, 0, 1920, 1080),
                1.,
                Options {
                    source: SourceKind::Desktop,
                    tool: Some(tool),
                    can_undo: true,
                    marked: false,
                    filled: false,
                },
            );
            for cell in layout.cells {
                assert_eq!(
                    COMMANDS
                        .iter()
                        .filter(|cmd| cmd.op == OverlayOp::Button(cell.button))
                        .count(),
                    1
                );
            }
        }
    }
}
