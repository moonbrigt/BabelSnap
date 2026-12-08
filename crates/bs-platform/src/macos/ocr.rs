use super::{PlatformBundle, objc::*};
use crate::{NativeOcr, PlatformError, macos_common};
use bs_core::{OcrLine, validate_image_payload};

#[link(name = "Vision", kind = "framework")]
unsafe extern "C" {}
const FAILED: PlatformError = PlatformError::Unavailable("macOS Vision 无法识别此图像或语言");
unsafe fn request() -> Result<Owned, PlatformError> {
    unsafe {
        let request =
            Owned::take(msg!(class(c"VNRecognizeTextRequest"), c"new"; Id)).ok_or(FAILED)?;
        msg!(request.id(), c"setRecognitionLevel:", 0 => isize; ());
        msg!(request.id(), c"setUsesLanguageCorrection:", YES => Bool; ());
        Ok(request)
    }
}
unsafe fn languages(request: Id) -> Result<Vec<String>, PlatformError> {
    unsafe {
        let list = msg!(request, c"supportedRecognitionLanguagesAndReturnError:", std::ptr::null_mut() => *mut Id; Id);
        if list.is_null() {
            return Err(FAILED);
        }
        Ok((0..msg!(list, c"count"; usize))
            .filter_map(|i| rust_string(msg!(list, c"objectAtIndex:", i => usize; Id)))
            .collect())
    }
}
impl NativeOcr for PlatformBundle {
    fn available_languages(&self) -> Result<Vec<String>, PlatformError> {
        let _pool = Pool::new();
        unsafe {
            let request = request()?;
            languages(request.id())
        }
    }
    fn recognize_image(&self, bytes: &[u8], hint: &str) -> Result<Vec<OcrLine>, PlatformError> {
        let meta = validate_image_payload(bytes).map_err(|_| FAILED)?;
        let _pool = Pool::new();
        unsafe {
            let request = request()?;
            let array = |o: Id| msg!(class(c"NSArray"), c"arrayWithObject:", o => Id; Id);
            if !hint.trim().is_empty() && !hint.eq_ignore_ascii_case("auto") {
                let supported = languages(request.id())?;
                let tag = macos_common::language(hint, &supported).ok_or(
                    PlatformError::Unavailable("macOS Vision 不支持所选识别语言"),
                )?;
                msg!(request.id(), c"setRecognitionLanguages:", array(string(tag)) => Id; ());
            } else if msg!(request.id(), c"respondsToSelector:", sel(c"setAutomaticallyDetectsLanguage:") => Id; Bool)
                == YES
            {
                msg!(request.id(), c"setAutomaticallyDetectsLanguage:", YES => Bool; ());
            }
            let alloc = msg!(class(c"VNImageRequestHandler"), c"alloc"; Id);
            let options = msg!(class(c"NSDictionary"), c"dictionary"; Id);
            let handler = Owned::take(
                msg!(alloc, c"initWithData:options:", data(bytes) => Id, options => Id; Id),
            )
            .ok_or(FAILED)?;
            if msg!(handler.id(), c"performRequests:error:", array(request.id()) => Id, std::ptr::null_mut() => *mut Id; Bool)
                != YES
            {
                return Err(FAILED);
            }
            let results = msg!(request.id(), c"results"; Id);
            let mut lines = Vec::new();
            for i in 0..msg!(results, c"count"; usize) {
                let obs = msg!(results, c"objectAtIndex:", i => usize; Id);
                let candidates = msg!(obs, c"topCandidates:", 1 => usize; Id);
                let best = msg!(candidates, c"firstObject"; Id);
                let Some(text) =
                    rust_string(msg!(best, c"string"; Id)).filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let r = rect_message(obs, c"boundingBox");
                if let Some(bounds) = macos_common::vision_bounds(
                    [r.origin.x, r.origin.y, r.size.width, r.size.height],
                    meta.width,
                    meta.height,
                ) {
                    lines.push(OcrLine {
                        text,
                        bounds,
                        confidence: Some(msg!(best, c"confidence"; f32)),
                    });
                }
            }
            Ok(lines)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_empty_images_before_creating_a_vision_request() {
        assert!(matches!(
            PlatformBundle.recognize_image(&[], "auto"),
            Err(PlatformError::Unavailable(_))
        ));
    }
}
