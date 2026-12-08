use super::Glyph;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

/// A font-independent 24-unit pictogram for each built-in sticker.
pub(super) fn draw(text: &str, size: f32) -> Glyph {
    let side = size.round().max(1.) as u32;
    let mut pm = Pixmap::new(side, side).expect("validated sticker dimensions");
    let transform = Transform::from_scale(side as f32 / 24., side as f32 / 24.);
    let mut draw = |p: Path, c: [u8; 3], stroke: bool| {
        let mut paint = Paint::default();
        paint.set_color_rgba8(c[0], c[1], c[2], 255);
        if stroke {
            pm.stroke_path(
                &p,
                &paint,
                &Stroke {
                    width: 1.65,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                transform,
                None,
            )
        } else {
            pm.fill_path(&p, &paint, FillRule::Winding, transform, None)
        }
    };
    let circle = |x, y, r| PathBuilder::from_circle(x, y, r).unwrap();
    let poly = |pts: &[(f32, f32)], closed: bool| {
        let mut p = PathBuilder::new();
        p.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            p.line_to(x, y)
        }
        if closed {
            p.close()
        }
        p.finish().unwrap()
    };
    let dark = [89, 56, 29];
    let white = [255, 255, 255];
    match text {
        "✅" => {
            draw(circle(12., 12., 11.), [29, 172, 103], false);
            draw(
                poly(&[(5., 12.), (10., 17.), (19., 7.)], false),
                white,
                true,
            );
        }
        "⭐" | "🥳" => {
            let points: Vec<_> = (0..10)
                .map(|i| {
                    let a = (i as f32 * 36. - 90.).to_radians();
                    let r = if i % 2 == 0 { 11. } else { 5. };
                    (12. + a.cos() * r, 12. + a.sin() * r)
                })
                .collect();
            draw(
                poly(&points, true),
                if text == "⭐" {
                    [248, 183, 42]
                } else {
                    [231, 103, 164]
                },
                false,
            );
        }
        "❤️" => {
            let mut h = PathBuilder::new();
            h.move_to(12., 21.);
            h.cubic_to(-4., 11., 6., -2., 12., 7.);
            h.cubic_to(19., -2., 29., 10., 12., 21.);
            h.close();
            draw(h.finish().unwrap(), [239, 72, 96], false);
        }
        "🔥" => {
            draw(
                poly(
                    &[
                        (5., 15.),
                        (7., 9.),
                        (10., 12.),
                        (13., 2.),
                        (19., 9.),
                        (21., 15.),
                        (18., 21.),
                        (10., 23.),
                        (5., 19.),
                    ],
                    true,
                ),
                [240, 97, 40],
                false,
            );
            draw(
                poly(&[(10., 18.), (14., 11.), (17., 18.), (14., 21.)], true),
                [255, 209, 65],
                false,
            );
        }
        "👍" | "👏" | "🙏" | "💪" => {
            let points: &[(f32, f32)] = match text {
                "👍" => &[
                    (3., 12.),
                    (8., 12.),
                    (13., 4.),
                    (15., 4.),
                    (15., 10.),
                    (21., 10.),
                    (19., 20.),
                    (8., 20.),
                    (8., 13.),
                    (7., 21.),
                    (3., 21.),
                ],
                "🙏" => &[
                    (2., 20.),
                    (7., 14.),
                    (10., 4.),
                    (12., 3.),
                    (12., 17.),
                    (7., 22.),
                    (3., 22.),
                    (12., 17.),
                    (13., 4.),
                    (15., 5.),
                    (18., 15.),
                    (23., 20.),
                    (20., 22.),
                    (15., 20.),
                ],
                "👏" => &[
                    (2., 14.),
                    (5., 11.),
                    (10., 14.),
                    (6., 6.),
                    (8., 5.),
                    (13., 11.),
                    (10., 4.),
                    (12., 3.),
                    (18., 10.),
                    (16., 4.),
                    (18., 4.),
                    (22., 12.),
                    (20., 19.),
                    (14., 22.),
                    (9., 21.),
                ],
                _ => &[
                    (2., 18.),
                    (5., 10.),
                    (9., 3.),
                    (15., 3.),
                    (16., 8.),
                    (12., 9.),
                    (10., 7.),
                    (8., 13.),
                    (12., 12.),
                    (15., 14.),
                    (18., 12.),
                    (22., 14.),
                    (22., 20.),
                    (14., 22.),
                    (5., 21.),
                ],
            };
            draw(poly(points, true), [236, 165, 46], false);
        }
        _ => {
            draw(
                circle(12., 12., 11.),
                if text == "😡" {
                    [255, 127, 76]
                } else {
                    [255, 205, 78]
                },
                false,
            );
            for x in [8., 16.] {
                match text {
                    "😎" => {
                        draw(
                            poly(
                                &[(x - 3., 7.), (x + 3., 7.), (x + 2., 11.), (x - 2., 11.)],
                                true,
                            ),
                            dark,
                            false,
                        );
                    }
                    "😍" => {
                        draw(
                            poly(
                                &[
                                    (x - 3., 8.),
                                    (x - 1., 6.),
                                    (x, 7.),
                                    (x + 2., 6.),
                                    (x + 3., 8.),
                                    (x, 12.),
                                ],
                                true,
                            ),
                            [226, 58, 98],
                            false,
                        );
                    }
                    "😊" | "😂" => draw(
                        poly(&[(x - 2., 10.), (x, 8.), (x + 2., 10.)], false),
                        dark,
                        true,
                    ),
                    _ => draw(circle(x, 9., 1.4), dark, false),
                }
            }
            match text {
                "😮" | "surprised" | "😲" => draw(circle(12., 16., 2.7), dark, false),
                "😡" | "😢" => draw(
                    poly(&[(8., 18.), (12., 15.), (16., 18.)], false),
                    dark,
                    true,
                ),
                "🤔" | "😐" | "😑" | "calm" => {
                    draw(poly(&[(8., 16.), (15., 15.)], false), dark, true)
                }
                _ => {
                    let mut p = PathBuilder::new();
                    p.move_to(6.5, 14.);
                    p.quad_to(12., 23., 17.5, 14.);
                    p.close();
                    draw(p.finish().unwrap(), dark, false);
                }
            }
            if text == "😢" || text == "😂" {
                draw(circle(5., 13., 1.8), [70, 170, 235], false);
            }
            if text == "🤔" {
                draw(
                    poly(&[(12., 20.), (16., 18.), (18., 13.)], false),
                    dark,
                    true,
                );
            }
        }
    }
    let pixels = pm
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Glyph {
        left: 0,
        top: 0,
        width: side,
        height: side,
        pixels,
        color: true,
        advance: size,
    }
}
