mod support;

use std::{sync::Arc, time::Duration};

use bs_core::ModelInstallState;
use bs_platform::process_rss_bytes;
use bs_providers::{LocalLlamaRuntime, TranslationHttpClient, TranslationRouter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};

use support::{TestEnvironment, read_request, translation, write_response};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Use this executable as the child fixture so the test needs no runtime or model download.
    let args: Vec<_> = std::env::args_os().collect();
    if args.iter().any(|arg| arg == "--api-key") {
        // Even a broken owner-exit guard must not leave this fixture running.
        let _ = timeout(Duration::from_secs(30), llama_fixture(&args)).await;
        return;
    }

    timeout(Duration::from_secs(20), exercise_runtime())
        .await
        .unwrap();
    #[cfg(windows)]
    verify_abrupt_owner_exit();
    println!("llama-server mock lifecycle passed");
}

async fn llama_fixture(args: &[std::ffi::OsString]) {
    let flag = |name: &str| {
        let index = args.iter().position(|arg| arg == name).unwrap();
        args[index + 1].to_str().unwrap()
    };
    if std::path::Path::new(flag("--model")).ends_with("exit-47.gguf") {
        eprintln!("private fixture stderr");
        std::process::exit(47);
    }
    let pair = bs_core::catalog::vision_package(flag("--alias"));
    if let Some(package) = pair {
        let main = std::path::Path::new(flag("--model"));
        assert_eq!(main.file_name().unwrap(), package.model.name);
        assert_eq!(
            main.with_file_name(package.projector.name),
            std::path::Path::new(flag("--mmproj"))
        );
        assert_eq!(flag("--ctx-size"), "8192");
        assert_eq!(flag("--parallel"), "1");
        if flag("--alias") == bs_core::catalog::TRANSLATEGEMMA_4B {
            assert!(flag("--chat-template").contains("<start_of_turn>model"));
        }
    } else {
        assert_eq!(flag("--ctx-size"), "4096");
        assert!(!args.iter().any(|arg| arg == "--mmproj"));
    }
    let key = flag("--api-key");
    assert!(key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(flag("--host"), "127.0.0.1");
    let listener = TcpListener::bind(("127.0.0.1", flag("--port").parse::<u16>().unwrap()))
        .await
        .unwrap();
    let mut first_probe = true;
    loop {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_request(&mut socket).await;
        if request.path == "/health" {
            assert_eq!(request.method, "GET");
            let status = if first_probe { 503 } else { 200 };
            first_probe = false;
            write_response(&mut socket, status, "", b"{}").await;
            continue;
        }
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/chat/completions");
        assert!(request.headers["authorization"] == format!("Bearer {key}"));
        let value: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(value["model"], flag("--alias"));
        assert_eq!(value["stream"], false);
        if pair.is_some() {
            let turn = &value["messages"][0];
            assert_eq!(turn["role"], "user");
            let parts = &turn["content"];
            let image_index = if flag("--alias") == bs_core::catalog::HUNYUAN_OCR {
                assert_eq!(
                    parts[1]["text"],
                    "将图片中的文字翻译成简体中文，只输出译文。"
                );
                0
            } else {
                1
            };
            assert_eq!(value["temperature"], 0);
            assert!(
                parts[image_index]["image_url"]["url"]
                    .as_str()
                    .unwrap()
                    .starts_with("data:image/png;base64,")
            );
            if flag("--alias") == bs_core::catalog::TRANSLATEGEMMA_4B {
                let prompt = parts[0]["text"].as_str().unwrap();
                assert!(
                    prompt.contains("English (en)")
                        && prompt.contains("Simplified Chinese (zh-Hans)")
                        && prompt.contains("provided image")
                );
            }
            sleep(Duration::from_millis(120)).await;
            write_response(
                &mut socket,
                200,
                "",
                br#"{"choices":[{"finish_reason":"stop","message":{"content":"vision"}}]}"#,
            )
            .await;
            continue;
        }
        assert_eq!(value["messages"][0]["role"], "system");
        let content = value["messages"][1]["content"].as_str().unwrap();
        let translated = match content {
            "echo fixture token" => key.to_owned(),
            "fingerprint" => hex::encode(Sha256::digest(key)),
            _ => "本地译文".into(),
        };
        if content == "slow inference" {
            sleep(Duration::from_millis(300)).await;
        }
        let body = json!({"choices":[{"finish_reason":"stop","message":{"content":translated}}]})
            .to_string();
        write_response(&mut socket, 200, "", body.as_bytes()).await;
    }
}

async fn exercise_runtime() {
    use bs_platform::diagnostics;
    let env = TestEnvironment::new(false);
    let _session = diagnostics::start(&env.paths.data_root).unwrap();
    diagnostics::set_developer(&env.paths.data_root, true).unwrap();
    let http = Arc::new(TranslationHttpClient::with_timeout(Duration::from_millis(60)).unwrap());
    let runtime = Arc::new(LocalLlamaRuntime::with_options(
        env.paths.data_root.clone(),
        http.clone(),
        Some(std::env::current_exe().unwrap()),
        Duration::from_millis(100),
    ));
    let defaults = LocalLlamaRuntime::new(
        &env.paths.data_root,
        http.clone(),
        &env.store.general().unwrap(),
    );
    assert_eq!(defaults.status().await.idle_unload_secs, 60);
    let model_id = "local-qwen25-1.5b";
    let model_file = env.paths.data_root.join("mock.gguf");
    std::fs::write(&model_file, b"fixture").unwrap();
    env.configure(
        model_id,
        |asset| {
            asset.local_file_path = Some(model_file);
            asset.install_state = ModelInstallState::Ready;
        },
        &[],
    );
    let router = TranslationRouter::new(
        env.store.clone(),
        env.secrets.clone(),
        http,
        runtime.clone(),
    );
    // A real nonzero child exit must survive the generic runtime error mapping.
    let failed = env.paths.data_root.join("exit-47.gguf");
    std::fs::write(&failed, b"fixture").unwrap();
    env.configure(model_id, |asset| asset.local_file_path = Some(failed), &[]);
    assert!(
        router
            .translate(&translation(
                model_id,
                "private failure input",
                "auto",
                "zh-Hans"
            ))
            .await
            .is_err()
    );
    let report = diagnostics::archive().unwrap();
    assert!(
        report
            .errors
            .lines()
            .any(|line| line.contains("stage=ModelExit") && line.contains("exit=47"))
    );
    assert!(!report.logs.contains("private") && !report.logs.contains(".gguf"));
    env.configure(
        model_id,
        |asset| asset.local_file_path = Some(env.paths.data_root.join("mock.gguf")),
        &[],
    );
    let mut status_updates = runtime.subscribe();
    let request = translation(model_id, "slow inference", "auto", "zh-Hans");
    let result = router.translate(&request).await.unwrap();
    assert_eq!(result.translated_text, "本地译文");
    let status = runtime.status().await;
    assert!(status.running);
    assert_eq!(status.model_id.as_deref(), Some(model_id));
    assert!(status.pid.is_some());
    assert!(status.rss_bytes.is_some_and(|bytes| bytes > 0));
    assert!(status.last_used_unix_ms.is_some());
    #[cfg(windows)]
    if std::env::args_os().any(|arg| arg == "--abrupt-owner") {
        // Keep the model loaded until the parent terminates this owner.
        println!("{}", status.pid.unwrap());
        std::io::Write::flush(&mut std::io::stdout()).unwrap();
        std::thread::sleep(Duration::from_secs(12));
        panic!("the parent did not terminate its fixture");
    }
    assert!(status_updates.borrow_and_update().running);
    while status_updates.borrow().running {
        status_updates.changed().await.unwrap();
    }
    assert!(!runtime.status().await.running);

    runtime.set_idle_timeout(Duration::ZERO).await;
    let request = translation(model_id, "echo fixture token", "auto", "zh-Hans");
    assert!(router.translate(&request).await.is_err());
    let fingerprint = translation(model_id, "fingerprint", "auto", "zh-Hans");
    let first_key = router
        .translate(&fingerprint)
        .await
        .unwrap()
        .translated_text;
    let running = runtime.status().await;
    sleep(Duration::from_millis(250)).await;
    assert_eq!(runtime.status().await.pid, running.pid);
    runtime.unload().await.unwrap();
    assert!(!runtime.status().await.running);
    runtime.unload().await.unwrap();

    assert!(router.test_connection(model_id).await.ok);
    let next_key = router
        .translate(&fingerprint)
        .await
        .unwrap()
        .translated_text;
    assert_ne!(first_key, next_key);
    exercise_vision(&env, &router).await;
    let archive = diagnostics::archive().unwrap();
    assert!(archive.logs.contains("stage=ModelHealth"));
    assert!(archive.logs.contains("stage=ModelStop"));
    assert!(
        archive
            .logs
            .lines()
            .any(|line| line.starts_with("vision ") && line.contains("outcome=ok"))
    );
    for secret in [
        &first_key[..],
        &next_key,
        "data:image",
        "echo fixture token",
        "本地译文",
        "127.0.0.1",
    ] {
        assert!(!archive.logs.contains(secret));
    }
    assert!(router.test_connection(model_id).await.ok);
    assert_eq!(runtime.status().await.model_id.as_deref(), Some(model_id));
    let child_pid = runtime.status().await.pid.unwrap();
    drop(router);
    drop(runtime);
    while process_rss_bytes(child_pid).is_some_and(|rss| rss > 0) {
        sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(windows)]
fn verify_abrupt_owner_exit() {
    use std::io::{BufRead, BufReader};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::{Command, Stdio};
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        Storage::FileSystem::SYNCHRONIZE,
        System::Threading::{OpenProcess, WaitForSingleObject},
    };

    // Keep the temporary files under the surviving test's ownership.
    let directory = tempfile::tempdir().unwrap();
    let mut owner = Command::new(std::env::current_exe().unwrap())
        .arg("--abrupt-owner")
        .env("TMP", directory.path())
        .env("TEMP", directory.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(owner.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let pid: u32 = line.trim().parse().unwrap();
    // SAFETY: only request synchronization access to the fixture process.
    let raw = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    assert!(!raw.is_null());
    // SAFETY: OpenProcess returned a new owned handle.
    let model = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: keep this exact process handle alive across both waits.
    let wait = |ms| unsafe { WaitForSingleObject(model.as_raw_handle(), ms) };
    assert_eq!(wait(0), windows_sys::Win32::Foundation::WAIT_TIMEOUT);
    owner.kill().unwrap();
    assert!(!owner.wait().unwrap().success());
    assert_eq!(wait(4000), WAIT_OBJECT_0, "local model survived its owner");
    println!("abrupt owner exit reaped the local model");
}

async fn exercise_vision(env: &TestEnvironment, router: &TranslationRouter) {
    use bs_core::{CaptureTranslationMode, ModuleId, catalog::*};
    let runtime = router.local_runtime();
    let mut last = runtime.status().await.pid;
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0\x90wS\xde";
    for id in [HUNYUAN_OCR, TRANSLATEGEMMA_4B] {
        let pair = vision_package(id).unwrap();
        let dir = env.paths.models_dir.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        for file in [pair.model, pair.projector] {
            std::fs::File::create(dir.join(file.name))
                .unwrap()
                .set_len(file.size)
                .unwrap();
        }
        env.configure(
            id,
            |asset| {
                asset.local_file_path = Some(dir.join(pair.model.name));
                asset.install_state = ModelInstallState::Ready;
            },
            &[],
        );
        let mut binding = env.store.pool().unwrap().bindings()[&ModuleId::Capture].clone();
        binding.capture_mode = CaptureTranslationMode::Vision;
        binding.vision_model_id = Some(id.into());
        binding.source_language = "en".into();
        binding.target_language = "zh-Hans".into();
        env.store.bind_module(binding.clone(), false).unwrap();
        let pool = env.store.pool().unwrap();
        let asset = pool.capture_vision_model().unwrap();
        let translate = || router.translate_capture_image(&binding, asset, png);
        assert_eq!(translate().await.unwrap().translated_text, "vision");
        let current = runtime.status().await;
        assert_ne!(last, current.pid);
        last = current.pid;
        assert_eq!(translate().await.unwrap().translated_text, "vision");
        assert_eq!(runtime.status().await.pid, last);
        std::fs::remove_file(dir.join(pair.projector.name)).unwrap();
        assert!(translate().await.is_err());
    }
    runtime.unload().await.unwrap();
    assert!(!runtime.status().await.running);
}
