mod emoji_badge;
use ab_glyph::{Font, FontRef, ScaleFont, point};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use std::{collections::HashMap, sync::OnceLock};
use swash::{
    scale::{Render, ScaleContext, Source, StrikeWith, image::Content},
    shape::ShapeContext,
};

struct SystemFonts {
    db: fontdb::Database,
    text: Vec<fontdb::ID>,
    emoji: Vec<fontdb::ID>,
}
fn system() -> &'static SystemFonts {
    static DB: OnceLock<SystemFonts> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let ordered = |preferred: &[&str]| {
            let mut faces: Vec<_> = db
                .faces()
                .map(|face| {
                    let rank = face
                        .families
                        .iter()
                        .filter_map(|(f, _)| preferred.iter().position(|&p| p == f))
                        .min()
                        .unwrap_or(preferred.len());
                    (
                        rank,
                        face.style != fontdb::Style::Normal,
                        face.weight.0.abs_diff(400),
                        face.id,
                    )
                })
                .collect();
            faces.sort_by_key(|f| (f.0, f.1, f.2));
            faces.into_iter().map(|f| f.3).collect()
        };
        let text = ordered(&[
            "Microsoft YaHei UI",
            "Microsoft YaHei",
            "PingFang SC",
            "Noto Sans CJK SC",
            "DejaVu Sans",
        ]);
        let emoji = ordered(&["Segoe UI Emoji", "Apple Color Emoji", "Noto Color Emoji"]);
        SystemFonts { db, text, emoji }
    })
}
pub(super) struct Glyph {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub color: bool,
    pub advance: f32,
}
#[derive(Default)]
pub(super) struct Fonts {
    text: HashMap<(char, u32), Glyph>,
    emoji: HashMap<(String, u32), Glyph>,
}
impl Fonts {
    pub fn text(&mut self, ch: char, size: f32) -> &Glyph {
        self.text.entry((ch, size.to_bits())).or_insert_with(|| {
            if ch.is_whitespace() {
                return fallback(ch, size);
            }
            let fonts = system();
            for &id in &fonts.text {
                if let Some(g) = fonts
                    .db
                    .with_face_data(id, |data, index| {
                        let f = FontRef::try_from_slice_and_index(data, index).ok()?;
                        let id = f.glyph_id(ch);
                        if id.0 == 0 {
                            return None;
                        }
                        let scaled = f.as_scaled(size);
                        let advance = scaled.h_advance(id);
                        let outline = f.outline_glyph(
                            id.with_scale_and_position(size, point(0., scaled.ascent())),
                        )?;
                        let bounds = outline.px_bounds();
                        let width = bounds.width() as u32;
                        let height = bounds.height() as u32;
                        let mut pixels = vec![0; width as usize * height as usize];
                        outline.draw(|x, y, c| {
                            pixels[(y * width + x) as usize] = (c * 255.).round() as u8
                        });
                        Some(Glyph {
                            left: bounds.min.x as i32,
                            top: bounds.min.y as i32,
                            width,
                            height,
                            pixels,
                            color: false,
                            advance,
                        })
                    })
                    .flatten()
                {
                    return g;
                }
            }
            fallback(ch, size)
        })
    }
    pub fn emoji(&mut self, text: &str, size: f32) -> &Glyph {
        self.emoji
            .entry((text.into(), size.to_bits()))
            .or_insert_with(|| {
                let fonts = system();
                let mut shape = ShapeContext::new();
                let mut scale = ScaleContext::new();
                for &id in &fonts.emoji {
                    if let Some(g) = fonts
                        .db
                        .with_face_data(id, |data, index| {
                            let f = swash::FontRef::from_index(data, index as usize)?;
                            let mut shaper = shape.builder(f).size(size).build();
                            shaper.add_str(text);
                            let mut ids = Vec::new();
                            shaper.shape_with(|cluster| {
                                ids.extend(cluster.glyphs.iter().map(|g| g.id))
                            });
                            let &[id] = ids.as_slice() else { return None };
                            if id == 0 {
                                return None;
                            }
                            let mut scaler = scale.builder(f).size(size).build();
                            let img = Render::new(&[
                                Source::ColorOutline(0),
                                Source::ColorBitmap(StrikeWith::BestFit),
                                Source::Outline,
                            ])
                            .render(&mut scaler, id)?;
                            let p = img.placement;
                            Some(Glyph {
                                width: p.width,
                                height: p.height,
                                left: 0,
                                top: 0,
                                color: img.content == Content::Color,
                                pixels: img.data,
                                advance: size,
                            })
                        })
                        .flatten()
                    {
                        return g;
                    }
                }
                emoji_badge::draw(text, size)
            })
    }
}
fn fallback(ch: char, size: f32) -> Glyph {
    let rows = if ch.is_whitespace() {
        [0; 8]
    } else {
        BASIC_FONTS
            .get(ch)
            .unwrap_or([126, 66, 90, 90, 90, 66, 126, 0])
    };
    let side = (size * 0.8).round().max(1.) as u32;
    let pixels = (0..side)
        .flat_map(|y| {
            (0..side).map(move |x| {
                if rows[(y * 8 / side) as usize] & (1 << (x * 8 / side)) != 0 {
                    255
                } else {
                    0
                }
            })
        })
        .collect();
    Glyph {
        left: 0,
        top: 0,
        width: side,
        height: side,
        pixels,
        color: false,
        advance: if ch.is_whitespace() {
            size / 3.
        } else {
            side as f32
        },
    }
}
