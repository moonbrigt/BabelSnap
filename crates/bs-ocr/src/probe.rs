use std::sync::OnceLock;

const WIDTH: u32 = 220;
const HEIGHT: u32 = 64;
// Antialiased grayscale pixels preserve the letter edges used by WinRT OCR.
const HELLO_PIXELS: &[u8; (WIDTH * HEIGHT) as usize] = include_bytes!("../assets/hello-gray8.raw");

pub fn probe_png() -> &'static [u8] {
    static PROBE: OnceLock<Vec<u8>> = OnceLock::new();
    PROBE.get_or_init(|| {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, WIDTH, HEIGHT);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("probe PNG header");
        writer
            .write_image_data(HELLO_PIXELS)
            .expect("probe PNG pixels");
        writer.finish().expect("probe PNG completion");
        bytes
    })
}
