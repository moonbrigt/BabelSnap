#[path = "ocr_layout.rs"]
mod layout;
#[path = "ocr_paragraph.rs"]
mod paragraph;
#[path = "ocr_reading.rs"]
mod reading;
pub use layout::OcrPage;
pub use paragraph::{
    OcrParagraph, image_literal, image_paragraphs, image_paragraphs_with_breaks,
    starts_with_image_address,
};
pub use reading::{paragraph_before, reading_order};

use crate::{CoreError, ModelInstallState};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcrPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcrQuad {
    pub points: [OcrPoint; 4],
    /// Set for layout placeholders when an engine supplies text without geometry.
    pub estimated: bool,
}

impl OcrQuad {
    pub fn from_rect(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            estimated: false,
            points: [
                OcrPoint { x, y },
                OcrPoint { x: x + w, y },
                OcrPoint { x: x + w, y: y + h },
                OcrPoint { x, y: y + h },
            ],
        }
    }

    pub fn bounding_rect(&self) -> (f64, f64, f64, f64) {
        let [first, rest @ ..] = self.points;
        let (left, top, right, bottom) = rest
            .iter()
            .fold((first.x, first.y, first.x, first.y), |(l, t, r, b), p| {
                (l.min(p.x), t.min(p.y), r.max(p.x), b.max(p.y))
            });
        (left, top, right - left, bottom - top)
    }

    /// Enclose glyphs in the coordinate frame of their first baseline.
    pub fn enclosing(quads: &[Self]) -> Option<Self> {
        let first = quads.first()?;
        if quads.len() == 1 {
            return Some(*first);
        }
        let [a, b, ..] = first.points;
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let length = dx.hypot(dy);
        let (u, v) = if length > 0.0 {
            (dx / length, dy / length)
        } else {
            (1.0, 0.0)
        };
        let (l, t, r, b) = quads.iter().flat_map(|q| q.points).fold(
            (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ),
            |(l, t, r, b), p| {
                let (x, y) = (p.x * u + p.y * v, p.y * u - p.x * v);
                (l.min(x), t.min(y), r.max(x), b.max(y))
            },
        );
        Some(Self {
            estimated: quads.iter().any(|quad| quad.estimated),
            points: Self::from_rect(l, t, r - l, b - t)
                .points
                .map(|p| OcrPoint {
                    x: p.x * u - p.y * v,
                    y: p.x * v + p.y * u,
                }),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub bounds: OcrQuad,
    pub confidence: Option<f32>,
}

/// The first word and the union of the remaining words on a line with a
/// possible leading symbol. The original text and order stay authoritative.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrWordPair {
    pub first: OcrQuad,
    pub second: OcrQuad,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcrResult {
    pub full_text: String,
    pub lines: Vec<OcrLine>,
    pub word_pairs: Vec<OcrWordPair>,
    pub engine_id: String,
    pub engine_name: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownloadProgress {
    pub model_id: String,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub state: ModelInstallState,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePayloadMeta {
    pub mime_type: &'static str,
    pub width: u32,
    pub height: u32,
}

pub fn validate_image_payload(bytes: &[u8]) -> Result<ImagePayloadMeta, CoreError> {
    if bytes.is_empty() || bytes.len() > 20 * 1024 * 1024 {
        return Err(CoreError::InvalidImageSize);
    }
    let (mime_type, dimensions) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("image/png", png_size(bytes))
    } else if bytes.starts_with(b"\xff\xd8") {
        ("image/jpeg", jpeg_size(bytes))
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        ("image/webp", webp_size(bytes))
    } else if bytes.starts_with(b"BM") {
        ("image/bmp", bmp_size(bytes))
    } else {
        return Err(CoreError::InvalidImageFormat);
    };
    let (width, height) = dimensions.ok_or(CoreError::InvalidImageFormat)?;
    validate_image_dimensions(width, height)?;
    Ok(ImagePayloadMeta {
        mime_type,
        width,
        height,
    })
}

pub fn validate_image_dimensions(width: u32, height: u32) -> Result<(), CoreError> {
    if width == 0
        || height == 0
        || width > 16384
        || height > 16384
        || u64::from(width) * u64::from(height) > 100_000_000
    {
        return Err(CoreError::InvalidImageSize);
    }
    Ok(())
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 33 || bytes.get(8..16)? != b"\0\0\0\rIHDR" {
        return None;
    }
    Some((
        u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?),
        u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?),
    ))
}

fn jpeg_size(mut data: &[u8]) -> Option<(u32, u32)> {
    data = &data[2..];
    while let [0xff, ..] = data {
        let marker = data.iter().position(|&byte| byte != 0xff)?;
        let kind = data[marker];
        data = &data[marker + 1..];
        if matches!(kind, 0x00 | 0xd9 | 0xda) {
            return None;
        }
        if matches!(kind, 0x01 | 0xd0..=0xd7) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes(data.get(..2)?.try_into().ok()?));
        if length < 2 {
            return None;
        }
        let segment = data.get(..length)?;
        if matches!(kind, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let dimension = |offset| {
                Some(u32::from(u16::from_be_bytes(
                    segment.get(offset..offset + 2)?.try_into().ok()?,
                )))
            };
            return Some((dimension(5)?, dimension(3)?));
        }
        data = &data[length..];
    }
    None
}

