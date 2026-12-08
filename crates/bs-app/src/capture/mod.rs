mod settings;
mod translate;
pub(crate) use settings::{CaptureChange, CaptureRegistration, paint_settings};
mod annotations;
mod coordinator;
mod image;
pub(crate) use image::copy as copy_image;
#[cfg(target_os = "windows")]
mod native;
#[cfg(windows)]
pub(crate) use native::set_brand_icon;
mod ocr_window;
pub(crate) use ocr_window::open_for as open_ocr_result;
#[cfg(windows)]
mod frame_stats;
#[cfg(windows)]
mod overlay_jobs;
#[cfg(target_os = "windows")]
mod painting;
mod pin_window;
pub(crate) use pin_window::open_frames as open_pin_frames;
#[cfg(target_os = "windows")]
mod win_overlay;
#[cfg(target_os = "windows")]
mod win_scroll_host;
#[cfg(windows)]
mod win_text;
mod work;
pub(crate) use work::{CaptureWork, RecognizedText};

pub(super) type Result<T> = std::result::Result<T, String>;
#[cfg(not(windows))]
mod slint_overlay;
