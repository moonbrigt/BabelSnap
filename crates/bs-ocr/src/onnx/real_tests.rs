use super::*;
use bs_core::{ModelPoolCatalog, catalog::RAPID_DEFAULT};

#[test]
#[ignore = "requires downloaded RapidOCR models and ONNX Runtime on Windows"]
fn real_rapidocr_frame_png_and_fixed_batch_match() {
    let models = std::env::var_os("BS_TEST_RAPIDOCR_MODELS_DIR")
        .expect("set BS_TEST_RAPIDOCR_MODELS_DIR to the directory containing the rapidocr folder");
    let asset = ModelPoolCatalog::default_assets()
        .into_iter()
        .find(|asset| asset.provider_key == RAPID_DEFAULT)
        .unwrap();
    let files = RapidOcrFiles::for_asset(&Path::new(&models).join("rapidocr"), &asset).unwrap();
    let probe = image::load_from_memory(crate::probe_png())
        .unwrap()
        .into_rgba8();
    let mut dynamic = load_session(&files, open_model).unwrap();
    let mut results = Vec::new();
    let probe_rgb = composite_rgba(probe.width(), probe.height(), probe.as_raw()).unwrap();
    let top = dynamic.detect(&probe_rgb).unwrap();
    assert_eq!(top.len(), 1);
    for count in [1, 5, 17] {
        let mut rgba = image::RgbaImage::new(probe.width(), probe.height() * count);
        for i in 0..count {
            image::imageops::replace(&mut rgba, &probe, 0, i64::from(i * probe.height()));
        }
        let pixels = composite_rgba(rgba.width(), rgba.height(), rgba.as_raw()).unwrap();
        let mut boxes: Vec<_> = (0..count)
            .rev()
            .map(|i| OcrQuad {
                points: top[0].points.map(|p| OcrPoint {
                    x: p.x,
                    y: p.y + f64::from(i * probe.height()),
                }),
                estimated: false,
            })
            .collect();
        // Vary the order of widths while preserving legibility of the text.
        for quad in boxes.iter_mut().step_by(2) {
            quad.points[0].x -= 1.0;
            quad.points[3].x -= 1.0;
        }
        let frame = CapturedFrame {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        };
        let png = crate::encode_frame(&frame).unwrap();
        let _ = dynamic.recognize_frame(&frame).unwrap(); // Prime the output dimensions.
        assert_eq!(
            dynamic.recognize_frame(&frame).unwrap(),
            dynamic.recognize(&png).unwrap()
        );
        let lines = dynamic.lines.recognize(&pixels, boxes.clone()).unwrap();
        assert_eq!(lines.len(), count as usize);
        assert_eq!(
            lines.iter().map(|line| line.bounds).collect::<Vec<_>>(),
            boxes
        );
        results.push((pixels, boxes, lines));
    }
    assert!(dynamic.lines.used_recognizer_batch());
    drop(dynamic);

    // Give the actual ONNX sessions a fixed batch dimension at load time.
    let mut fixed = load_session(&files, |environment, path| {
        Session::builder(environment)?
            .with_intra_threads(4)?
            .with_dimension_override("DynamicDimension.0", 1)?
            .commit_from_file(path)
    })
    .unwrap();
    for (pixels, boxes, dynamic_lines) in results {
        let fixed_lines = fixed.lines.recognize(&pixels, boxes).unwrap();
        assert_eq!(fixed_lines.len(), dynamic_lines.len());
        for (fixed, dynamic) in fixed_lines.iter().zip(&dynamic_lines) {
            assert_eq!((&fixed.text, fixed.bounds), (&dynamic.text, dynamic.bounds));
            assert!((fixed.confidence.unwrap() - dynamic.confidence.unwrap()).abs() <= 1e-5);
        }
    }
    assert!(!fixed.lines.used_recognizer_batch());
}

#[test]
#[ignore = "requires Windows OCR language packs"]
fn windows_native_frame_and_png_match() {
    use bs_platform::{NativeOcr, PlatformBundle};

    let rgba = image::load_from_memory(crate::probe_png())
        .unwrap()
        .into_rgba8();
    let frame = CapturedFrame {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    };
    let png = crate::encode_frame(&frame).unwrap();
    let encoded = PlatformBundle.recognize_image(&png, "en-US").unwrap();
    assert!(!encoded.is_empty());
    assert_eq!(
        PlatformBundle.recognize_frame(&frame, "en-US").unwrap(),
        encoded
    );
}
