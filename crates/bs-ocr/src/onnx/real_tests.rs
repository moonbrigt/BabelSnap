use super::*;
use bs_core::{ModelPoolCatalog, catalog::RAPID_DEFAULT};

// Generate BS_OCR_FIXTURES with quality/fixtures.py. Use the same pixels for
// individual labels and a desktop of 12 px labels, without scaling them.
#[test]
#[ignore = "requires quality fixtures, local RapidOCR models and ONNX Runtime"]
fn real_rapidocr_desktop_labels() {
    let root = PathBuf::from(std::env::var_os("BS_OCR_FIXTURES").unwrap());
    let models = PathBuf::from(std::env::var_os("BS_TEST_RAPIDOCR_MODELS_DIR").unwrap());
    let read = |id: &str| {
        image::open(root.join(format!("{id}.png")))
            .unwrap()
            .into_rgba8()
    };
    let small = read("I26");
    let tight = image::imageops::crop_imm(&small, 23, 29, 124, 14).to_image();
    let mixed = read("I41");
    let tiles = [small.clone(), read("I27"), read("I28")];
    let mut desktop = image::RgbaImage::from_pixel(1920, 1080, image::Rgba([250, 250, 250, 255]));
    let mut expected = Vec::new();
    for row in 0..8 {
        for col in 0..3 {
            let index = (row + col) % 3;
            let (x, y) = (col * 620 + 20, row * 130 + 12);
            image::imageops::replace(&mut desktop, &tiles[index], x as i64, y as i64);
            let labels = [
                ["Updated 5 minutes ago", "Details available offline"],
                ["Memory usage: 42 MB", "CPU usage: 12%"],
                ["选区过小，请重新框选", "按 Esc 退出"],
            ][index];
            for (line, label) in labels.into_iter().enumerate() {
                expected.push(((x + 44) as f64, (y + 35 + 48 * line) as f64, label));
            }
        }
    }
    for id in [RAPID_DEFAULT, bs_core::catalog::RAPID_V5_SERVER] {
        let asset = ModelPoolCatalog::default_assets()
            .into_iter()
            .find(|a| a.id == id)
            .unwrap();
        let files = RapidOcrFiles::for_asset(&models.join("rapidocr"), &asset).unwrap();
        if id != RAPID_DEFAULT && !files.all_present() {
            continue;
        }
        let mut session = load_session(&files, open_model).unwrap();
        for (name, pixels, truth) in [
            (
                "small",
                &small,
                &[
                    (44., 35., "Updated 5 minutes ago"),
                    (44., 83., "Details available offline"),
                ][..],
            ),
            ("tight", &tight, &[(20., 7., "Updated 5 minutes ago")][..]),
            (
                "mixed",
                &mixed,
                &[(50., 40., "设置 ID 为 A-204"), (50., 88., "然后点击 Save")][..],
            ),
            ("desktop", &desktop, expected.as_slice()),
        ] {
            let frame = CapturedFrame {
                width: pixels.width(),
                height: pixels.height(),
                rgba: pixels.as_raw().clone(),
            };
            let start = std::time::Instant::now();
            let lines = session.recognize_frame(&frame).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(
                lines,
                session
                    .recognize(&crate::encode_frame(&frame).unwrap())
                    .unwrap()
            );
            for point in lines.iter().flat_map(|line| line.bounds.points) {
                assert!((0.0..=f64::from(frame.width)).contains(&point.x));
                assert!((0.0..=f64::from(frame.height)).contains(&point.y));
            }
            let mut located = 0;
            let mut correct = 0;
            for &(x, y, label) in truth {
                if let Some(line) = lines.iter().find(|line| {
                    let (left, top, w, h) = line.bounds.bounding_rect();
                    (left..=left + w).contains(&x) && (top..=top + h).contains(&y)
                }) {
                    located += 1;
                    correct += usize::from(line.text.replace(' ', "") == label.replace(' ', ""));
                }
            }
            eprintln!(
                "{id} {name} {elapsed:?} located={located} correct={correct}/{} lines={} {:?}",
                truth.len(),
                lines.len(),
                lines
                    .iter()
                    .map(|l| &l.text)
                    .collect::<std::collections::BTreeSet<_>>()
            );
            assert_eq!(
                lines.len(),
                truth.len(),
                "{id} {name}: split or missing lines"
            );
            assert_eq!(located, truth.len(), "{id} {name}: misplaced bounds");
            assert_eq!(correct, truth.len(), "{id} {name}: label text");
        }
    }
}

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
