use std::{collections::BTreeMap, sync::Arc};

use bs_core::{ModelAsset, StartupOptions};
use bs_platform::MemoryBlobProtector;
use bs_providers::TranslationRequest;
use bs_storage::{AppDataPaths, JsonSettingsStore, SecretStore, atomic_write};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

pub struct TestEnvironment {
    _temp: TempDir,
    pub paths: AppDataPaths,
    pub store: Arc<JsonSettingsStore>,
    pub secrets: Arc<SecretStore>,
}

impl TestEnvironment {
    pub fn new(corrupt_pool: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppDataPaths::resolve(&StartupOptions {
            isolated: true,
            data_root: Some(temp.path().join("data")),
        })
        .unwrap();
        if corrupt_pool {
            atomic_write(&paths.settings_dir.join("model-pool.json"), b"{bad json").unwrap();
        }
        let store = Arc::new(JsonSettingsStore::open(&paths).unwrap());
        let secrets = Arc::new(SecretStore::new(
            &paths,
            Arc::new(MemoryBlobProtector::new().unwrap()),
        ));
        Self {
            _temp: temp,
            paths,
            store,
            secrets,
        }
    }

    pub fn configure(
        &self,
        id: &str,
        configure: impl FnOnce(&mut ModelAsset),
        keys: &[(&str, &str)],
    ) {
        let previous = self.store.pool().unwrap().asset(id).unwrap().clone();
        let mut asset = previous.clone();
        configure(&mut asset);
        let keys: BTreeMap<_, _> = keys
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        self.secrets
            .commit_configuration(id, Some(&previous), Some(&asset), &keys, || {
                self.store
                    .update_pool(|pool| pool.upsert_asset(asset.clone()))
            })
            .unwrap();
    }
}

pub fn translation(model: &str, text: &str, source: &str, target: &str) -> TranslationRequest {
    TranslationRequest {
        text: text.into(),
        source_language: source.into(),
        target_language: target.into(),
        model_id: Some(model.into()),
        module_id: None,
    }
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub async fn read_request(socket: &mut TcpStream) -> Request {
    let mut bytes = Vec::new();
    let header_end = loop {
        assert!(
            socket.read_buf(&mut bytes).await.unwrap() > 0,
            "request headers closed early"
        );
        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break end + 4;
        }
        assert!(bytes.len() < 64 * 1024);
    };
    let head = std::str::from_utf8(&bytes[..header_end - 4]).unwrap();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap().split(' ');
    let method = first.next().unwrap().into();
    let path = first.next().unwrap().into();
    let headers: BTreeMap<_, _> = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_ascii_lowercase(), value.trim().to_string())
        })
        .collect();
    let length = headers
        .get("content-length")
        .map_or(0, |len| len.parse::<usize>().unwrap());
    while bytes.len() < header_end + length {
        assert!(
            socket.read_buf(&mut bytes).await.unwrap() > 0,
            "request body closed early"
        );
    }
    Request {
        method,
        path,
        headers,
        body: bytes[header_end..header_end + length].to_vec(),
    }
}

pub async fn write_response(socket: &mut TcpStream, status: u16, headers: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(body).await.unwrap();
    socket.shutdown().await.unwrap();
}
