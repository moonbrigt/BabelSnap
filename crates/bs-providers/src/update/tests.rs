use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Instant,
};

use super::*;

const TAG: &str = "v0.1.3";

fn mock(
    count: usize,
    mut respond: impl FnMut(&str, &mut TcpStream) + Send + 'static,
) -> (TranslationHttpClient, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        for _ in 0..count {
            let start = Instant::now();
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            start.elapsed() < Duration::from_secs(12),
                            "missing mock request"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap().to_owned();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            respond(&path, &mut socket);
        }
    });
    let mut http = TranslationHttpClient::new().unwrap();
    for origin in [
        "https://api.github.com",
        "https://github.com",
        "https://release-assets.githubusercontent.com",
    ] {
        http = http.with_origin_override(origin, &base).unwrap();
    }
    (http, server)
}

fn reply(socket: &mut TcpStream, status: &str, body: &[u8]) {
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    socket.write_all(body).unwrap();
}

fn release(portable: &str) -> String {
    serde_json::json!({
        "tag_name": TAG,
        "html_url": "https://untrusted.example/",
        "body": "## Changes\n- **Portable update**",
        "assets": [
            {"name": InstallKind::Portable.asset_name(TAG), "browser_download_url": portable},
            {"name": MANIFEST_NAME, "browser_download_url": format!("{UPDATE_RELEASES_PAGE_URL}/download/{TAG}/{MANIFEST_NAME}")},
        ],
    }).to_string()
}

#[tokio::test]
async fn current_missing_and_untrusted_releases() {
    let (http, server) = mock(3, {
        let mut calls = 0;
        move |_, socket| {
            calls += 1;
            if calls == 2 {
                reply(socket, "404 Not Found", b"");
            } else {
                reply(
                    socket,
                    "200 OK",
                    release("http://github.com/download").as_bytes(),
                );
            }
        }
    });
    assert_eq!(
        check_latest_release(&http, "0.1.3").await,
        UpdateCheckOutcome::UpToDate
    );
    assert_eq!(
        check_latest_release(&http, "0.1.2").await,
        UpdateCheckOutcome::NoReleasePublished
    );
    let UpdateCheckOutcome::Available(release) = check_latest_release(&http, "0.1.2").await else {
        panic!("expected release")
    };
    assert_eq!(release.page, UPDATE_RELEASES_PAGE_URL);
    assert_eq!(release.notes, "Changes\n• Portable update");
    assert!(release.portable.is_none());
    server.join().unwrap();
}

#[tokio::test]
async fn rejects_untrusted_redirect_before_streaming() {
    let (http, server) = mock(1, |_, socket| {
        socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://github.com/no\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    let url = Url::parse(
        "https://github.com/moonbrigt/BabelSnap/releases/download/v0.1.3/SHA256SUMS.txt",
    )
    .unwrap();
    assert!(matches!(
        asset_response(&http, url, &CancellationToken::new()).await,
        Err(UpdateDownloadError::Untrusted)
    ));
    server.join().unwrap();
}

#[cfg(windows)]
fn release_fixture(tag: &str) -> Release {
    let asset = |name: &str| {
        Url::parse(&format!("{UPDATE_RELEASES_PAGE_URL}/download/{tag}/{name}")).unwrap()
    };
    Release {
        tag: tag.into(),
        page: UPDATE_RELEASES_PAGE_URL.into(),
        notes: String::new(),
        setup: None,
        portable: Some(asset(&InstallKind::Portable.asset_name(tag))),
        manifest: Some(asset(MANIFEST_NAME)),
    }
}

#[cfg(windows)]
fn test_cache(tag: &str) -> std::path::PathBuf {
    let attempt = bs_platform::update::UpdateCache::user()
        .unwrap()
        .new_attempt(tag)
        .unwrap();
    attempt.directory().parent().unwrap().to_owned()
}

#[cfg(windows)]
fn attempt_paths(cache: &std::path::Path, tag: &str) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(cache)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{tag}-"))
        })
        .map(|entry| entry.path())
        .collect()
}

