use crate::{HotkeyModifiers, PlatformError};
use bs_core::{IntRect, OcrQuad};
use std::path::Path;

pub(super) fn rss(bytes: &[u8]) -> Option<u64> {
    std::str::from_utf8(bytes)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

pub(super) fn launch_agent(path: &Path) -> Result<Vec<u8>, PlatformError> {
    let path = path
        .to_str()
        .filter(|s| {
            !s.chars()
                .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
        })
        .ok_or(PlatformError::Unavailable(
            "开机启动项无法表示此可执行文件路径",
        ))?
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok(format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.babelsnap.app</string>
  <key>ProgramArguments</key><array><string>{path}</string></array>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#).into_bytes())
}

pub(super) fn desktop_union(displays: &[IntRect]) -> Option<IntRect> {
    let mut screens = displays.iter().filter(|r| !r.is_empty());
    let first = screens.next()?;
    let (mut x, mut y, mut right, mut bottom) = (first.x, first.y, first.right(), first.bottom());
    for r in screens {
        x = x.min(r.x);
        y = y.min(r.y);
        right = right.max(r.right());
        bottom = bottom.max(r.bottom());
    }
    Some(IntRect::new(
        x,
        y,
        right.checked_sub(x)?,
        bottom.checked_sub(y)?,
    ))
}

// part is the intersection with rect; both buffers were size-checked by the decoder.
pub(super) fn copy_display(
    rgba: &mut [u8],
    rect: IntRect,
    part: IntRect,
    frame: &crate::CapturedFrame,
) {
    for y in 0..part.height as usize {
        let sy = y * frame.height as usize / part.height as usize;
        let row =
            ((part.y - rect.y) as usize + y) * rect.width as usize + (part.x - rect.x) as usize;
        for x in 0..part.width as usize {
            let sx = x * frame.width as usize / part.width as usize;
            let src = (sy * frame.width as usize + sx) * 4;
            let dst = (row + x) * 4;
            rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
}
pub(super) fn work_area(
    monitor: IntRect,
    [x, y, height]: [f64; 3],
    [left, bottom, w, h]: [f64; 4],
) -> Option<IntRect> {
    let dx = (left - x).round() as i32;
    let dy = (height - (bottom - y) - h).round() as i32;
    monitor.intersect(IntRect::new(
        monitor.x.checked_add(dx)?,
        monitor.y.checked_add(dy)?,
        w.round() as i32,
        h.round() as i32,
    ))
}
pub(super) fn vision_bounds([x, y, w, h]: [f64; 4], width: u32, height: u32) -> Option<OcrQuad> {
    if ![x, y, w, h].into_iter().all(f64::is_finite) {
        return None;
    }
    let horizontal = |n: f64| n.clamp(0., 1.) * f64::from(width);
    let vertical = |n: f64| (1. - n.clamp(0., 1.)) * f64::from(height);
    let (l, t, r, b) = (
        horizontal(x),
        vertical(y + h),
        horizontal(x + w),
        vertical(y),
    );
    (r > l && b > t).then(|| OcrQuad::from_rect(l, t, r - l, b - t))
}

// Vision publishes its own region-specific language tags. Match user hints against
// the languages actually available at this request revision.
pub(super) fn language<'a>(hint: &str, supported: &'a [String]) -> Option<&'a str> {
    let tag = hint.trim().replace('_', "-").to_ascii_lowercase();
    let preferred = match tag.as_str() {
        "zh" | "zh-cn" | "zh-sg" | "zh-hans" => "zh-hans",
        "zh-tw" | "zh-hk" | "zh-mo" | "zh-hant" => "zh-hant",
        "auto" | "" => return None,
        _ => &tag,
    };
    supported
        .iter()
        .find(|s| s.eq_ignore_ascii_case(preferred))
        .or_else(|| {
            supported.iter().find(|s| {
                s.split('-')
                    .next()
                    .is_some_and(|base| base.eq_ignore_ascii_case(preferred))
            })
        })
        .map(String::as_str)
}
pub(super) fn secure_subrole(value: &str) -> bool {
    value == "AXSecureTextField"
}

pub(super) const SHIFT: u64 = 1 << 17;
pub(super) const CTRL: u64 = 1 << 18;
pub(super) const ALT: u64 = 1 << 19;
pub(super) const CMD: u64 = 1 << 20;
pub(super) fn flags(m: HotkeyModifiers) -> u64 {
    (u64::from(m.ctrl) * CTRL)
        | (u64::from(m.shift) * SHIFT)
        | (u64::from(m.alt) * ALT)
        | (u64::from(m.win) * CMD)
}
pub(super) fn keycode(vk: u32) -> Option<u16> {
    // ANSI kVK codes are physical positions, including noncontiguous letters and F keys.
    const LETTERS: [u16; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const DIGITS: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    const FUNCTION: [u16; 20] = [
        122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90,
    ];
    Some(match vk {
        0x41..=0x5a => LETTERS[(vk - 0x41) as usize],
        0x30..=0x39 => DIGITS[(vk - 0x30) as usize],
        0x70..=0x83 => FUNCTION[(vk - 0x70) as usize],
        9 => 48,
        0x20 => 49,
        0x21 => 116,
        0x22 => 121,
        0x23 => 119,
        0x24 => 115,
        0x25 => 123,
        0x26 => 126,
        0x27 => 124,
        0x28 => 125,
        0x2d => 114,
        0x2e => 117,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ps_output_is_kib() {
        assert_eq!(rss(b"   123\n"), Some(125952));
        for s in [b"bad".as_slice(), b"1\n2", b"18446744073709551615"] {
            assert_eq!(rss(s), None)
        }
    }
    #[test]
    fn plist_escapes_one_argument() {
        let s = String::from_utf8(launch_agent(Path::new("/App & <Tools>/BabelSnap")).unwrap())
            .unwrap();
        assert!(s.contains("<array><string>/App &amp; &lt;Tools&gt;/BabelSnap</string></array>"));
        assert!(launch_agent(Path::new("a\nb")).is_err());
    }
    #[test]
    fn negative_origin_and_empty_displays() {
        assert_eq!(desktop_union(&[]), None);
        assert_eq!(
            desktop_union(&[
                IntRect::default(),
                IntRect::new(-140, 20, 140, 80),
                IntRect::new(0, -10, 80, 60)
            ]),
            Some(IntRect::new(-140, -10, 220, 110))
        )
    }
    #[test]
    fn retina_pixels_land_at_the_display_offset() {
        let frame = crate::CapturedFrame {
            width: 4,
            height: 2,
            rgba: (0..32).collect(),
        };
        let mut canvas = vec![0; 12];
        copy_display(
            &mut canvas,
            IntRect::new(-1, 0, 3, 1),
            IntRect::new(0, 0, 2, 1),
            &frame,
        );
        assert_eq!(canvas, [0, 0, 0, 0, 0, 1, 2, 3, 8, 9, 10, 11]);
    }
    #[test]
    fn work_area_respects_negative_origins_dock_and_menu() {
        assert_eq!(
            work_area(
                IntRect::new(-1440, -160, 1440, 900),
                [-1440., 80., 900.],
                [-1390., 80., 1390., 876.]
            ),
            Some(IntRect::new(-1390, -136, 1390, 876))
        );
    }
    #[test]
    fn boxes_flip_clip_and_reject_invalid() {
        assert_eq!(
            vision_bounds([-0.5, 0.25, 1., 1.], 200, 80),
            Some(OcrQuad::from_rect(0., 0., 100., 60.))
        );
        for b in [[2., 0., 1., 1.], [0., 0., -1., 1.], [f64::NAN, 0., 1., 1.]] {
            assert!(vision_bounds(b, 200, 80).is_none());
        }
    }
    #[test]
    fn languages_follow_installed_revision() {
        let tags = ["zh-Hans", "zh-Hant", "en-US", "ja-JP"].map(String::from);
        for (hint, want) in [
            ("ZH_tw", Some("zh-Hant")),
            ("zh", Some("zh-Hans")),
            ("en", Some("en-US")),
            ("ja-JP", Some("ja-JP")),
            ("auto", None),
            ("ru", None),
        ] {
            assert_eq!(language(hint, &tags), want);
        }
    }
    #[test]
    fn password_subrole_is_protected() {
        assert!(secure_subrole("AXSecureTextField"));
        assert!(!secure_subrole("AXTextField"));
    }
    #[test]
    fn key_table_and_modifier_bits() {
        use std::collections::HashSet;
        let keys = (0x41..=0x5a)
            .chain(0x30..=0x39)
            .chain(0x70..=0x83)
            .map(|k| keycode(k).unwrap())
            .collect::<HashSet<_>>();
        assert_eq!(keys.len(), 56);
        assert_eq!(keycode(0x43), Some(8));
        assert_eq!(keycode(0x84), None);
        assert_eq!(
            flags(HotkeyModifiers {
                ctrl: true,
                alt: true,
                shift: false,
                win: true
            }),
            0x1c0000
        );
    }
}
