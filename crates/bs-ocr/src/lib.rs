#[cfg(any(windows, test))]
mod contrast;
mod onnx;
mod probe;
mod rapid;
mod recent;
mod router;

pub use bs_platform::CapturedFrame;
pub use probe::probe_png;
pub use rapid::{RapidOcrBackend, RapidOcrFiles, RapidOcrSession, RapidOcrSlot, RapidOcrStatus};
pub use router::{OcrPoolRouter, TranslationOcrTarget};

fn encode_frame(frame: &CapturedFrame) -> Result<Vec<u8>, bs_core::CoreError> {
    use bs_core::CoreError;
    use std::io::Write;

    frame.validate_ocr_pixels()?;
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let format_error = |_| CoreError::InvalidImageFormat;
    let mut writer = encoder.write_header().map_err(format_error)?;
    let mut stream = writer.stream_writer().map_err(format_error)?;
    stream
        .write_all(&frame.rgba)
        .map_err(|_| CoreError::InvalidImageFormat)?;
    stream.finish().map_err(format_error)?;
    writer.finish().map_err(format_error)?;
    bs_core::validate_image_payload(&bytes)?;
    Ok(bytes)
}
