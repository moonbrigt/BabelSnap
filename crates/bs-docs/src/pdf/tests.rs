use std::{fmt::Write as _, fs, process::Output};

use super::*;

#[tokio::test]
async fn pdf_worker_spawn_failure_keeps_os_code_and_no_private_path() {
    use bs_platform::diagnostics;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _session = diagnostics::start(root).unwrap();
    diagnostics::set_developer(root, true).unwrap();
    let worker = PdfDocumentTranslator {
        python: root.join("private-pdf-runtime-missing"),
        font: root.join("private-font"),
        site: root.join("private-site"),
    };
    let result = worker
        .run(
            root,
            Operation::Extract,
            &CancellationToken::new(),
            |_, _| {},
        )
        .await;
    assert!(matches!(result, Err(DocsError::PdfExtract)));
    let archive = diagnostics::archive().unwrap();
    assert!(
        archive
            .errors
            .lines()
            .any(|line| line.contains("stage=PdfExtract") && line.contains(" os="))
    );
    assert!(!archive.logs.contains("private-"));
    assert!(!archive.logs.contains(&*root.to_string_lossy()));
}

fn pdf(objects: &[String]) -> String {
    let mut data = "%PDF-1.4\n".to_owned();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(data.len());
        writeln!(data, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
    }
    let xref = data.len();
    writeln!(data, "xref\n0 {}\n0000000000 65535 f ", objects.len() + 1).unwrap();
    for offset in offsets {
        writeln!(data, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        data,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF",
        objects.len() + 1
    )
    .unwrap();
    data
}

fn text_pdf() -> String {
    let content = "BT /F1 16 Tf 40 160 Td (Hello) Tj ET\n";
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 220] /Resources 6 0 R /Contents 5 0 R >>"
            .into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        ),
        "<< /Font << /F1 4 0 R >> >>".into(),
    ])
}

pub(crate) fn raster_pdf(pages: usize, side: usize) -> String {
    let ids = (3..3 + pages)
        .map(|i| format!("{i} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!("<< /Type /Pages /Kids [{ids}] /Count {pages} >>"),
    ];
    objects.extend((0..pages).map(|_| {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {side} {side}] /Resources << >> >>")
    }));
    pdf(&objects)
}

#[test]
fn missing_or_incomplete_runtime_has_actionable_error() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("site")).unwrap();
    assert!(matches!(
        PdfDocumentTranslator::resolve_from([dir.path().into()]),
        Err(DocsError::PdfRuntimeMissing)
    ));
}

fn runtime(root: &Path) -> Option<PdfDocumentTranslator> {
    let result = PdfDocumentTranslator::resolve(root);
    if std::env::var_os("BABELSNAP_PDF_RUNTIME").is_some() {
        Some(result.expect("explicit PDF runtime must be usable"))
    } else {
        result.ok()
    }
}

#[tokio::test]
async fn offline_worker_roundtrip_and_utf8_korean() {
    let root = tempfile::tempdir().unwrap();
    let Some(worker) = runtime(root.path()) else {
        return;
    };
    let stop = CancellationToken::new();
    fs::write(root.path().join("input.pdf"), text_pdf()).unwrap();
    let mut progress = Vec::new();
    let mut input = worker
        .extract(root.path(), &stop, |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap();
    assert_eq!(progress, [(1, 1)]);
    assert_eq!(input.units.len(), 1);
    input.units[0].source_text = Some(std::mem::replace(
        &mut input.units[0].text,
        "한글 译 Hello".into(),
    ));
    let plan = PdfPlan {
        text: input.units,
        images: Vec::new(),
    };
    worker
        .refill(root.path(), plan, &stop, |_, _| {})
        .await
        .unwrap();
    let output = fs::read(root.path().join("output.pdf")).unwrap();
    assert!(output.starts_with(b"%PDF-") && output.len() < 32_000);
    assert!(
        output
            .windows(b"/FlateDecode".len())
            .any(|value| value == b"/FlateDecode")
    );
    fs::write(root.path().join("input.pdf"), output).unwrap();
    let recovered = worker.extract(root.path(), &stop, |_, _| {}).await.unwrap();
    let text = recovered
        .units
        .into_iter()
        .map(|unit| unit.text)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("한글") && text.contains("译 Hello"), "{text}");
}

#[tokio::test]
async fn narrow_scan_puts_undrawn_image_translations_on_the_following_page() {
    let root = tempfile::tempdir().unwrap();
    let Some(worker) = runtime(root.path()) else {
        return;
    };
    let stop = CancellationToken::new();
    fs::write(root.path().join("input.pdf"), raster_pdf(1, 96)).unwrap();
    let mut document = worker.extract(root.path(), &stop, |_, _| {}).await.unwrap();
    assert_eq!(document.images.len(), 1);
    assert!(document.images[0].continuation.is_empty());
    document.images[0].continuation =
        vec!["Full translation 17".into(), "Read the final row.".into()];
    let plan = PdfPlan {
        text: document.units,
        images: document.images,
    };
    worker
        .refill(root.path(), plan, &stop, |_, _| {})
        .await
        .unwrap();
    fs::copy(
        root.path().join("output.pdf"),
        root.path().join("input.pdf"),
    )
    .unwrap();
    let mut total = 0;
    let recovered = worker
        .extract(root.path(), &stop, |_, pages| total = pages)
        .await
        .unwrap();
    assert_eq!(total, 2);
    let notes = recovered
        .units
        .iter()
        .filter(|unit| unit.page == 1)
        .map(|unit| unit.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        notes.contains("Full translation 17") && notes.contains("Read the final row."),
        "{notes}"
    );
}

