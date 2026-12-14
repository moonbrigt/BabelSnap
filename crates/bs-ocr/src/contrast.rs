//! A small, faint text crop can lose most of its strokes in native OCR.
//! Work on a private copy, preserving dimensions and the input used by the
//! renderer. Clear text, highlights, gradients and transparency bypass it.
use bs_platform::CapturedFrame;

pub(super) fn candidate(width: u32, height: u32) -> bool {
    (40..=1400).contains(&width) && (8..=192).contains(&height) && width * height <= 192_000
}

pub(super) fn enhance(width: u32, height: u32, rgba: &[u8]) -> Option<CapturedFrame> {
    if !candidate(width, height) || rgba.len() != (width * height * 4) as usize {
        return None;
    }
    let background = rgba.first_chunk::<4>()?;
    let mut paper = 0;
    let mut top = height;
    let mut bottom = 0;
    let mut low = [255u8; 3];
    let mut high = [0u8; 3];
    for (i, p) in rgba.as_chunks::<4>().0.iter().enumerate() {
        if p[3] != 255 || p[0].abs_diff(p[1]) > 12 || p[1].abs_diff(p[2]) > 12 {
            return None;
        }
        for c in 0..3 {
            low[c] = low[c].min(p[c]);
            high[c] = high[c].max(p[c]);
            if high[c] - low[c] > 88 {
                return None;
            }
        }
        if p == background {
            paper += 1;
        } else if p[1].abs_diff(background[1]) >= 12 {
            let y = i as u32 / width;
            top = top.min(y);
            bottom = bottom.max(y);
        }
    }
    let span = bottom.saturating_sub(top) + 1;
    if paper * 5 < width * height * 4
        || !(5..=24).contains(&span)
        || (0..3).any(|c| high[c] - low[c] < 28)
        || !(background[1] == low[1] || background[1] == high[1])
    {
        return None;
    }
    let mut adjusted = rgba.to_vec();
    for pixel in adjusted.as_chunks_mut::<4>().0 {
        for c in 0..3 {
            pixel[c] = (u16::from(pixel[c] - low[c]) * 255 / u16::from(high[c] - low[c])) as u8;
        }
    }
    Some(CapturedFrame {
        width,
        height,
        rgba: adjusted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(paper: u8, ink: u8) -> Vec<u8> {
        let mut pixels = [paper, paper, paper, 255].repeat(120 * 40);
        for y in 9..18 {
            for x in (14..98).step_by(4) {
                let i = (y * 120 + x) * 4;
                pixels[i..i + 3].fill(ink);
            }
        }
        pixels
    }

    #[test]
    fn boosts_faint_light_and_dark_crops_without_inverting_or_mutating() {
        for (paper, ink) in [(250, 192), (28, 87)] {
            let bytes = sample(paper, ink);
            let improved = enhance(120, 40, &bytes).unwrap();
            assert_eq!(improved.rgba.len(), bytes.len());
            assert_eq!(improved.rgba[0], if paper > ink { 255 } else { 0 });
            assert_eq!(
                improved.rgba[(9 * 120 + 14) * 4],
                if paper > ink { 0 } else { 255 }
            );
            assert_eq!(bytes, sample(paper, ink));
        }
    }

    #[test]
    fn bypasses_highlights_pictures_transparency_and_already_clear_text() {
        for (paper, ink) in [(255, 0), (5, 201), (240, 239)] {
            assert!(enhance(120, 40, &sample(paper, ink)).is_none());
        }
        for highlight in [[250, 232, 160, 255], [10, 10, 10, 0], [250, 250, 250, 255]] {
            let mut bytes = sample(150, 190);
            bytes[56..60].copy_from_slice(&highlight);
            assert!(enhance(120, 40, &bytes).is_none());
        }
        assert!(enhance(1400, 192, &[]).is_none());
        assert!(enhance(120, 40, &[]).is_none());
    }
}
