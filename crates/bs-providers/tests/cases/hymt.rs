//! Local, opt-in test of the production router. The JSONL output contains
//! source and translated text and belongs in an isolated evaluation directory.
use super::{
    LocalLlamaRuntime, TestEnvironment, TranslationHttpClient, TranslationRouter, support,
};
use bs_core::ModelInstallState;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use bs_core::catalog::HY_MT as MODEL;

#[tokio::test]
#[ignore = "requires the built-in HY-MT weights, llama-server and authored evaluation inputs"]
async fn local_translation_corpus() {
    let path = |key| PathBuf::from(std::env::var_os(key).expect("missing evaluation path"));
    let model = path("BABELSNAP_HYMT").canonicalize().unwrap();
    let cases = BufReader::new(File::open(path("BABELSNAP_CORPUS")).unwrap());
    let env = TestEnvironment::new(false);
    let pool = env.store.pool().unwrap();
    let source = pool.asset(MODEL).unwrap().download.as_ref().unwrap();
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(&model).unwrap(), &mut hash).unwrap();
    assert_eq!(hex::encode(hash.finalize()), source.sha256);
    env.configure(
        MODEL,
        |asset| {
            asset.local_file_path = Some(model);
            asset.install_state = ModelInstallState::Ready;
        },
        &[],
    );
    let http = Arc::new(TranslationHttpClient::new().unwrap());
    let runtime = Arc::new(LocalLlamaRuntime::new(
        &env.paths.data_root,
        http.clone(),
        &env.store.general().unwrap(),
    ));
    let router = TranslationRouter::new(
        env.store.clone(),
        env.secrets.clone(),
        http,
        runtime.clone(),
    );
    let selected = env.store.pool().unwrap().asset(MODEL).unwrap().clone();
    let mut out = File::create_new(path("BABELSNAP_EVALUATION")).unwrap();
    let mut counts = (0, 0);
    for line in cases.lines() {
        let case: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let field = |key: &str| case[key].as_str().expect("missing text field");
        let req = support::translation(MODEL, field("text"), field("source"), field("target"));
        let cold = !runtime.status().await.running;
        let start = Instant::now();
        let result = if case["image_label"] == true {
            router.translate_image_label(&req, &selected).await
        } else {
            router.translate(&req).await
        };
        let ms = start.elapsed().as_millis();
        let mut row = json!({
            "id":field("id"),"split":field("split"),"source":req.source_language,
            "target":req.target_language,"text":req.text,"engine": MODEL,
            "version":source.sha256,"privacy":"local","cost":0,"ms":ms,
            "strategy":if std::env::var_os("BABELSNAP_HYMT_TRIAL").as_deref() == Some("1".as_ref()) {
                "hymt-single-user-greedy"
            } else {
                "default-chat"
            },
            "cold":cold,"rss_bytes":runtime.status().await.rss_bytes
        });
        match result {
            Ok(result) => {
                assert_eq!(req.target_language, result.target_language);
                row["output"] = result.translated_text.into();
                row["detected"] = result.detected_source_language.into();
                counts.0 += 1;
            }
            Err(_) => {
                counts.1 += 1;
                row["error"] = "inference failed".into();
            }
        }
        writeln!(out, "{row}").unwrap();
        if case["unload"] == true {
            runtime.unload().await.unwrap();
            assert!(!runtime.status().await.running);
        }
        if counts == (0, 2) {
            break;
        }
    }
    runtime.unload().await.unwrap();
    assert!(
        counts.0 > 0 && counts.1 == 0,
        "successes={}, failures={}",
        counts.0,
        counts.1
    );
}
