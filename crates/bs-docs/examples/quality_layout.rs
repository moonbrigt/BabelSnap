//! Re-evaluate actual OCR coordinates offline. No recognizer or provider is called.
use std::{error::Error, fs, io::Write, path::PathBuf};

use bs_core::{ModelPoolCatalog, OcrLine, OcrPage, OcrQuad};
use bs_docs::{ImageTranslationService, InPlaceImageRenderer, RenderedImage};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Sample {
    engine: String,
    id: String,
    lines: Vec<Row>,
    full: String,
    source: Option<String>,
    target: Option<String>,
    #[serde(default)]
    reorder: bool,
    #[serde(default)]
    paragraphs: Vec<serde_json::Value>,
    translations: Option<Vec<String>>,
    individual: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Row {
    text: String,
    #[serde(rename = "box")]
    bounds: [f64; 4],
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [images, inputs, output] = args.as_slice() else {
        return Err("usage: quality_layout <fixtures> <rows.jsonl> <new-directory>".into());
    };
    fs::create_dir(output)?;
    let model = ModelPoolCatalog::default_assets()
        .into_iter()
        .find(|model| model.id == bs_core::catalog::HY_MT)
        .ok_or("missing local translation model descriptor")?;
    let mut report = fs::File::create_new(output.join("layout.jsonl"))?;
    for row in fs::read_to_string(inputs)?.lines() {
        let Sample {
            engine,
            id,
            lines,
            full,
            source: language,
            target,
            reorder,
            paragraphs: expected,
            translations,
            individual,
        } = serde_json::from_str(row)?;
        if !id.starts_with(['I', 'L'])
            || id.len() != 3
            || !id[1..].bytes().all(|b| b.is_ascii_digit())
            || engine.is_empty()
            || !engine
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("expected an image ID and a local engine name".into());
        }
        let bytes = fs::read(images.join(format!("{id}.png")))?;
        bs_core::validate_image_payload(&bytes)?;
        let source = image::load_from_memory(&bytes)?.into_rgba8();
        let mut original = Vec::new();
        for line in lines {
            let [x, y, right, bottom] = line.bounds;
            if right <= x || bottom <= y || line.text.trim().is_empty() {
                return Err(format!("{id}: empty line or invalid OCR box").into());
            }
            original.push(OcrLine {
                text: line.text,
                bounds: OcrQuad::from_rect(x, y, right - x, bottom - y),
                confidence: None,
            });
        }
        let (ordered, full) = if reorder {
            OcrPage::new(original).finish(Some((source.width(), source.height(), source.as_raw())))
        } else {
            (original, full)
        };
        let lines: Vec<_> = ordered
            .iter()
            .map(|line| {
                let (x, y, w, h) = line.bounds.bounding_rect();
                json!({"text":line.text,"box":[x,y,x+w,y+h]})
            })
            .collect();
        let paragraphs: Vec<_> = ImageTranslationService::paragraphs(
            &ordered,
            language.as_deref().unwrap_or("auto"),
            target.as_deref().unwrap_or("zh-Hans"),
            &model,
        )
        .into_iter()
        .map(|p| {
            let (prefix, body) = p.translation_parts();
            let mut value =
                json!({"text":body,"start":p.lines.start,"end":p.lines.end,"verbatim":p.verbatim});
            if !prefix.is_empty() {
                value["prefix"] = json!(prefix);
            }
            value
        })
        .collect();
        let mut omitted = None;
        if let Some(translations) = translations {
            if expected != paragraphs {
                return Err(format!("{id}: stale paragraph layout").into());
            }
            let save = |mode: &str, rendered: RenderedImage| -> Result<(), Box<dyn Error>> {
                let path = output.join(format!("{engine}-{id}-{mode}.png"));
                fs::File::create_new(&path)?.write_all(&rendered.png_bytes)?;
                let reopened = image::open(path)?.into_rgba8();
                if reopened.dimensions() != source.dimensions()
                    || reopened.as_raw() != &rendered.rgba_bytes
                {
                    return Err(format!("{id}: image did not round trip").into());
                }
                Ok(())
            };
            let (rendered, count) =
                InPlaceImageRenderer::render_paragraphs(&bytes, &ordered, &translations)?;
            omitted = Some(count);
            save("paragraph", rendered)?;
            if let Some(rows) = individual {
                if rows.len() != ordered.len() {
                    return Err(format!("{id}: incomplete line translations").into());
                }
                let overlays: Vec<_> = ordered.into_iter().zip(rows).collect();
                save("line", InPlaceImageRenderer::render(&bytes, &overlays)?)?;
            }
        }
        writeln!(
            report,
            "{}",
            json!({"id":id,"engine":engine,"source":language,"target":target,"lines":lines,"full":full,"paragraphs":paragraphs,"omitted":omitted})
        )?;
    }
    Ok(())
}