async fn run_fixture(
    worker: &PdfDocumentTranslator,
    root: &Path,
    args: &[&std::ffi::OsStr],
) -> Output {
    let mut command = Command::new(&worker.python);
    command
        .arg("-B")
        .args(args)
        .current_dir(root)
        .env("PYTHONPATH", &worker.site)
        .env("PYTHONNOUSERSITE", "1")
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let result = timeout(Duration::from_secs(60), command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    result
}

#[tokio::test]
async fn v1_pdf_regressions_and_compact_110_line_benchmark() {
    let root = tempfile::tempdir().unwrap();
    let Some(worker) = runtime(root.path()) else {
        return;
    };
    let engine = root.path().join("pdf_engine.py");
    let fixture = root.path().join("pdf_perf_regression.py");
    fs::write(&engine, ENGINE).unwrap();
    fs::write(
        &fixture,
        include_bytes!("../../tests/fixtures/pdf_perf_regression.py"),
    )
    .unwrap();
    let args = [
        fixture.as_os_str(),
        engine.as_os_str(),
        worker.font.as_os_str(),
    ];
    run_fixture(&worker, root.path(), &args).await;
    let mut benchmark = args.to_vec();
    benchmark.push(root.path().as_os_str());
    let result = run_fixture(&worker, root.path(), &benchmark).await;
    let bytes = fs::metadata(root.path().join("benchmark-output.pdf"))
        .unwrap()
        .len();
    eprintln!(
        "110 PDF overlays: {}",
        String::from_utf8_lossy(&result.stdout).trim()
    );
    assert!(bytes < 16_000, "{bytes} bytes");
}

#[tokio::test]
async fn maps_real_worker_errors_and_raster_budgets() {
    let root = tempfile::tempdir().unwrap();
    let Some(worker) = runtime(root.path()) else {
        return;
    };
    let stop = CancellationToken::new();
    fs::write(root.path().join("input.pdf"), b"invalid PDF").unwrap();
    assert!(matches!(
        worker.extract(root.path(), &stop, |_, _| {}).await,
        Err(DocsError::PdfExtract)
    ));
    for (pages, side) in [(1, 3000), (6, 2700)] {
        fs::write(root.path().join("input.pdf"), raster_pdf(pages, side)).unwrap();
        assert!(matches!(
            worker.extract(root.path(), &stop, |_, _| {}).await,
            Err(DocsError::PdfBudget)
        ));
        assert!(!root.path().join("result.json").exists());
    }

    // The worker must stop consuming images at the encoded-byte budget.
    let code = r#"
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import pdf_engine as worker
from PIL import Image
def images(*args):
    with Image.new('RGB', (150, 150), 'red') as image:
        yield 'first', 0, image, []
    raise AssertionError('consumed another image after budget exhausted')
worker.extract_text = lambda path: (page for page in ())
worker.extract_images = images
target = Path('result.json')
try:
    worker.write_extraction(Path('input.pdf'), target, max_bytes=256)
except worker.ExtractionLimitError:
    assert not target.exists()
else:
    raise AssertionError('extraction accepted an oversized image')
"#;
    run_fixture(
        &worker,
        root.path(),
        &["-c".as_ref(), code.as_ref(), root.path().as_os_str()],
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn posix_python_protocol_progress_errors_and_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let python = PathBuf::from("/usr/bin/python3");
    assert!(python.is_file(), "Unix protocol tests need system Python 3");
    let worker = PdfDocumentTranslator {
        python,
        font: root.path().join("font.ttf"),
        site: root.path().into(),
    };
    let script = root.path().join("pdf_engine.py");
    let token = CancellationToken::new();
    fs::write(
        &script,
        r#"
import os, sys
from pathlib import Path
assert sys.argv[2] == 'extract-pdf'
assert Path(sys.argv[1]).resolve() == Path.cwd()
assert Path(sys.argv[3]).resolve() == Path.cwd() / 'font.ttf'
assert Path(os.environ['PYTHONPATH']).resolve() == Path.cwd()
assert os.environ['PYTHONNOUSERSITE'] == '1'
print('[1,2]', flush=True)
"#,
    )
    .unwrap();
    let mut progress = Vec::new();
    worker
        .run(root.path(), Operation::Extract, &token, |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap();
    assert_eq!(progress, [(1, 2)]);
    fs::write(&script, "import sys\nsys.exit(3)\n").unwrap();
    assert!(matches!(
        worker
            .run(root.path(), Operation::Extract, &token, |_, _| {})
            .await,
        Err(DocsError::PdfBudget)
    ));
    assert!(matches!(
        worker
            .run(root.path(), Operation::Refill, &token, |_, _| {})
            .await,
        Err(DocsError::PdfRefill)
    ));
    fs::write(
        &script,
        "import time\nprint('[1,2]', flush=True)\ntime.sleep(30)\n",
    )
    .unwrap();
    let result = timeout(
        Duration::from_secs(5),
        worker.run(root.path(), Operation::Extract, &token, |_, _| {
            token.cancel()
        }),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(DocsError::Cancelled)));
}
