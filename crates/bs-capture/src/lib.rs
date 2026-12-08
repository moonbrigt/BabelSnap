pub mod debug_dump;
pub mod error;
mod fonts;
pub mod overlay_ui;
pub mod renderer;
pub mod scroll_driver;
pub mod tall_png;

pub use debug_dump::ScrollDebugDump;
pub use error::CaptureError;
pub use fonts::Fonts;
pub use renderer::CaptureRenderer;
pub use scroll_driver::*;
pub use tall_png::TallPngEncoder;

/// M0 capture session placeholder.
#[derive(Debug, Default)]
pub struct CaptureSession;

impl CaptureSession {
    pub fn is_available(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_unavailable() {
        assert!(!CaptureSession.is_available());
    }
}