fn webp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let len = u32::from_le_bytes(bytes.get(16..20)?.try_into().ok()?) as usize;
    let header = bytes.get(20..20usize.checked_add(len)?)?;
    let word = |offset| {
        Some(u32::from(u16::from_le_bytes(
            header.get(offset..offset + 2)?.try_into().ok()?,
        )))
    };
    match bytes.get(12..16)? {
        b"VP8X" => {
            let dimension = |offset| {
                let [a, b, c] = *header.get(offset..offset + 3)? else {
                    return None;
                };
                Some(u32::from_le_bytes([a, b, c, 0]) + 1)
            };
            Some((dimension(4)?, dimension(7)?))
        }
        b"VP8L" if header.first() == Some(&0x2f) => {
            let packed = u32::from_le_bytes(header.get(1..5)?.try_into().ok()?);
            Some(((packed & 0x3fff) + 1, ((packed >> 14) & 0x3fff) + 1))
        }
        b"VP8 " if header.get(3..6)? == [0x9d, 0x01, 0x2a] => {
            Some((word(6)? & 0x3fff, word(8)? & 0x3fff))
        }
        _ => None,
    }
}

fn bmp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let word = |offset| {
        Some(u16::from_le_bytes(
            bytes.get(offset..offset + 2)?.try_into().ok()?,
        ))
    };
    let dword = |offset| {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset + 4)?.try_into().ok()?,
        ))
    };
    let header_size = dword(14)? as usize;
    bytes.get(14..14usize.checked_add(header_size)?)?;
    match header_size {
        12 => Some((u32::from(word(18)?), u32::from(word(20)?))),
        40.. => Some((dword(18)?, (dword(22)? as i32).unsigned_abs())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    #[test]
    fn png_headers_enforce_payload_and_pixel_limits() {
        let valid = png(10000, 10000);
        assert_eq!(
            validate_image_payload(&valid),
            Ok(ImagePayloadMeta {
                mime_type: "image/png",
                width: 10000,
                height: 10000
            })
        );
        for (width, height) in [(0, 1), (1, 0), (16385, 1), (10001, 10000)] {
            assert_eq!(
                validate_image_payload(&png(width, height)),
                Err(CoreError::InvalidImageSize)
            );
        }
        assert_eq!(
            validate_image_payload(&[]),
            Err(CoreError::InvalidImageSize)
        );
        assert_eq!(
            validate_image_payload(&valid[..24]),
            Err(CoreError::InvalidImageFormat)
        );
        let mut large = png(1, 1);
        large.resize(20 * 1024 * 1024 + 1, 0);
        assert_eq!(
            validate_image_payload(&large),
            Err(CoreError::InvalidImageSize)
        );
    }

    #[test]
    fn reads_jpeg_webp_and_top_down_bmp_dimensions() {
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 2, 0xff, 0xc2, 0, 8, 8, 0, 13, 0, 21, 1,
        ];
        let mut webp = b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend([20, 0, 0, 12, 0, 0]);
        let mut bmp = vec![0; 54];
        bmp[..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&21u32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-13i32).to_le_bytes());
        for (bytes, mime) in [
            (&jpeg[..], "image/jpeg"),
            (&webp, "image/webp"),
            (&bmp, "image/bmp"),
        ] {
            assert_eq!(
                validate_image_payload(bytes),
                Ok(ImagePayloadMeta {
                    mime_type: mime,
                    width: 21,
                    height: 13
                })
            );
        }
        assert_eq!(
            validate_image_payload(b"GIF89a"),
            Err(CoreError::InvalidImageFormat)
        );
    }

    #[test]
    fn enclose_and_measure_quads() {
        let left = OcrQuad::from_rect(3.0, 5.0, 10.0, 15.0);
        let right = OcrQuad::from_rect(15.0, 7.0, 15.0, 19.0);
        assert_eq!(left.bounding_rect(), (3.0, 5.0, 10.0, 15.0));
        assert_eq!(
            OcrQuad::enclosing(&[left, right]).unwrap().bounding_rect(),
            (3.0, 5.0, 27.0, 21.0)
        );
    }
}
