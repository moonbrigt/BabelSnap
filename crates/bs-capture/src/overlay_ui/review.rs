use super::palette::*;
use super::{
    paint::{box_fill, dot},
    *,
};
use crate::CaptureRenderer;
use bs_core::{AnnotationDocument, AnnotationStyle};
use std::{fs, io::BufWriter, path::Path};
use tiny_skia::{PixmapPaint, Transform};

fn text_at(
    p: &mut OverlayPainter,
    pm: &mut Pixmap,
    x: i32,
    y: i32,
    text: &str,
    size: f32,
    color: [u8; 4],
) {
    let w = p.width(text, size);
    p.text(
        &mut pm.as_mut(),
        IntRect::new(x, y, w, size.ceil() as i32 + 3),
        text,
        size,
        color,
    );
}
/// Synthetic editor window. Contains no captured desktop, clipboard or user data.
fn desktop(p: &mut OverlayPainter) -> Pixmap {
    let mut pm = Pixmap::new(1280, 720).unwrap();
    let slate = [60, 75, 92, 255];
    let muted = [117, 133, 148, 255];
    let blue = [43, 99, 154, 255];
    let green = [29, 127, 94, 255];
    for y in 0..720 {
        for x in 0..1280 {
            let t = (x as f32 / 1280. * 0.55 + y as f32 / 720. * 0.45).clamp(0., 1.);
            let idx = (y * 1280 + x) * 4;
            pm.data_mut()[idx..idx + 4].copy_from_slice(&[
                (185. + 50. * t) as _,
                (213. + 20. * t) as _,
                (235. - 20. * t) as _,
                255,
            ]);
        }
    }
    let rect = IntRect::new;
    box_fill(
        &mut pm.as_mut(),
        rect(74, 48, 1132, 616),
        14.,
        [248, 250, 252, 255],
    );
    box_fill(
        &mut pm.as_mut(),
        rect(74, 88, 196, 574),
        0.,
        [234, 240, 245, 255],
    );
    box_fill(
        &mut pm.as_mut(),
        rect(270, 88, 935, 574),
        0.,
        [255, 255, 255, 255],
    );
    for (i, c) in [
        [230, 118, 108, 255],
        [234, 184, 89, 255],
        [113, 177, 142, 255],
    ]
    .into_iter()
    .enumerate()
    {
        dot(&mut pm.as_mut(), 95. + i as f32 * 17., 68., 5., c);
    }
    text_at(
        p,
        &mut pm,
        492,
        58,
        "BabelSnap    /    Workspace",
        17.,
        slate,
    );
    text_at(p, &mut pm, 94, 108, "EXPLORER", 14., muted);
    for (i, name) in [
        "BabelSnap",
        "   crates",
        "      bs-app",
        "      bs-capture",
        "         src",
        "            renderer.rs",
        "            overlay_ui",
        "      bs-core",
        "   specs",
        "   Cargo.toml",
    ]
    .iter()
    .enumerate()
    {
        if i == 5 {
            box_fill(
                &mut pm.as_mut(),
                rect(80, 151 + i as i32 * 30, 184, 28),
                4.,
                [211, 227, 240, 255],
            );
        }
        text_at(p, &mut pm, 96, 154 + i as i32 * 30, name, 16., slate);
    }
    text_at(p, &mut pm, 296, 104, "renderer.rs", 18., blue);
    text_at(p, &mut pm, 461, 104, "geometry.rs", 17., muted);
    box_fill(&mut pm.as_mut(), rect(284, 133, 120, 2), 0., blue);
    text_at(
        p,
        &mut pm,
        300,
        146,
        "crates   /   bs-capture   /   src   /   renderer.rs",
        15.,
        muted,
    );
    let lines = [
        ("use bs_core::{IntPoint, IntRect};", blue),
        ("", slate),
        (
            "/// Compose the selected region at the monitor’s native resolution.",
            green,
        ),
        (
            "pub fn viewport(origin: IntPoint, size: Size) -> IntRect {",
            blue,
        ),
        ("    let width = size.width();", slate),
        ("    let height = size.height();", slate),
        ("    IntRect::new(origin.x, origin.y, width, height)", slate),
        ("}", slate),
        ("", slate),
        ("impl CaptureRenderer {", blue),
        ("    pub fn paint(&self, frame: &mut Frame) {", blue),
        ("        frame.draw_selection(self.region);", slate),
        ("        frame.present();", slate),
        ("    }", slate),
        ("}", slate),
    ];
    for (i, (line, c)) in lines.into_iter().enumerate() {
        let y = 186 + i as i32 * 26;
        text_at(p, &mut pm, 300, y, &format!("{:02}", i + 1), 15., muted);
        text_at(p, &mut pm, 351, y, line, 19., c);
    }
    box_fill(
        &mut pm.as_mut(),
        rect(75, 630, 1130, 30),
        0.,
        [229, 237, 243, 255],
    );
    text_at(p, &mut pm, 96, 637, "v2-rust-cross-platform", 14., slate);
    text_at(
        p,
        &mut pm,
        968,
        637,
        "Rust      UTF-8       Ln 7, Col 12",
        14.,
        slate,
    );
    pm
}
fn marked() -> AnnotationDocument {
    let mut d = AnnotationDocument::default();
    for (i, kind) in [
        AnnotationKind::Rectangle {
            rect: IntRect::new(340, 280, 263, 73),
        },
        AnnotationKind::Arrow {
            start: IntPoint::new(757, 236),
            end: IntPoint::new(611, 290),
        },
        AnnotationKind::Text {
            origin: IntPoint::new(770, 211),
            text: "核对选区尺寸".into(),
            font_size: 27.,
        },
    ]
    .into_iter()
    .enumerate()
    {
        d.push_gesture(AnnotationItem {
            id: i as _,
            kind,
            style: AnnotationStyle {
                color: color(0),
                stroke_width: 3.,
                ..Default::default()
            },
        });
    }
    d
}
const NAMES: [&str; 8] = [
    "01-overlay-toolbar.png",
    "02-overlay-secondary-style.png",
    "03-overlay-emoji-panel.png",
    "04-overlay-magnifier.png",
    "05-scroll-control-bar.png",
    "06-brush-widths.png",
    "07-mosaic-widths.png",
    "08-text-sizes.png",
];
#[test]
fn export_review_m45_pngs() {
    if std::env::var("BABELSNAP_EXPORT_REVIEW_PNG").as_deref() != Ok("1") {
        return;
    }
    let dest = std::env::var_os("BABELSNAP_CAPTURE_PREVIEW_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/review-m45"));
    fs::create_dir_all(&dest).unwrap();
    let mut painter = OverlayPainter::default();
    let original = desktop(&mut painter);
    let screen = IntRect::new(0, 0, 1280, 720);
    let backdrop = Backdrop::new(screen, 1280, 720, original.data().to_vec()).unwrap();
    for scale in [1., 1.5] {
        for (i, name) in NAMES.iter().enumerate() {
            let mut pm = original.clone();
            let region = if i == 3 {
                IntRect::default()
            } else {
                IntRect::new(291, 166, 822, if i == 2 { 203 } else { 233 })
            };
            let tool = match i {
                1 => Some(Tool::Rectangle),
                2 => Some(Tool::Emoji),
                5 => Some(Tool::Brush),
                6 => Some(Tool::Mosaic),
                7 => Some(Tool::Text),
                _ => None,
            };
            let options = Options {
                source: SourceKind::Desktop,
                tool,
                can_undo: i == 1,
                marked: i == 1,
                filled: false,
            };
            let layout = Layout::new(region, screen, scale, options);
            let doc = if i == 1 {
                marked()
            } else {
                AnnotationDocument::default()
            };
            CaptureRenderer::render_rgba(1280, 720, pm.data_mut(), &doc).unwrap();
            let marked = backdrop.clip(region).filter(|_| i == 1).map(|clip| {
                pm.data()
                    .as_chunks::<{ 1280 * 4 }>()
                    .0
                    .iter()
                    .skip(clip.y as usize)
                    .take(clip.height as usize)
                    .flat_map(|row| {
                        row[clip.x as usize * 4..clip.right() as usize * 4]
                            .iter()
                            .copied()
                    })
                    .collect::<Vec<_>>()
            });
            backdrop
                .compose(&mut pm, region, marked.as_deref())
                .unwrap();
            let button = match i {
                0 => Some(Button::Action(Action::Translate)),
                2 => Some(Button::Emoji(5)),
                7 => Some(Button::Stroke(4)),
                _ => None,
            };
            let pointer = layout
                .cells
                .iter()
                .find(|c| Some(c.button) == button)
                .map_or(IntPoint::new(352, 275), |c| {
                    IntPoint::new(c.area.x + c.area.width / 2, c.area.y + c.area.height / 2)
                });
            let scene = Scene {
                screen_pointer: IntPoint::default(),
                screen,
                region,
                pointer,
                layout: &layout,
                style: AnnotationStyle {
                    color: color(0),
                    stroke_width: 4.,
                    ..Default::default()
                },
                tool,
                emoji: 0,
                scale,
                selected: doc.items().first(),
                edit: None,
                edit_clip: None,
                status: "",
                toolbar: !(3..5).contains(&i),
                magnifier: i == 3,
            };
            if i == 4 {
                // The native host uses four independent click-through mask windows.
                for r in [
                    IntRect::new(region.x, region.y, region.width, 2),
                    IntRect::new(region.x, region.bottom() - 2, region.width, 2),
                    IntRect::new(region.x, region.y, 2, region.height),
                    IntRect::new(region.right() - 2, region.y, 2, region.height),
                ] {
                    box_fill(&mut pm.as_mut(), r, 0., ACCENT);
                }
                let bar = ScrollBar::new(region, screen, scale);
                let layer = bar
                    .render(&mut painter, true, Some(ScrollButton::Toggle))
                    .unwrap();
                assert_eq!(layer.pixel(0, 0).unwrap().alpha(), 0);
                pm.draw_pixmap(
                    bar.bounds.x,
                    bar.bounds.y,
                    layer.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            } else {
                painter.overlay(&mut pm, &scene, |p| backdrop.sample(p));
                if i == 3 {
                    // The system draws IDC_CROSS in the live window.
                    let (x, y) = (pointer.x, pointer.y);
                    for (w, c) in [(3, [255, 255, 255, 255]), (1, [32, 38, 42, 255])] {
                        box_fill(
                            &mut pm.as_mut(),
                            IntRect::new(x - 9, y - w / 2, 19, w),
                            0.,
                            c,
                        );
                        box_fill(
                            &mut pm.as_mut(),
                            IntRect::new(x - w / 2, y - 9, w, 19),
                            0.,
                            c,
                        );
                    }
                }
            }
            assert_ne!(pm.data(), original.data());
            if scale == if i == 0 || i == 3 { 1. } else { 1.5 } {
                let file = BufWriter::new(fs::File::create(dest.join(name)).unwrap());
                let mut png = png::Encoder::new(file, 1280, 720);
                png.set_color(png::ColorType::Rgba);
                png.set_depth(png::BitDepth::Eight);
                let mut writer = png.write_header().unwrap();
                writer.write_image_data(pm.data()).unwrap();
                writer.finish().unwrap();
            }
        }
    }
}

