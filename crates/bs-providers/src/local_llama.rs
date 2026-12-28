use bs_platform::diagnostics::{Detail, ErrorCode, Stage, Trace};
use std::{
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bs_core::{GeneralSettings, ModelAsset, ModelInstallState};
use bs_platform::{owns_loopback_listener, process_rss_bytes};
use reqwest::{Method, StatusCode, Url};
use tokio::{
    process::{Child, Command},
    sync::{Mutex, OwnedMutexGuard, watch},
    time::{Instant, sleep, timeout},
};
use zeroize::Zeroizing;

use crate::{
    ProviderError, TranslationHttpClient,
    http::{fixed_url, join_url},
    signing::random_hex,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRuntimeStatus {
    pub running: bool,
    pub model_id: Option<String>,
    pub pid: Option<u32>,
    pub rss_bytes: Option<u64>,
    pub idle_unload_secs: u64,
    pub last_used_unix_ms: Option<u64>,
}

pub struct LocalLlamaRuntime {
    data_root: PathBuf,
    executable_override: Option<PathBuf>,
    http: Arc<TranslationHttpClient>,
    state: Arc<Mutex<State>>,
    status: watch::Sender<LocalRuntimeStatus>,
}

struct State {
    model: Option<Running>,
    idle_timeout: Duration,
    last_used: Option<Instant>,
    last_used_unix_ms: Option<u64>,
    reaper_running: bool,
}

struct Running {
    model_id: String,
    path: PathBuf,
    child: Child,
    #[cfg(windows)]
    _job: Option<bs_platform::ChildJob>,
    endpoint: Url,
    api_key: Zeroizing<String>,
}

pub(crate) struct ModelLease {
    state: OwnedMutexGuard<State>,
    status: watch::Sender<LocalRuntimeStatus>,
}

impl LocalLlamaRuntime {
    pub fn new(
        data_root: impl Into<PathBuf>,
        http: Arc<TranslationHttpClient>,
        settings: &GeneralSettings,
    ) -> Self {
        Self::with_options(
            data_root,
            http,
            None,
            Duration::from_secs(settings.local_model_idle_unload_secs),
        )
    }

    pub fn with_options(
        data_root: impl Into<PathBuf>,
        http: Arc<TranslationHttpClient>,
        executable_override: Option<PathBuf>,
        idle_timeout: Duration,
    ) -> Self {
        let state = State {
            model: None,
            idle_timeout,
            last_used: None,
            last_used_unix_ms: None,
            reaper_running: false,
        };
        let (status, _) = watch::channel(state.snapshot());
        Self {
            data_root: data_root.into(),
            executable_override,
            http,
            state: Arc::new(Mutex::new(state)),
            status,
        }
    }

    pub async fn set_idle_timeout(&self, idle_timeout: Duration) {
        let mut state = self.state.lock().await;
        state.idle_timeout = idle_timeout;
        publish(&self.status, state.snapshot());
    }

    pub fn subscribe(&self) -> watch::Receiver<LocalRuntimeStatus> {
        self.status.subscribe()
    }

    pub async fn status(&self) -> LocalRuntimeStatus {
        if let Ok(mut state) = self.state.try_lock() {
            state.clear_exited();
            publish(&self.status, state.snapshot());
        }
        let mut status = self.status.borrow().clone();
        if let Some(pid) = status.pid {
            status.rss_bytes = tokio::task::spawn_blocking(move || process_rss_bytes(pid))
                .await
                .ok()
                .flatten();
            let latest = self.status.borrow();
            if latest.pid != status.pid {
                return latest.clone();
            }
        }
        status
    }

    pub async fn unload(&self) -> Result<(), ProviderError> {
        let mut state = self.state.lock().await;
        let result = state.stop().await;
        publish(&self.status, state.snapshot());
        result
    }

    pub(crate) async fn ensure_loaded(
        &self,
        asset: &ModelAsset,
    ) -> Result<ModelLease, ProviderError> {
        let projector = if let Some(pair) = asset.vision_package() {
            if !crate::downloads::vision_files_present(asset) {
                return Err(ProviderError::NotInstalled(
                    "本地视觉模型文件不完整，请重新下载并校验".into(),
                ));
            }
            Some(pair.projector.name)
        } else {
            None
        };
        let path = asset
            .local_file_path
            .as_deref()
            .filter(|path| path.is_file());
        let path = path
            .filter(|_| {
                matches!(
                    asset.install_state,
                    ModelInstallState::Imported | ModelInstallState::Ready
                )
            })
            .ok_or_else(|| {
                ProviderError::NotInstalled("本地模型文件不存在，请重新下载或导入".into())
            })?;
        let path = std::path::absolute(path)
            .map_err(|_| ProviderError::NotInstalled("本地模型路径无效".into()))?;
        let mut state = self.state.clone().lock_owned().await;
        state.clear_exited();
        if !state
            .model
            .as_ref()
            .is_some_and(|model| model.model_id == asset.id && model.path == path)
        {
            let result = state.stop().await;
            publish(&self.status, state.snapshot());
            result?;
            let started = Instant::now();
            // Readiness probes are included in ModelLoad. They must not be
            // counted as translation requests in the same trace.
            let loaded = crate::with_trace(
                Default::default(),
                self.start(&asset.id, &path, projector, crate::current_trace()),
            )
            .await;
            crate::current_trace().duration(
                bs_platform::diagnostics::Stage::ModelLoad,
                started.elapsed(),
            );
            state.model = Some(loaded.inspect_err(|e| {
                crate::current_trace().outcome(Stage::ModelLoad, e.diagnostic_code())
            })?);
        }
        state.touch();
        publish(&self.status, state.snapshot());
        if !state.reaper_running {
            state.reaper_running = true;
            self.start_reaper(state.idle_timeout);
        }
        Ok(ModelLease {
            state,
            status: self.status.clone(),
        })
    }

    fn executable(&self) -> Result<PathBuf, ProviderError> {
        let file = if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        };
        let bundled = self.data_root.join("runtime").join("llama").join(file);
        let path = self
            .executable_override
            .clone()
            .or_else(|| bundled.is_file().then_some(bundled))
            .or_else(|| std::env::var_os("BABELSNAP_LLAMA_SERVER").map(PathBuf::from));
        path.filter(|path| path.is_file())
            .and_then(|path| std::path::absolute(path).ok())
            .ok_or_else(|| {
                ProviderError::NotInstalled("找不到 llama-server，请检查运行库路径".into())
            })
    }

    async fn start(
        &self,
        model_id: &str,
        path: &Path,
        projector: Option<&str>,
        trace: Trace,
    ) -> Result<Running, ProviderError> {
        let executable = self.executable()?;
        let launch = async {
            for attempt in 1..=3 {
                trace.report(
                    Stage::ModelSpawn,
                    ErrorCode::Started,
                    Detail::Index(attempt),
                );
                let launched = Instant::now();
                let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                    .and_then(|listener| listener.local_addr())
                    .map_err(|_| runtime_error())?
                    .port();
                let endpoint = fixed_url(&format!("http://127.0.0.1:{port}/"));
                let api_key = Zeroizing::new(random_hex::<32>()?);
                let threads = std::thread::available_parallelism()
                    .map_or(1, |cores| cores.get().saturating_sub(1).clamp(1, 8));
                let mut command = Command::new(&executable);
                if let Some(directory) = executable.parent() {
                    command.current_dir(directory);
                }
                command
                    .kill_on_drop(true)
                    .env_remove("LLAMA_API_KEY")
                    .env_remove("LLAMA_ARG_API_KEY_FILE")
                    .env_remove("LLAMA_ARG_CONNECT")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .arg("--model")
                    .arg(path)
                    .args([
                        "--alias",
                        model_id,
                        "--host",
                        "127.0.0.1",
                        "--port",
                        &port.to_string(),
                        "--ctx-size",
                        if projector.is_some() { "8192" } else { "4096" },
                        "--threads",
                        &threads.to_string(),
                        "--api-key",
                        api_key.as_str(),
                    ]);
                if let Some(projector) = projector {
                    command
                        .arg("--mmproj")
                        .arg(path.with_file_name(projector))
                        .args(["--parallel", "1", "--jinja"]);
                    if model_id == bs_core::catalog::TRANSLATEGEMMA_4B {
                        // llama.cpp's TranslateGemma parser forces a text-only content item.
                        // Keep the multimodal marker in the adapter's single user turn.
                        command.args(["--chat-template", "{{ bos_token }}{% for m in messages %}<start_of_turn>{{ 'model' if m.role == 'assistant' else m.role }}\n{{ m.content }}<end_of_turn>\n{% endfor %}{% if add_generation_prompt %}<start_of_turn>model\n{% endif %}"]);
                    }
                }
                #[cfg(windows)]
                command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                #[cfg(windows)]
                let job = bs_platform::ChildJob::create();
                let mut child = command
                    .spawn()
                    .inspect_err(|e| trace.io(Stage::ModelSpawn, e))
                    .map_err(|_| runtime_error())?;
                #[cfg(windows)]
                let job = {
                    use std::os::windows::io::BorrowedHandle;
                    let raw = child.raw_handle().ok_or_else(runtime_error)?;
                    // SAFETY: the freshly spawned child owns this live handle
                    // until it is waited on or dropped. No await before attach.
                    let borrowed = unsafe { BorrowedHandle::borrow_raw(raw) };
                    match job.and_then(|job| job.attach(borrowed)) {
                        Ok(job) => Some(job),
                        Err(error) => {
                            // A restricted host may forbid nested jobs. Preserve
                            // kill_on_drop and explicit unload in that case.
                            trace.report(
                                Stage::ModelJobUnavailable,
                                ErrorCode::Fallback,
                                Detail::io(&error),
                            );
                            None
                        }
                    }
                };
                let pid = child.id().ok_or_else(runtime_error)?;
                let health = join_url(&endpoint, "health")?;
                loop {
                    sleep(Duration::from_millis(30)).await;
                    if let Some(status) = child
                        .try_wait()
                        .inspect_err(|e| trace.io(Stage::ModelExit, e))
                        .map_err(|_| runtime_error())?
                    {
                        trace.report(
                            Stage::ModelExit,
                            ErrorCode::Exited,
                            Detail::Exit(status.code()),
                        );
                        break;
                    }
                    let request = self
                        .http
                        .request(Method::GET, health.clone())
                        .timeout(Duration::from_millis(1500));
                    if self
                        .http
                        .send(request)
                        .await
                        .is_ok_and(|response| response.status() == StatusCode::OK)
                    {
                        // The port is released before spawning. Check its listener before sending any text or credentials.
                        let owns_port =
                            tokio::task::spawn_blocking(move || owns_loopback_listener(port, pid))
                                .await
                                .unwrap_or(false);
                        if owns_port && child.try_wait().map_err(|_| runtime_error())?.is_none() {
                            trace.outcome(Stage::ModelHealth, ErrorCode::Ok);
                            return Ok(Running {
                                model_id: model_id.into(),
                                path: path.into(),
                                child,
                                #[cfg(windows)]
                                _job: job,
                                endpoint,
                                api_key,
                            });
                        }
                        trace.outcome(Stage::ModelHealth, ErrorCode::Failed);
                        child
                            .kill()
                            .await
                            .inspect_err(|e| trace.io(Stage::ModelStop, e))
                            .map_err(|_| runtime_error())?;
                        break;
                    }
                }
                if launched.elapsed() > Duration::from_secs(3) {
                    break;
                }
            }
            Err(runtime_error())
        };
        timeout(Duration::from_secs(120), launch)
            .await
            .map_err(|_| ProviderError::Timeout("llama-server 启动超时，请检查本地模型".into()))?
    }

    fn start_reaper(&self, idle_timeout: Duration) {
        let state = Arc::downgrade(&self.state);
        let status = self.status.clone();
        tokio::spawn(async move {
            let mut delay = reaper_interval(idle_timeout);
            loop {
                sleep(delay).await;
                let Some(state) = state.upgrade() else { return };
                let Ok(mut state) = state.try_lock() else {
                    continue;
                };
                state.clear_exited();
                if !state.idle_timeout.is_zero()
                    && state
                        .last_used
                        .is_some_and(|time| time.elapsed() >= state.idle_timeout)
                {
                    // A failed kill keeps the child in state so the next check can retry.
                    let _ = state.stop().await;
                }
                publish(&status, state.snapshot());
                if state.model.is_none() {
                    state.reaper_running = false;
                    return;
                }
                delay = reaper_interval(state.idle_timeout);
            }
        });
    }
}

fn reaper_interval(timeout: Duration) -> Duration {
    if timeout.is_zero() {
        Duration::from_secs(1)
    } else {
        timeout.clamp(Duration::from_millis(25), Duration::from_secs(1))
    }
}

impl ModelLease {
    pub(crate) fn endpoint(&self) -> &Url {
        &self.state.model.as_ref().expect("loaded model").endpoint
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.state.model.as_ref().expect("loaded model").api_key
    }
}

impl Drop for ModelLease {
    fn drop(&mut self) {
        self.state.touch();
        self.state.clear_exited();
        publish(&self.status, self.state.snapshot());
    }
}

impl State {
    fn clear_exited(&mut self) {
        if self
            .model
            .as_mut()
            .is_some_and(|model| match model.child.try_wait() {
                Ok(Some(status)) => {
                    crate::current_trace().report(
                        Stage::ModelExit,
                        ErrorCode::Exited,
                        Detail::Exit(status.code()),
                    );
                    true
                }
                Err(e) => {
                    crate::current_trace().io(Stage::ModelExit, &e);
                    false
                }
                Ok(None) => false,
            })
        {
            self.model = None;
        }
    }

    async fn stop(&mut self) -> Result<(), ProviderError> {
        if let Some(model) = &mut self.model {
            let trace = crate::current_trace();
            model
                .child
                .kill()
                .await
                .inspect_err(|e| trace.io(Stage::ModelStop, e))
                .map_err(|_| runtime_error())?;
            trace.outcome(Stage::ModelStop, ErrorCode::Ok);
        }
        self.model = None;
        Ok(())
    }

    fn touch(&mut self) {
        self.last_used = Some(Instant::now());
        self.last_used_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|time| time.as_millis() as u64);
    }

    fn snapshot(&self) -> LocalRuntimeStatus {
        LocalRuntimeStatus {
            running: self.model.is_some(),
            model_id: self.model.as_ref().map(|model| model.model_id.clone()),
            pid: self.model.as_ref().and_then(|model| model.child.id()),
            rss_bytes: None,
            idle_unload_secs: self.idle_timeout.as_secs(),
            last_used_unix_ms: self.last_used_unix_ms,
        }
    }
}

fn publish(status: &watch::Sender<LocalRuntimeStatus>, value: LocalRuntimeStatus) {
    status.send_if_modified(|current| {
        if *current == value {
            return false;
        }
        *current = value;
        true
    });
}

fn runtime_error() -> ProviderError {
    ProviderError::Upstream(502, "llama-server 无法运行，请检查运行库和模型格式".into())
}