#[cfg(windows)]
#[tokio::test]
async fn cancels_hung_manifest_headers_redirect_headers_and_partial_body_under_500ms() {
    use std::io::Read;
    let tag = format!("v0.1.3-{}", std::process::id());
    let cache = test_cache(&tag);
    let release = release_fixture(&tag);
    let filename = InstallKind::Portable.asset_name(&tag);
    let redirection = b"HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/object\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

    // In the last case the server sends an incomplete body and the client has a .part on disk.
    for (phase, count) in [
        ("manifest headers", 1),
        ("redirect headers", 3),
        ("body", 2),
    ] {
        let (seen, entered) = tokio::sync::oneshot::channel();
        let mut notify = Some(seen);
        let name = filename.clone();
        let (http, server) = mock(count, move |path, socket| {
            if path.ends_with(MANIFEST_NAME) && phase != "manifest headers" {
                reply(
                    socket,
                    "200 OK",
                    format!("{}  {name}\r\n", "00".repeat(32)).as_bytes(),
                );
                return;
            }
            if path.ends_with(&name) && phase == "redirect headers" {
                socket.write_all(redirection).unwrap();
                return;
            }
            if phase == "body" {
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\npartial").unwrap();
            }
            notify.take().unwrap().send(()).unwrap();
            // Keep the response open until the client drops the request.
            let _ = socket.read(&mut [0]);
        });
        let cancel = CancellationToken::new();
        let signal = cancel.clone();
        let (writing, started) = tokio::sync::oneshot::channel();
        let mut writing = Some(writing);
        let release = release.clone();
        let worker = tokio::spawn(async move {
            download_update(&http, &release, InstallKind::Portable, signal, |progress| {
                if matches!(progress, DownloadProgress::Bytes(n, _) if n > 0)
                    && let Some(tx) = writing.take()
                {
                    tx.send(()).unwrap();
                }
            })
            .await
        });
        tokio::time::timeout(Duration::from_secs(3), entered)
            .await
            .unwrap()
            .unwrap();
        let attempts = attempt_paths(&cache, &tag);
        if phase == "body" {
            tokio::time::timeout(Duration::from_secs(3), started)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(attempts.len(), 1);
            assert!(attempts[0].join(format!("{filename}.part")).is_file());
        }
        let time = Instant::now();
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_millis(480), worker)
            .await
            .expect("update cancellation hung")
            .unwrap();
        assert!(
            matches!(result, Err(UpdateDownloadError::Cancelled)),
            "{phase}"
        );
        let elapsed = time.elapsed();
        assert!(elapsed < Duration::from_millis(500), "{phase}");
        eprintln!(
            "{phase}: cancelled in {:.1} ms",
            elapsed.as_secs_f64() * 1000.0
        );
        assert!(
            attempt_paths(&cache, &tag).is_empty(),
            "{phase} left a partial download"
        );
        server.join().unwrap();
    }
}

#[cfg(windows)]
#[tokio::test]
async fn streams_rejects_bad_sha256_and_retries_the_exact_version() {
    use bs_core::update::ChecksumError;
    use sha2::{Digest, Sha256};

    let tag = format!("v0.1.4-{}", std::process::id());
    let cache = test_cache(&tag);
    let release = release_fixture(&tag);
    let filename = InstallKind::Portable.asset_name(&tag);
    let payload = b"portable package fixture";
    let mut manifests = 0;
    let (http, server) = mock(6, move |path, socket| {
        if path.ends_with(MANIFEST_NAME) {
            manifests += 1;
            let hash = if manifests == 1 {
                "00".repeat(32)
            } else {
                hex::encode(Sha256::digest(payload))
            };
            reply(
                socket,
                "200 OK",
                format!("{hash}  {filename}\r\n").as_bytes(),
            );
        } else if path.ends_with(&filename) {
            socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/object?signed=fixture\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
        } else {
            assert_eq!(path, "/object?signed=fixture");
            reply(socket, "200 OK", payload);
        }
    });
    let mismatch = download_update(
        &http,
        &release,
        InstallKind::Portable,
        CancellationToken::new(),
        |_| {},
    )
    .await;
    assert!(matches!(
        mismatch,
        Err(UpdateDownloadError::Checksum(ChecksumError::Mismatch))
    ));
    assert!(attempt_paths(&cache, &tag).is_empty());
    let mut verified_bytes = 0;
    let verified = download_update(
        &http,
        &release,
        InstallKind::Portable,
        CancellationToken::new(),
        |progress| {
            if let DownloadProgress::Verifying(bytes) = progress {
                verified_bytes = bytes;
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(verified_bytes, payload.len() as u64);
    assert_eq!(std::fs::read(verified.path()).unwrap(), payload);
    drop(verified);
    assert!(attempt_paths(&cache, &tag).is_empty());
    server.join().unwrap();
}