#[test]
fn tall_selections_keep_toolbars_on_the_free_side() {
    for scale in [1., 1.25, 1.5, 2.] {
        for left in [-1860, -360] {
            let screen = IntRect::new(-1920, -60, 1920, 1080);
            let region = IntRect::new(left, -50, 280, 1060);
            let layout = Layout::new(
                region,
                screen,
                scale,
                Options {
                    source: SourceKind::Desktop,
                    tool: Some(Tool::Rectangle),
                    marked: false,
                    can_undo: false,
                    filled: false,
                },
            );
            for row in [layout.main, layout.secondary] {
                assert!(
                    row.intersect(region).is_none(),
                    "selection {region:?}, toolbar {row:?}"
                );
                assert_eq!(row.intersect(screen), Some(row));
            }
            assert!(layout.cells.iter().all(|c| {
                layout
                    .hit(IntPoint::new(c.area.x, c.area.y))
                    .is_some_and(|hit| hit.button == c.button)
            }));
        }
    }
}

#[test]
fn toolbar_placement_hits_and_source_visibility() {
    for s in [1., 1.25, 1.5, 2.] {
        for source in [SourceKind::Desktop, SourceKind::Pinned, SourceKind::Scroll] {
            for tool in [
                None,
                Some(Tool::Rectangle),
                Some(Tool::Ellipse),
                Some(Tool::Arrow),
                Some(Tool::Text),
                Some(Tool::Emoji),
                Some(Tool::Brush),
                Some(Tool::Mosaic),
            ] {
                let area = IntRect::new(120, -50, 1024, 720);
                let region = IntRect::new(300, 330, 670, 301);
                let l = Layout::new(
                    region,
                    area,
                    s,
                    Options {
                        source,
                        tool,
                        marked: true,
                        can_undo: false,
                        filled: false,
                    },
                );
                assert!(l.main.intersect(l.secondary).is_none());
                let widths: Vec<_> = l
                    .cells
                    .iter()
                    .filter_map(|c| match c.button {
                        Button::Stroke(i) => Some(STROKES[i]),
                        _ => None,
                    })
                    .collect();
                match tool {
                    None | Some(Tool::Emoji) => assert!(widths.is_empty()),
                    Some(_) => assert_eq!(widths, [1., 2., 4., 8., 12.]),
                }
                for c in &l.cells {
                    assert_eq!(c.area.intersect(area), Some(c.area));
                    assert_eq!(
                        l.hit(IntPoint::new(c.area.x + 1, c.area.y + 1))
                            .unwrap()
                            .button,
                        c.button
                    );
                }
                let scroll = l
                    .cells
                    .iter()
                    .find(|c| c.button == Button::Action(Action::Scroll));
                assert_eq!(scroll.is_some(), source == SourceKind::Desktop);
                assert!(scroll.is_none_or(|c| !c.enabled));
                assert!(
                    !l.cells
                        .iter()
                        .find(|c| c.button == Button::Undo)
                        .unwrap()
                        .enabled
                );
                assert_eq!(
                    l.cells
                        .iter()
                        .filter(|c| matches!(c.button, Button::Emoji(_)))
                        .count(),
                    if tool == Some(Tool::Emoji) { 18 } else { 0 }
                );
            }
        }
    }
}
#[test]
fn filled_shape_hit_render_delete_and_undo() {
    let mut doc = AnnotationDocument::default();
    let mut style:AnnotationStyle=serde_json::from_str(r#"{"color":{"r":250,"g":81,"b":81,"a":255},"stroke_width":2,"font_size":20,"mosaic_block_size":8}"#).unwrap();
    assert!(!style.filled);
    for (i, kind) in [
        AnnotationKind::Ellipse {
            rect: IntRect::new(2, 2, 16, 16),
        },
        AnnotationKind::Rectangle {
            rect: IntRect::new(2, 2, 16, 16),
        },
    ]
    .into_iter()
    .enumerate()
    {
        style.filled = true;
        let item = AnnotationItem {
            id: i as _,
            kind,
            style,
        };
        doc.push_gesture(item.clone());
        assert_eq!(doc.hit_test(IntPoint::new(10, 10)), Some(item.id));
        let mut rgba = vec![0; 20 * 20 * 4];
        CaptureRenderer::render_rgba(20, 20, &mut rgba, &doc).unwrap();
        assert_eq!(rgba[(10 * 20 + 10) * 4], 250);
        assert!(doc.remove_item(item.id));
        assert!(doc.undo());
        assert_eq!(doc.items().last(), Some(&item));
        assert!(doc.undo());
    }
}

#[test]
fn editor_status_clears_all_tool_rows_at_narrow_widths() {
    for scale in [1., 1.25, 1.5, 2.] {
        for width in [680., 800., 900., 960.] {
            let screen = IntRect::new(0, 0, px(width, scale), px(500., scale));
            for tool in [None, Some(Tool::Rectangle), Some(Tool::Emoji)] {
                let layout = Layout::new(
                    screen,
                    screen,
                    scale,
                    Options {
                        source: SourceKind::Pinned,
                        tool,
                        can_undo: true,
                        filled: false,
                        marked: false,
                    },
                );
                let area = layout
                    .status_area(screen, px(144., scale), scale, None)
                    .unwrap();
                assert!(area.y >= layout.main.bottom() + px(8., scale));
                assert!(layout.cells.iter().all(|cell| cell.area.bottom() < area.y));
                let tooltip = IntRect::new(
                    area.x,
                    area.y - px(9., scale),
                    px(46., scale),
                    px(26., scale),
                );
                let moved = layout
                    .status_area(screen, area.width, scale, Some(tooltip))
                    .unwrap();
                assert!(moved.y >= tooltip.bottom() + px(8., scale));
            }
        }
    }
}

#[test]
fn narrow_capture_wraps_without_losing_hit_targets() {
    for (width, scale) in [(650, 1.), (548, 1.), (280, 1.25), (360, 2.)] {
        let screen = IntRect::new(-24, 20, width, 900);
        let region = IntRect::new(0, 200, 160, 90);
        let layout = Layout::new(
            region,
            screen,
            scale,
            Options {
                source: SourceKind::Desktop,
                tool: Some(Tool::Rectangle),
                marked: false,
                filled: false,
                can_undo: true,
            },
        );
        assert_eq!(layout.main.intersect(screen), Some(layout.main));
        assert_eq!(layout.secondary.intersect(screen), Some(layout.secondary));
        assert!(layout.main.intersect(layout.secondary).is_none());
        assert_eq!(layout.cells.len(), 27);
        for cell in &layout.cells {
            assert_eq!(cell.area.intersect(screen), Some(cell.area));
            assert_eq!(
                layout
                    .hit(IntPoint::new(cell.area.right() - 1, cell.area.bottom() - 1))
                    .unwrap()
                    .button,
                cell.button
            );
        }
        if width == 650 {
            assert_eq!((layout.cells[0].area.width, layout.main.height), (39, 41));
        }
    }
}

#[test]
fn capture_chrome_preserves_semantic_ink_and_transparent_label_spacing() {
    let screen = IntRect::new(0, 0, 800, 480);
    let region = IntRect::new(140, 88, 530, 220);
    let layout = Layout::new(
        region,
        screen,
        1.,
        Options {
            source: SourceKind::Desktop,
            tool: None,
            marked: false,
            filled: false,
            can_undo: true,
        },
    );
    let mut painter = OverlayPainter::default();
    for (button, ink, fill) in [
        (Button::Cancel, CANCEL_RED, CANCEL_FILL),
        (Button::Action(Action::Copy), CONFIRM_GREEN, CONFIRM_FILL),
    ] {
        let cell = layout
            .cells
            .iter()
            .find(|c| c.button == button)
            .unwrap()
            .area;
        let mut pm = Pixmap::new(800, 480).unwrap();
        let scene = Scene {
            screen_pointer: IntPoint::default(),
            screen,
            region,
            layout: &layout,
            pointer: IntPoint::new(cell.x + 4, cell.bottom() - 4),
            style: Default::default(),
            tool: None,
            emoji: 0,
            scale: 1.,
            selected: None,
            edit: None,
            edit_clip: None,
            status: "",
            toolbar: true,
            magnifier: false,
        };
        painter.overlay(&mut pm, &scene, |_| None);
        let pixel = |x: i32, y: i32| {
            let i = ((y * screen.width + x) * 4) as usize;
            &pm.data()[i..i + 4]
        };
        assert_eq!(pixel(cell.x + 8, cell.y + 8), fill);
        assert!(
            (cell.y..cell.bottom()).any(|y| (cell.x..cell.right()).any(|x| pixel(x, y) == ink))
        );
        assert_eq!(pixel(region.x - 2, region.y - 2), ACCENT);
        assert_eq!(pixel(region.x - 4, region.y - 4)[3], 0);
        let w = painter.width("530 × 220", 13.);
        let label_alphas: Vec<_> = (region.y - 23..region.y - 5)
            .flat_map(|y| (region.x..region.x + w).map(move |x| pixel(x, y)[3]))
            .collect();
        // Unhinted 13px glyphs can be antialiased across their entire width.
        // Check every foreground sample against the actual system-font mask.
        let mut mask = Pixmap::new(w as u32, 18).unwrap();
        painter.text(
            &mut mask.as_mut(),
            IntRect::new(0, 0, w, 18),
            "530 × 220",
            13.,
            PAPER,
        );
        assert!(mask.pixels().iter().any(|p| p.alpha() > 128));
        for y in 0..18 {
            for x in 0..w {
                let white = mask.pixel(x as u32, y as u32).unwrap().alpha();
                assert!(pixel(region.x + x, region.y - 23 + y)[0] >= white);
            }
        }
        assert!(label_alphas.iter().filter(|&&a| a == 0).count() > label_alphas.len() / 4);
        assert!(
            (region.y - 23..region.y - 5).any(|y| (region.x..region.x + w).any(|x| {
                let p = pixel(x, y);
                p[3] > 30 && p[3] < 245 && p[0] < p[3] / 2
            }))
        );
    }
}

#[test]
fn floating_card_shadow_fades_into_white_and_its_edge_reads_on_black() {
    let face = IntRect::new(25, 20, 125, 41);
    let mut pm = Pixmap::new(175, 85).unwrap();
    for background in [PAPER, [0, 0, 0, 255]] {
        box_fill(
            &mut pm.as_mut(),
            IntRect::new(0, 0, 175, 85),
            0.,
            background,
        );
        paint::card(&mut pm.as_mut(), face, 1., 6.);
        let red = |y| pm.pixel(85, y).unwrap().red();
        assert_eq!(red(38), 255);
        assert_eq!(red(84), background[0]);
        if background == PAPER {
            let near = red(63);
            assert!((220..=231).contains(&near));
            assert!(near < red(71) && red(71) < red(79) && red(79) < red(84));
        } else {
            assert!(red(61) > 60 && red(61) < 245);
        }
    }
}
