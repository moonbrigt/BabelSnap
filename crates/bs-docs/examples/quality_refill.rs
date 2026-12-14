//! Render local, pre-translated OCR rows for visual inspection. No service calls.
use std::{error::Error, fs, io::Write, path::PathBuf};

use bs_core::{OcrLine, OcrQuad};
use bs_docs::InPlaceImageRenderer;
use serde::Deserialize;

#[derive(Deserialize)]
struct Sample {
    id: String,
    lines: Vec<Line>,
}

#[derive(Deserialize)]
struct Line {
    text: String,
    #[serde(rename = "box")]
    bounds: [f64; 4],
    output: String,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [images, inputs, output] = args.as_slice() else {
        return Err("usage: quality_refill <fixtures> <rows.jsonl> <new-directory>".into());
    };
    fs::create_dir(output)?;
    let manifest = fs::read_to_string(inputs)?;
    for row in manifest.lines() {
        let Sample { id, lines } = serde_json::from_str(row)?;
        if !id.starts_with('I')
            || id.len() != 3
            || !id[1..].bytes().all(|b| b.is_ascii_digit())
            || lines.is_empty()
        {
            return Err("expected an image ID and at least one translated row".into());
        }
        let name = format!("{id}.png");
        let bytes = fs::read(images.join(&name))?;
        let source = image::load_from_memory(&bytes)?.into_rgba8();
        let mut overlays = Vec::new();
        for line in lines {
            let [x, y, right, bottom] = line.bounds;
            if x < 0.
                || y < 0.
                || right <= x
                || bottom <= y
                || right > f64::from(source.width())
                || bottom > f64::from(source.height())
                || line.output.trim().is_empty()
            {
                return Err(format!("{id}: missing result or invalid box").into());
            }
            let original = OcrLine {
                text: line.text,
                bounds: OcrQuad::from_rect(x, y, right - x, bottom - y),
                confidence: None,
            };
            overlays.push((original, line.output));
        }
        let image = InPlaceImageRenderer::render(&bytes, &overlays)?;
        let path = output.join(name);
        fs::File::create_new(&path)?.write_all(&image.png_bytes)?;
        let reopened = image::open(&path)?.into_rgba8();
        if source.dimensions() != reopened.dimensions() || reopened.as_raw() != &image.rgba_bytes {
            return Err(format!("{id}: image did not round trip").into());
        }
        println!(
            "{id} {}x{} rows={}",
            image.width,
            image.height,
            overlays.len()
        );
    }
    Ok(())
}
