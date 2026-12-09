use super::{Action as A, Button, Tool as T};
use tiny_skia::{Path, PathBuilder};
/// Built-in 24-unit geometry from the v1 capture toolbar.
pub(super) fn path(button: Button) -> Option<Path> {
    use Button::*;
    let mut p = PathBuilder::new();
    match button {
        Tool(T::Rectangle) => {
            p.move_to(3.0, 4.0);
            p.line_to(21.0, 4.0);
            p.line_to(21.0, 20.0);
            p.line_to(3.0, 20.0);
            p.close();
        }
        Tool(T::Ellipse) => {
            p.push_circle(12., 12., 9.);
        }
        Tool(T::Emoji) => {
            p.push_circle(12., 12., 9.);
            p.move_to(8.0, 9.0);
            p.line_to(9.0, 9.0);
            p.move_to(15.0, 9.0);
            p.line_to(16.0, 9.0);
            p.move_to(7.0, 14.0);
            p.quad_to(12.0, 21.0, 17.0, 14.0);
        }
        Tool(T::Arrow) => {
            p.move_to(4.0, 20.0);
            p.line_to(20.0, 4.0);
            p.move_to(9.0, 4.0);
            p.line_to(20.0, 4.0);
            p.line_to(20.0, 15.0);
        }
        Tool(T::Brush) => {
            p.move_to(4.0, 16.0);
            p.line_to(16.0, 4.0);
            p.quad_to(18.0, 2.0, 20.0, 4.0);
            p.quad_to(22.0, 6.0, 20.0, 8.0);
            p.line_to(8.0, 20.0);
            p.line_to(3.0, 21.0);
            p.close();
            p.move_to(14.0, 6.0);
            p.line_to(18.0, 10.0);
        }
        Tool(T::Mosaic) => {
            p.move_to(3.0, 3.0);
            p.line_to(21.0, 3.0);
            p.line_to(21.0, 21.0);
            p.line_to(3.0, 21.0);
            p.close();
            p.move_to(9.0, 3.0);
            p.line_to(9.0, 21.0);
            p.move_to(15.0, 3.0);
            p.line_to(15.0, 21.0);
            p.move_to(3.0, 9.0);
            p.line_to(21.0, 9.0);
            p.move_to(3.0, 15.0);
            p.line_to(21.0, 15.0);
        }
        Tool(T::Text) => {
            p.move_to(3.0, 3.0);
            p.line_to(21.0, 3.0);
            p.line_to(21.0, 21.0);
            p.line_to(3.0, 21.0);
            p.close();
            p.move_to(7.0, 8.0);
            p.line_to(17.0, 8.0);
            p.move_to(12.0, 8.0);
            p.line_to(12.0, 17.0);
        }
        Action(A::Translate) => {
            p.move_to(2.0, 9.0);
            p.line_to(14.0, 9.0);
            p.line_to(14.0, 21.0);
            p.line_to(2.0, 21.0);
            p.close();
            p.move_to(10.0, 9.0);
            p.line_to(10.0, 3.0);
            p.line_to(22.0, 3.0);
            p.line_to(22.0, 15.0);
            p.line_to(14.0, 15.0);
            p.move_to(5.0, 17.0);
            p.line_to(8.0, 12.0);
            p.line_to(11.0, 17.0);
            p.move_to(6.0, 15.0);
            p.line_to(10.0, 15.0);
            p.move_to(13.0, 7.0);
            p.line_to(19.0, 7.0);
        }
        Action(A::Ocr | A::SilentOcr) => {
            p.move_to(3.0, 9.0);
            p.line_to(3.0, 3.0);
            p.line_to(9.0, 3.0);
            p.move_to(15.0, 3.0);
            p.line_to(21.0, 3.0);
            p.line_to(21.0, 9.0);
            p.move_to(21.0, 15.0);
            p.line_to(21.0, 21.0);
            p.line_to(15.0, 21.0);
            p.move_to(9.0, 21.0);
            p.line_to(3.0, 21.0);
            p.line_to(3.0, 15.0);
            p.move_to(7.0, 9.0);
            p.line_to(17.0, 9.0);
            p.move_to(12.0, 9.0);
            p.line_to(12.0, 16.0);
        }
        Action(A::Scroll) => {
            p.move_to(4.0, 2.0);
            p.line_to(20.0, 2.0);
            p.line_to(20.0, 22.0);
            p.line_to(4.0, 22.0);
            p.close();
            p.move_to(12.0, 6.0);
            p.line_to(12.0, 18.0);
            p.move_to(9.0, 9.0);
            p.line_to(12.0, 6.0);
            p.line_to(15.0, 9.0);
            p.move_to(9.0, 15.0);
            p.line_to(12.0, 18.0);
            p.line_to(15.0, 15.0);
        }
        Undo => {
            p.move_to(9.0, 4.0);
            p.line_to(3.0, 10.0);
            p.line_to(9.0, 15.0);
            p.move_to(4.0, 10.0);
            p.line_to(15.0, 10.0);
            p.cubic_to(23.0, 10.0, 23.0, 20.0, 15.0, 20.0);
            p.line_to(8.0, 20.0);
        }
        Action(A::Save) => {
            p.move_to(3.0, 11.0);
            p.line_to(3.0, 21.0);
            p.line_to(21.0, 21.0);
            p.line_to(21.0, 11.0);
            p.move_to(12.0, 2.0);
            p.line_to(12.0, 15.0);
            p.move_to(7.0, 10.0);
            p.line_to(12.0, 15.0);
            p.line_to(17.0, 10.0);
        }
        Action(A::Pin) => {
            p.move_to(8.0, 3.0);
            p.line_to(16.0, 3.0);
            p.line_to(15.0, 8.0);
            p.line_to(19.0, 14.0);
            p.line_to(5.0, 14.0);
            p.line_to(9.0, 8.0);
            p.close();
            p.move_to(12.0, 14.0);
            p.line_to(12.0, 22.0);
        }
        Cancel => {
            p.move_to(4.0, 4.0);
            p.line_to(20.0, 20.0);
            p.move_to(20.0, 4.0);
            p.line_to(4.0, 20.0);
        }
        Action(A::Copy) => {
            p.move_to(2.0, 12.0);
            p.line_to(9.0, 19.0);
            p.line_to(22.0, 5.0);
        }
        _ => return None,
    }
    p.finish()
}

pub(super) fn scroll_path(button: super::ScrollButton, automatic: bool) -> Option<Path> {
    use super::ScrollButton::*;
    match button {
        Edit => path(Button::Tool(T::Brush)),
        Save => path(Button::Action(A::Save)),
        Cancel => path(Button::Cancel),
        Done => path(Button::Action(A::Copy)),
        Toggle => {
            let mut p = PathBuilder::new();
            if automatic {
                p.move_to(7., 4.);
                p.line_to(7., 20.);
                p.move_to(17., 4.);
                p.line_to(17., 20.);
            } else {
                p.move_to(5., 3.);
                p.line_to(21., 12.);
                p.line_to(5., 21.);
                p.close();
            }
            p.finish()
        }
    }
}
