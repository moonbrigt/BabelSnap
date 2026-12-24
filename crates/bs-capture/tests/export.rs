use bs_capture::{CaptureRenderer, TallPngEncoder};
use bs_core::*;
use std::io::Cursor;

fn decode(bytes: Vec<u8>) -> (u32, u32, Vec<u8>) {
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    let mut result = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut result).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    reader.finish().unwrap();
    (info.width, info.height, result)
}
fn sample(x: u32, y: u32) -> [u8; 4] {
    [x as u8, y as u8, (y >> 8) as u8, ((y >> 16) + 110) as u8]
}
#[test]
fn streams_70000_rows_and_decodes_both_sides_of_each_boundary() {
    let mut png = Vec::new();
    TallPngEncoder::encode(&mut png, 16, 70_000, |rows| {
        for start in (0..70_000u32).step_by(97) {
            let band: Vec<_> = (start..(start + 97).min(70_000))
                .flat_map(|y| (0..16).flat_map(move |x| sample(x, y)))
                .collect();
            rows.write_band(&band)?;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(&png[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 70000);
    let (w, h, rgba) = decode(png);
    assert_eq!((w, h), (16, 70_000));
    for y in [0, 96, 97, 32767, 32768, 65535, 65536, 69999] {
        for x in [0, 7, 15] {
            let i = ((y * w + x) * 4) as usize;
            assert_eq!(&rgba[i..i + 4], &sample(x, y));
        }
    }
}
#[test]
fn annotated_export_paints_below_row_65536() {
    let (w, h) = (16, 70000);
    let src = grid(w, h);
    let session = ScrollSession::new(FrameView::rgba(w, h, &src), h, false).unwrap();
    let mut doc = AnnotationDocument::default();
    doc.push_gesture(AnnotationItem {
        id: 1,
        style: Default::default(),
        kind: AnnotationKind::Brush {
            points: vec![p(4, 69993), p(12, 69993)],
        },
    });
    let mut png = Vec::new();
    CaptureRenderer::render_scroll(&mut png, &session, &doc).unwrap();
    let (width, height, out) = decode(png);
    assert_eq!((width, height), (w, h));
    let i = ((69993 * w + 8) * 4) as usize;
    assert_eq!(&out[i..i + 4], &[255, 48, 48, 255]);
    assert_eq!(
        &out[..65536 * w as usize * 4],
        &src[..65536 * w as usize * 4]
    );
}

#[test]
fn rejects_short_long_or_wrong_width_bands() {
    for bytes in [3, 4, 9, 12] {
        let mut png = Vec::new();
        assert!(TallPngEncoder::encode(&mut png, 1, 2, |w| w.write_band(&vec![0; bytes])).is_err());
    }
    let s = ScrollStrip {
        width: 2,
        height: 1,
        pixels_rgba: vec![0; 8],
    };
    assert!(TallPngEncoder::encode_strips(Vec::new(), 1, 2, [&s]).is_err());
}
fn p(x: i32, y: i32) -> IntPoint {
    IntPoint::new(x, y)
}
fn test_doc() -> AnnotationDocument {
    use AnnotationKind::*;
    let mut doc = AnnotationDocument::default();
    for (i, kind) in [
        Rectangle {
            rect: IntRect::new(3, 5, 14, 15),
        },
        Ellipse {
            rect: IntRect::new(25, 5, 15, 15),
        },
        Arrow {
            start: p(47, 18),
            end: p(67, 7),
        },
        Brush {
            points: vec![p(3, 34), p(8, 27), p(18, 35)],
        },
        Mosaic {
            points: vec![p(24, 32), p(41, 32)],
            stroke_width: 12.,
            block_size: 4,
        },
        Text {
            origin: p(45, 24),
            text: "汉字".into(),
            font_size: 16.,
        },
        Emoji {
            center: p(86, 15),
            glyph: "😀".into(),
            size: 18.,
        },
    ]
    .into_iter()
    .enumerate()
    {
        doc.push_gesture(AnnotationItem {
            id: i as u64,
            style: Default::default(),
            kind,
        });
    }
    doc
}
fn grid(w: u32, h: u32) -> Vec<u8> {
    (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| [x as u8, y as u8, 160, 255]))
        .collect()
}
#[test]
fn seven_tools_draw_locally_with_antialiasing_and_opaque_cells() {
    let (w, h) = (100, 50);
    let src = grid(w, h);
    let mut out = src.clone();
    CaptureRenderer::render_rgba(w, h, &mut out, &test_doc()).unwrap();
    let index = |x: u32, y: u32| ((y * w + x) * 4) as usize;
    for (x, y, ww, hh) in [
        (2, 4, 17, 18),
        (24, 4, 18, 18),
        (46, 5, 23, 16),
        (2, 25, 18, 12),
        (22, 28, 20, 8),
        (45, 24, 31, 17),
        (77, 6, 18, 18),
    ] {
        assert!(
            (y..y + hh).any(|j| (x..x + ww).any(|i| out[index(i, j)] != src[index(i, j)])),
            "empty at {x},{y}"
        );
    }
    assert!(
        out.as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .any(|(i, c)| i / 100 < 22 && i % 100 > 23 && i % 100 < 42 && c[2] > 48 && c[2] < 160)
    );
    for y in 32..36 {
        for x in 28..32 {
            assert_eq!(
                &out[index(x, y)..index(x, y) + 4],
                &out[index(28, 32)..index(28, 32) + 4]
            );
        }
    }
    assert_eq!(&out[index(0, 42)..], &src[index(0, 42)..]);
}
#[test]
fn mosaic_hides_source_color_and_alpha_across_band_boundaries() {
    let mut doc = AnnotationDocument::default();
    doc.push_gesture(AnnotationItem {
        id: 1,
        style: Default::default(),
        kind: AnnotationKind::Mosaic {
            points: vec![p(8, 64), p(88, 64)],
            stroke_width: 28.,
            block_size: 9,
        },
    });
    let render = |pixel: [u8; 4]| {
        let mut rgba = pixel.repeat(96 * 96);
        CaptureRenderer::render_rgba(96, 96, &mut rgba, &doc).unwrap();
        rgba
    };
    let dark = render([0, 0, 0, 0]);
    let light = render([255; 4]);
    for y in 52..76 {
        for x in 8..88 {
            let i = (y * 96 + x) * 4;
            assert_eq!(dark[i..i + 4], light[i..i + 4]);
            assert_eq!(dark[i + 3], 255);
        }
    }
    assert_ne!(dark[..4], light[..4]);
}
#[test]
fn cropped_scroll_export_preserves_every_annotated_pixel() {
    let (w, h) = (100, 202);
    let src = grid(w, h);
    let mut doc = test_doc();
    let mut add = |id, kind| {
        doc.push_gesture(AnnotationItem {
            id,
            kind,
            style: Default::default(),
        });
    };
    add(
        20,
        AnnotationKind::Arrow {
            start: p(0, 8),
            end: p(98, 180),
        },
    );
    add(
        21,
        AnnotationKind::Mosaic {
            points: vec![p(18, 42), p(82, 174)],
            stroke_width: 22.,
            block_size: 13,
        },
    );
    add(
        22,
        AnnotationKind::Mosaic {
            points: vec![p(80, 32), p(18, 158)],
            stroke_width: 17.,
            block_size: 7,
        },
    );
    add(
        23,
        AnnotationKind::Text {
            origin: p(4, 52),
            text: "文字\nLabel".into(),
            font_size: 20.,
        },
    );
    let mut whole = src.clone();
    CaptureRenderer::render_rgba(w, h, &mut whole, &doc).unwrap();
    let mut session = ScrollSession::new(FrameView::rgba(w, h, &src), h, false).unwrap();
    session.crop_vertical(3, 192).unwrap();
    let mut bytes = Vec::new();
    CaptureRenderer::render_scroll(&mut bytes, &session, &doc).unwrap();
    let (width, height, rgba) = decode(bytes);
    assert_eq!((width, height), (w, 189));
    let stride = w as usize * 4;
    assert_eq!(rgba, whole[3 * stride..192 * stride]);
}
