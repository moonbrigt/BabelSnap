//! Opt-in, local-only evaluation. See docs/quality.md.
use std::{
    env,
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use bs_core::{
    ModuleId, StartupOptions,
    catalog::{RAPID_DEFAULT, RAPID_V5_SERVER, RAPID_V6_MEDIUM, WINDOWS_NATIVE_OCR},
};
use bs_ocr::{OcrPoolRouter, RapidOcrSlot};
use bs_platform::{MemoryBlobProtector, NativeOcr, PlatformBundle};
use bs_providers::TranslationHttpClient;
use bs_storage::{AppDataPaths, JsonSettingsStore, SecretStore};
use sha2::{Digest, Sha256};

fn local_router(models: &Path, root: &Path) -> (OcrPoolRouter, Arc<JsonSettingsStore>) {
    let paths = AppDataPaths::resolve(&StartupOptions {
        isolated: true,
        data_root: Some(root.into()),
    })
    .unwrap();
    let settings = Arc::new(JsonSettingsStore::open(&paths).unwrap());
    let router = OcrPoolRouter::new(
        settings.clone(),
        Arc::new(SecretStore::new(
            &paths,
            Arc::new(MemoryBlobProtector::new().unwrap()),
        )),
        Arc::new(TranslationHttpClient::new().unwrap()),
        RapidOcrSlot::new(models, Duration::ZERO),
    );
    (router, settings)
}

fn field(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

#[tokio::test]
#[ignore = "requires local labeled images, OCR packages and a fresh report path"]
async fn evaluate_local_ocr() {
    let fixtures = PathBuf::from(env::var_os("BS_OCR_FIXTURES").expect("set BS_OCR_FIXTURES"));
    let models = PathBuf::from(
        env::var_os("BS_TEST_RAPIDOCR_MODELS_DIR").expect("set BS_TEST_RAPIDOCR_MODELS_DIR"),
    );
    let output = env::var_os("BS_OCR_REPORT").expect("set BS_OCR_REPORT");
    let manifest = fs::read(fixtures.join("images.jsonl")).unwrap();
    let manifest_sha256 = format!("{:x}", Sha256::digest(&manifest));
    // Keep the historical 60-image benchmark intact. The separate layout
    // corpus measures controlled variants once, without reloading a model.
    let layout = fixtures.join("L01.png").is_file() && !fixtures.join("I01.png").is_file();
    let count = std::str::from_utf8(&manifest).unwrap().lines().count();
    if layout {
        assert!((1..=99).contains(&count));
    } else {
        assert_eq!(count, 60);
    }
    let mut report = BufWriter::new(File::create_new(output).unwrap());
    writeln!(
        report,
        "engine,id,run,micros,status,x,y,width,height,text,png_sha256,manifest_sha256"
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (router, settings) = local_router(&models, temp.path());
    eprintln!(
        "Native languages: {:?}",
        PlatformBundle.available_languages()
    );
    let available = [
        WINDOWS_NATIVE_OCR,
        RAPID_DEFAULT,
        RAPID_V6_MEDIUM,
        RAPID_V5_SERVER,
    ];
    let subset = env::var("BS_OCR_ENGINES").ok();
    let selected = subset
        .as_deref()
        .map(|ids| ids.split(',').collect::<Vec<_>>())
        .unwrap_or_else(|| available.to_vec());
    assert!(
        selected.iter().all(|key| available.contains(key)),
        "unknown local engine"
    );
    for model in available.into_iter().filter(|key| selected.contains(key)) {
        let mut failures = 0;
        for index in 1..=count {
            let prefix = if layout { 'L' } else { 'I' };
            let id = format!("{prefix}{index:02}");
            let image = fs::read(fixtures.join(format!("{id}.png"))).unwrap();
            // Hash the same bytes that go into inference, outside the timed region.
            let hashes = format!("{:x},{manifest_sha256}", Sha256::digest(&image));
            let started = Instant::now();
            let result = router.recognize_with_model(model, "auto", &image).await;
            let elapsed = started.elapsed().as_micros();
            let Ok(result) = result else {
                failures += 1;
                writeln!(report, "{model},{id},image,{elapsed},error,,,,,,{hashes}").unwrap();
                continue;
            };
            assert_eq!(result.engine_id, model, "evaluation must never fall back");
            writeln!(
                report,
                "{model},{id},image,{elapsed},ok,,,,,{},{hashes}",
                field(&result.full_text)
            )
            .unwrap();
            for line in result.lines {
                let (x, y, w, h) = line.bounds.bounding_rect();
                writeln!(
                    report,
                    "{model},{id},line,,ok,{x},{y},{w},{h},{},{hashes}",
                    field(&line.text)
                )
                .unwrap();
            }
        }
        eprintln!("{model}: errors={failures}/{count}");
        if !layout && failures < count {
            // Same image; explicit PNG calls always infer again, even when warm.
            let image = fs::read(fixtures.join("I01.png")).unwrap();
            let hashes = format!("{:x},{manifest_sha256}", Sha256::digest(&image));
            for i in 0..35 {
                let run = if i < 5 && model != WINDOWS_NATIVE_OCR {
                    router.unload_local().await;
                    "reload"
                } else {
                    "warm"
                };
                let started = Instant::now();
                let result = router.recognize_with_model(model, "auto", &image).await;
                let elapsed = started.elapsed().as_micros();
                let status = if result.is_ok() { "ok" } else { "error" };
                writeln!(report, "{model},I01,{run},{elapsed},{status},,,,,,{hashes}").unwrap();
            }
            let mut binding = settings.pool().unwrap().bindings()[&ModuleId::Capture].clone();
            binding.ocr_model_id = Some(model.into());
            settings.bind_module(binding, false).unwrap();
            let pixels = image::load_from_memory(&image).unwrap().into_rgba8();
            let pinned = Arc::new(bs_ocr::CapturedFrame {
                width: pixels.width(),
                height: pixels.height(),
                rgba: pixels.into_raw(),
            });
            let first = router
                .recognize_frame(ModuleId::Capture, pinned.clone())
                .await
                .unwrap();
            assert_eq!(first.engine_id, model);
            for _ in 0..30 {
                let started = Instant::now();
                let repeated = router
                    .recognize_frame(ModuleId::Capture, pinned.clone())
                    .await
                    .unwrap();
                let elapsed = started.elapsed().as_micros();
                assert_eq!(
                    (&repeated.lines, &repeated.full_text),
                    (&first.lines, &first.full_text)
                );
                writeln!(report, "{model},I01,pinned,{elapsed},ok,,,,,,{hashes}").unwrap();
            }
        }
        router.unload_local().await;
        report.flush().unwrap();
    }
}
