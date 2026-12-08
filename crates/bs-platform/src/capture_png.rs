use crate::{CapturedFrame, PlatformError};
use std::{fs::File, io::BufReader};
type Result<T> = std::result::Result<T, PlatformError>;
pub(crate) const INVALID: PlatformError =
    PlatformError::Unavailable("截图尺寸、区域或像素格式无效");
pub(crate) const MAX_BYTES: usize = 512 << 20;
pub(crate) fn rgba_length(w: u32, h: u32) -> Result<usize> {
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|n| (1..=MAX_BYTES).contains(n))
        .ok_or(INVALID)
}
pub(crate) fn decode(file: File) -> Result<CapturedFrame> {
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| INVALID)?;
    let size = rgba_length(reader.info().width, reader.info().height)?;
    let mut buf = vec![
        0;
        reader
            .output_buffer_size()
            .filter(|&n| n <= size)
            .ok_or(INVALID)?
    ];
    let info = reader.next_frame(&mut buf).map_err(|_| INVALID)?;
    let mut rgba = Vec::with_capacity(size);
    for px in buf[..info.buffer_size()].chunks_exact(info.color_type.samples()) {
        let rgb = match info.color_type {
            png::ColorType::Rgb | png::ColorType::Rgba => [px[0], px[1], px[2]],
            png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha => [px[0]; 3],
            _ => return Err(INVALID),
        };
        rgba.extend(rgb);
        rgba.push(255);
    }
    Ok(CapturedFrame {
        width: info.width,
        height: info.height,
        rgba,
    })
}
