mod emoji_badge;
use ab_glyph::{Font, FontRef, ScaleFont, point};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    sync::OnceLock,
};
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
#[derive(Clone)]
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
pub struct Fonts {
    text: HashMap<(char, u32), Glyph>,
    emoji: EmojiCache,
    #[cfg(test)]
    pub(crate) emoji_rasterizations: usize,
}
impl Fonts {
    /// Only fixed coordinate, size and color-label glyphs survive closing a
    /// capture. Never cache arbitrary annotation or provider text globally.
    pub(crate) fn chrome(&mut self, ch: char, size: f32) -> &Glyph {
        use std::sync::{LazyLock, Mutex};
        type Cache = HashMap<(char, u32), Glyph>;
        static GLYPHS: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
        let key = (ch, size.to_bits());
        if self.text.contains_key(&key)
            || !(8.0..=48.0).contains(&size)
            || !"0123456789ABCDEFGRB#(),-×按复制色值tcopylr".contains(ch)
        {
            return self.text(ch, size);
        }
        if let Ok(shared) = GLYPHS.lock()
            && let Some(glyph) = shared.get(&key)
        {
            return self.text.entry(key).or_insert_with(|| glyph.clone());
        }
        let glyph = self.text(ch, size);
        if let Ok(mut shared) = GLYPHS.lock() {
            if shared.len() >= 256 {
                shared.clear();
            }
            shared.insert(key, glyph.clone());
        }
        glyph
    }

    pub(crate) fn prepare() {
        system();
    }

    pub(crate) fn text(&mut self, ch: char, size: f32) -> &Glyph {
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
    pub(crate) fn emoji(&mut self, text: &str, size: f32) -> Cow<'_, Glyph> {
        self.emoji.get(text, size, |text, size| {
            #[cfg(test)]
            {
                self.emoji_rasterizations += 1;
            }
            render_emoji(system(), text, size)
        })
    }
}

const EMOJI_CACHE_BYTES: usize = 20 * 1024 * 1024;
const EMOJI_CACHE_ENTRIES: usize = 32;

#[derive(Default)]
struct EmojiCache {
    entries: VecDeque<(String, u32, Glyph)>,
    bytes: usize,
}

impl EmojiCache {
    fn get(
        &mut self,
        text: &str,
        size: f32,
        draw: impl FnOnce(&str, f32) -> Glyph,
    ) -> Cow<'_, Glyph> {
        let bits = size.to_bits();
        if let Some(index) = self
            .entries
            .iter()
            .position(|(key, side, _)| key == text && *side == bits)
        {
            let entry = self.entries.remove(index).expect("cached sticker");
            self.entries.push_back(entry);
        } else {
            let glyph = draw(text, size);
            let bytes = glyph.pixels.capacity().saturating_add(text.len());
            if bytes > EMOJI_CACHE_BYTES {
                return Cow::Owned(glyph);
            }
            while self.bytes + bytes > EMOJI_CACHE_BYTES
                || self.entries.len() == EMOJI_CACHE_ENTRIES
            {
                let (key, _, evicted) = self.entries.pop_front().expect("cache over budget");
                self.bytes -= key.capacity() + evicted.pixels.capacity();
            }
            self.entries.push_back((text.into(), bits, glyph));
            self.bytes += bytes;
        }
        Cow::Borrowed(&self.entries.back().expect("cached sticker").2)
    }
}

fn render_emoji(fonts: &SystemFonts, text: &str, size: f32) -> Glyph {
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
                shaper.shape_with(|cluster| ids.extend(cluster.glyphs.iter().map(|g| g.id)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_sticker_cache_stays_within_budget_during_101_resize_sizes() {
        let mut cache = EmojiCache::default();
        let mut peak = 0;
        for size in 800..=900 {
            let glyph = cache.get("⭐", size as f32, emoji_badge::draw);
            assert_eq!((glyph.width, glyph.height), (size, size));
            assert_eq!(glyph.pixels.len(), 4 * size as usize * size as usize);
            let actual: usize = cache
                .entries
                .iter()
                .map(|(text, _, glyph)| text.capacity() + glyph.pixels.capacity())
                .sum();
            assert_eq!(cache.bytes, actual);
            assert!(actual <= EMOJI_CACHE_BYTES);
            assert!(cache.entries.len() <= EMOJI_CACHE_ENTRIES);
            peak = peak.max(actual);
        }
        cache.get("⭐", 900., |_, _| panic!("most recent size was evicted"));
        cache.get("⭐", 800., emoji_badge::draw);
        cache.get("⭐", 900., |_, _| panic!("recent size was evicted"));
        for size in 1..=40 {
            cache.get("⭐", size as f32, emoji_badge::draw);
        }
        assert_eq!(cache.entries.len(), EMOJI_CACHE_ENTRIES);
        assert!(cache.bytes <= EMOJI_CACHE_BYTES);
        eprintln!(
            "sticker cache: peak {peak} bytes across 101 fallback sizes, budget {EMOJI_CACHE_BYTES} bytes, entry cap {EMOJI_CACHE_ENTRIES}"
        );
    }
}
