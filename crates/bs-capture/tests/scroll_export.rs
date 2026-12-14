use bs_capture::{
    CaptureRenderer,
    overlay_ui::{OverlayPainter, ScrollBar, ScrollPreviewCache},
};
use bs_core::{
    AnnotationDocument, FrameView, IntRect, MAX_SCROLL_HEIGHT, ScrollMatchOutcome, ScrollSession,
};
use std::{io::Cursor, time::Instant};

const WIDTH: u32 = 56;
const VIEW: u32 = 520;
const STRIDE: usize = WIDTH as usize * 4;

fn line(y: u32) -> [u8; STRIDE] {
    let mut bytes = [0; STRIDE];
    for (x, pixel) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let n = y.wrapping_mul(0x9e37_79b9) ^ (x as u32).wrapping_mul(0x85eb_ca6b);
        *pixel = [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255];
    }
    // An independently decodable 24-bit row number at the left edge.
    bytes[..3].copy_from_slice(&y.to_le_bytes()[..3]);
    bytes
}

fn render(top: u32) -> Vec<u8> {
    (top..top + VIEW)
        .map(line)
        .collect::<Vec<_>>()
        .into_flattened()
}

#[test]
fn incremental_preview_and_streamed_png_preserve_all_120000_scanlines() {
    let source = render(0);
    let mut stitched = ScrollSession::new(
        FrameView::rgba(WIDTH, VIEW, &source),
        MAX_SCROLL_HEIGHT,
        false,
    )
    .unwrap();
    let region = IntRect::new(620, 110, WIDTH as i32, VIEW as i32);
    let screen = IntRect::new(0, 0, 1280, 800);
    let bar = ScrollBar::new(region, screen, 1.);
    let fresh = || ScrollPreviewCache::new(region, screen, bar.bounds, 1.);
    let mut cached = fresh();
    let mut painter = OverlayPainter::default();
    let mut top = 0;
    let mut matches = Vec::new();
    let mut previews = Vec::new();
    while top + VIEW < MAX_SCROLL_HEIGHT {
        let next = (top + 390).min(MAX_SCROLL_HEIGHT - VIEW);
        let pixels = render(next);
        let tick = Instant::now();
        let outcome = stitched
            .append_frame(FrameView::rgba(WIDTH, VIEW, &pixels))
            .unwrap();
        matches.push(tick.elapsed().as_micros());
        assert!(
            matches!(outcome, ScrollMatchOutcome::Matched { shift_px, .. } if shift_px == next - top)
        );
        assert_eq!(stitched.total_height(), VIEW + next);
        top = next;
        if matches.len() % 8 == 1 || stitched.at_limit() {
            let tick = Instant::now();
            let (bounds, live) = cached.render(&mut painter, &stitched, None, false).unwrap();
            previews.push(tick.elapsed().as_micros());
            let (other, redraw) = fresh()
                .render(&mut painter, &stitched, None, false)
                .unwrap();
            assert_eq!(bounds, other);
            assert!(bounds.width <= 160 && bounds.height <= 480);
            assert!(live.data() == redraw.data(), "preview diverged at {top}");
        }
    }
    assert!(stitched.at_limit());
    let mut bytes = Vec::new();
    let tick = Instant::now();
    CaptureRenderer::render_scroll(&mut bytes, &stitched, &AnnotationDocument::default()).unwrap();
    let export_us = tick.elapsed().as_micros();
    let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
    assert_eq!(
        (reader.info().width, reader.info().height),
        (WIDTH, MAX_SCROLL_HEIGHT)
    );
    for y in 0..MAX_SCROLL_HEIGHT {
        let row = reader.next_row().unwrap().expect("missing scanline");
        let number = u32::from_le_bytes([row.data()[0], row.data()[1], row.data()[2], 0]);
        assert_eq!(number, y, "missing, repeated, or reordered row");
        assert_eq!(row.data(), line(y), "seam at {y}");
    }
    assert!(reader.next_row().unwrap().is_none());
    reader.finish().unwrap();
    for (stage, samples) in [("match", &mut matches), ("preview", &mut previews)] {
        samples.sort_unstable();
        let n = samples.len();
        eprintln!(
            "stage={stage} n={n} p50_us={} p95_us={} max_us={}",
            samples[(n * 50 - 1) / 100],
            samples[(n * 95 - 1) / 100],
            samples[n - 1]
        );
    }
    eprintln!(
        "png_bytes={} export_us={export_us} verified_rows={MAX_SCROLL_HEIGHT}",
        bytes.len()
    );
}
