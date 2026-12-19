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
    // A native-size slice of the 12 px desktop fits two refinement tiles.
    let narrow = image::imageops::crop_imm(&desktop, 0, 0, 580, 800).to_image();
    let narrow_labels: Vec<_> = expected
        .iter()
        .copied()
        .filter(|&(x, y, _)| x < 580. && y < 800.)
        .collect();
    assert_eq!(narrow_labels.len(), 12);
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
        assert_eq!(
            dense::tiles(narrow.width(), narrow.height(), session.detector_dimensions).len(),
            2
        );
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
            ("narrow", &narrow, narrow_labels.as_slice()),
            ("desktop", &desktop, expected.as_slice()),
        ] {
            let frame = CapturedFrame {
                width: pixels.width(),
                height: pixels.height(),
                rgba: pixels.as_raw().clone(),
            };
            let runs = session.detector_runs;
            let start = std::time::Instant::now();
            let lines = session.recognize_frame(&frame).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(
                session.detector_runs - runs,
                1,
                "{id} {name}: extra frame pass"
            );
            assert_unique_lines(&lines);
            assert_eq!(
                lines,
                session
                    .recognize(&crate::encode_frame(&frame).unwrap())
                    .unwrap()
            );
            assert_eq!(session.detector_runs - runs, 2, "{id} {name}: extra pass");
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

// Inspect every output, including tall Pass-1 boxes and off-grid detections.
fn assert_unique_lines(lines: &[OcrLine]) {
    for (i, a) in lines.iter().enumerate() {
        let (x, y, w, h) = a.bounds.bounding_rect();
        for b in &lines[i + 1..] {
            let (u, v, width, height) = b.bounds.bounding_rect();
            let overlap = (x + w).min(u + width) - x.max(u);
            let distance = (y + h / 2. - v - height / 2.).abs();
            assert!(
                overlap < w.min(width) * 0.5 || distance > (0.4 * h.max(height)).max(4.),
                "duplicate baseline: {:?} and {:?}",
                a.bounds,
                b.bounds
            );
        }
    }
}

#[test]
#[ignore = "requires the local tiny-code sample, RapidOCR models and ONNX Runtime"]
fn real_rapidocr_tiny_code() {
    let models = PathBuf::from(std::env::var_os("BS_TEST_RAPIDOCR_MODELS_DIR").unwrap());
    let asset = ModelPoolCatalog::default_assets()
        .into_iter()
        .find(|a| a.id == RAPID_DEFAULT)
        .unwrap();
    let files = RapidOcrFiles::for_asset(&models.join("rapidocr"), &asset).unwrap();
    let mut session = load_session(&files, open_model).unwrap();
    let pixels = image::open(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.codex-tasks/samples/tiny-code-60lines.jpg"),
    )
    .unwrap()
    .into_rgba8();
    let frame = CapturedFrame {
        width: pixels.width(),
        height: pixels.height(),
        rgba: pixels.into_raw(),
    };
    let start = std::time::Instant::now();
    let lines = session.recognize_frame(&frame).unwrap();
    eprintln!("recognized={} elapsed={:?}", lines.len(), start.elapsed());
    assert_eq!(session.detector_runs, 2);
    assert_eq!(
        lines,
        session
            .recognize(&crate::encode_frame(&frame).unwrap())
            .unwrap()
    );
    assert_eq!(session.detector_runs, 4);
    assert_unique_lines(&lines);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.text == "Paste into Codex")
            .count(),
        1
    );
    for line in &lines {
        for p in line.bounds.points {
            assert!((0.0..=f64::from(frame.width)).contains(&p.x));
            assert!((0.0..=f64::from(frame.height)).contains(&p.y));
        }
    }
    // One independent anchor per source row. The partial label at the far
    // right of the title bar is not a numbered line.
    let anchors = [
        "parts",
        "pitfalls",
        "changed",
        "last",
        "instructions",
        "standing",
        "written",
        "global",
        "parallel",
        "part",
        "edit",
        "pitfalls",
        "syntax",
        "junior",
        "behalf",
        "checking",
        "surface",
        "tradeoffs",
        "code",
        "after",
        "code",
        "effects",
        "watch",
        "engineering",
        "quality",
        "default",
        "oversight",
        "tasks",
        "tasks",
        "key",
        "edges",
        "orders",
        "goal",
        "file",
        "packages",
        "dependencies",
        "equal",
        "better",
        "training",
        "branch",
        "worse",
        "stop",
        "loop",
        "advice",
        "goals",
        "found",
        "criteria",
        "tests",
        "first",
        "approach",
        "review",
        "schema",
        "structured",
        "wiki",
        "sources",
        "search",
        "index",
        "answers",
        "rules",
        "success",
    ];
    let mut seen = [false; 60];
    let mut matched = 0;
    for line in &lines {
        let (x, y, _, h) = line.bounds.bounding_rect();
        let centre = y + h / 2.;
        if centre < 28. {
            assert!(line.text == "Paste into Codex" || x > 540.);
            continue;
        }
        let index = ((centre - 38.4) / 8.12).round() as usize;
        assert!(index < anchors.len() && (centre - 38.4 - index as f64 * 8.12).abs() < 3.);
        assert!(!seen[index], "split row {}", index + 1);
        assert!(h <= 10., "merged row {}", index + 1);
        seen[index] = true;
        matched += usize::from(line.text.to_ascii_lowercase().contains(anchors[index]));
    }
    let count = seen.iter().filter(|&&s| s).count();
    eprintln!(
        "target lines {}/61, matched {matched}/60 anchors",
        count + 1
    );
    assert!(count >= 59);
    assert!(matched >= 50);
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

#[test]
#[ignore = "requires the five RapidOCR v3.10.0 script packs and ONNX Runtime"]
fn real_script_packs_decode() {
    let directory = PathBuf::from(std::env::var_os("BS_SCRIPT_MODELS").unwrap());
    for (id, classes, expected) in [
        ("rapidocr-v5-korean", 11947, "안녕하세요"),
        ("rapidocr-v5-th", 526, "สวัสดี"),
        ("rapidocr-v5-arabic", 749, "مرحبا"),
        ("rapidocr-v5-cyrillic", 852, "Привет мир"),
        ("rapidocr-v5-eslav", 519, "Привет мир"),
    ] {
        let asset = ModelPoolCatalog::default_assets()
            .into_iter()
            .find(|a| a.id == id)
            .unwrap();
        let files = RapidOcrFiles::for_asset(&directory, &asset).unwrap();
        let mut session = load_session(&files, |env, path| {
            let s = open_model(env, path)?;
            if path == files.recognizer {
                assert_eq!(
                    &**s.inputs()[0].dtype().tensor_shape().unwrap(),
                    &[-1, 3, -1, -1]
                );
                assert_eq!(s.outputs()[0].dtype().tensor_shape().unwrap()[2], classes);
            }
            Ok(s)
        })
        .unwrap();
        let script = if id == "rapidocr-v5-eslav" {
            "cyrillic"
        } else {
            id.trim_start_matches("rapidocr-v5-")
        };
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(format!("{script}.png"));
        let lines = session.recognize(&std::fs::read(sample).unwrap()).unwrap();
        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            [expected],
            "{id}"
        );
    }
}
