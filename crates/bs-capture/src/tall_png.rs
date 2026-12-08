use crate::{CaptureError, error::stride};
use bs_core::ScrollStrip;
use std::io::Write;

pub struct TallPngEncoder;
impl TallPngEncoder {
    pub fn encode_strips<'a, W: Write>(
        out: W,
        width: u32,
        height: u32,
        strips: impl IntoIterator<Item = &'a ScrollStrip>,
    ) -> Result<(), CaptureError> {
        Self::encode(out, width, height, |rows| {
            for strip in strips {
                if strip.width != width
                    || stride(width)?.checked_mul(strip.height as usize)
                        != Some(strip.pixels_rgba.len())
                {
                    return Err(CaptureError::InvalidInput);
                }
                rows.write_band(&strip.pixels_rgba)?;
            }
            Ok(())
        })
    }
    /// The producer may reuse its band immediately after write_band returns.
    pub fn encode<W: Write>(
        out: W,
        width: u32,
        height: u32,
        produce: impl FnOnce(&mut PngRows<'_>) -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        let source_stride = stride(width)?;
        if height == 0 {
            return Err(CaptureError::InvalidInput);
        }
        let mut encoder = png::Encoder::new(out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer()?;
        let mut rows = PngRows {
            out: &mut stream,
            source_stride,
            remaining_rows: height as usize,
        };
        produce(&mut rows)?;
        if rows.remaining_rows != 0 {
            return Err(CaptureError::InvalidInput);
        }
        stream.finish()?;
        writer.finish()?;
        Ok(())
    }
}
pub struct PngRows<'a> {
    out: &'a mut dyn Write,
    source_stride: usize,
    remaining_rows: usize,
}
impl PngRows<'_> {
    pub fn write_band(&mut self, band: &[u8]) -> Result<(), CaptureError> {
        let rows = band.len() / self.source_stride;
        if !band.len().is_multiple_of(self.source_stride) || rows > self.remaining_rows {
            return Err(CaptureError::InvalidInput);
        }
        self.out.write_all(band)?;
        self.remaining_rows -= rows;
        Ok(())
    }
}
