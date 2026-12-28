use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, BufReader as AsyncBufReader},
    process::Command,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{DocsError, error::check_cancel};

const ENGINE: &[u8] = include_bytes!("../assets/pdf_engine.py");
const FONT: &str = "NotoSansSC-Regular.ttf";
const EXTRACT_BUDGET: u64 = 180 * 1024 * 1024;
const RUN_LIMIT: Duration = Duration::from_secs(300);

pub struct PdfDocumentTranslator {
    python: PathBuf,
    site: PathBuf,
    font: PathBuf,
}

impl PdfDocumentTranslator {
    pub fn resolve(data_root: &Path) -> Result<Self, DocsError> {
        let configured = std::env::var_os("BABELSNAP_PDF_RUNTIME").map(PathBuf::from);
        let installed = Some(data_root.join("runtime/pdf"));
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|dir| dir.join("pdf-runtime")));
        let dev = if cfg!(debug_assertions) {
            let path = std::env::current_dir().ok();
            path.and_then(|path| {
                path.ancestors()
                    .map(|dir| dir.join(".tmp/local-runtimes/pdf-runtime"))
                    .find(|dir| Self::from_root(dir).is_some())
            })
            .or_else(|| {
                Some(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../.tmp/local-runtimes/pdf-runtime"),
                )
            })
        } else {
            None
        };
        Self::resolve_from([configured, installed, bundled, dev].into_iter().flatten())
    }

    fn resolve_from(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, DocsError> {
        roots
            .into_iter()
            .find_map(|root| Self::from_root(&root))
            .ok_or(DocsError::PdfRuntimeMissing)
    }

    fn from_root(root: &Path) -> Option<Self> {
        let root = std::path::absolute(root).ok()?;
        let python = root.join(if cfg!(windows) {
            "python/python.exe"
        } else {
            "python/bin/python3"
        });
        let site = root.join("site");
        let font = root.join("fonts").join(FONT);
        (python.is_file() && site.is_dir() && font.is_file()).then_some(Self { python, site, font })
    }

    pub(crate) async fn extract(
        &self,
        root: &Path,
        stop: &CancellationToken,
        progress: impl FnMut(usize, usize) + Send,
    ) -> Result<PdfExtraction, DocsError> {
        check_cancel(stop)?;
        tokio::fs::write(root.join("pdf_engine.py"), ENGINE).await?;
        self.run(root, Operation::Extract, stop, progress).await?;
        let path = root.join("result.json");
        if tokio::fs::metadata(&path)
            .await
            .map_err(|_| DocsError::PdfExtract)?
            .len()
            > EXTRACT_BUDGET
        {
            return Err(DocsError::PdfBudget);
        }
        let extraction = tokio::task::spawn_blocking(move || {
            let file = File::open(path).map_err(|_| DocsError::PdfExtract)?;
            serde_json::from_reader(BufReader::new(file)).map_err(|_| DocsError::PdfExtract)
        })
        .await??;
        check_cancel(stop)?;
        Ok(extraction)
    }

    pub(crate) async fn refill(
        &self,
        root: &Path,
        plan: PdfPlan,
        stop: &CancellationToken,
        progress: impl FnMut(usize, usize) + Send,
    ) -> Result<(), DocsError> {
        check_cancel(stop)?;
        let path = root.join("plan.json");
        tokio::task::spawn_blocking(move || -> Result<(), DocsError> {
            let mut writer = BufWriter::new(File::create(path)?);
            serde_json::to_writer(&mut writer, &plan).map_err(|_| DocsError::PdfRefill)?;
            writer.flush()?;
            Ok(())
        })
        .await??;
        self.run(root, Operation::Refill, stop, progress).await?;
        if !tokio::fs::metadata(root.join("output.pdf"))
            .await
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            return Err(DocsError::PdfRefill);
        }
        Ok(())
    }

    async fn run(
        &self,
        root: &Path,
        operation: Operation,
        stop: &CancellationToken,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<(), DocsError> {
        check_cancel(stop)?;
        let root = std::path::absolute(root)?;
        let mut command = Command::new(&self.python);
        command
            .arg("-B")
            .arg(root.join("pdf_engine.py"))
            .arg(&root)
            .arg(operation.arg())
            .arg(&self.font)
            .current_dir(&root)
            .env("PYTHONPATH", &self.site)
            .env("PYTHONNOUSERSITE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        use bs_platform::diagnostics::{Detail, ErrorCode, Stage};
        let trace = bs_providers::current_trace();
        let stage = match operation {
            Operation::Extract => Stage::PdfExtract,
            Operation::Refill => Stage::PdfRefill,
        };
        trace.outcome(stage, ErrorCode::Started);
        let failed = |e: std::io::Error| {
            trace.io(stage, &e);
            operation.failure()
        };
        let mut child = command.spawn().map_err(failed)?;
        let mut lines = AsyncBufReader::new(child.stdout.take().expect("stdout is piped")).lines();
        let perform = async {
            while let Some(line) = lines.next_line().await.map_err(failed)? {
                if let Ok([completed, total]) = serde_json::from_str::<[usize; 2]>(&line)
                    && completed <= total
                {
                    progress(completed, total);
                }
            }
            let status = child.wait().await.map_err(failed)?;
            trace.report(
                stage,
                if status.success() {
                    ErrorCode::Ok
                } else {
                    ErrorCode::Exited
                },
                Detail::Exit(status.code()),
            );
            if status.success() {
                Ok(())
            } else if matches!(operation, Operation::Extract) && status.code() == Some(3) {
                Err(DocsError::PdfBudget)
            } else {
                Err(operation.failure())
            }
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => {
                trace.outcome(stage, ErrorCode::Cancelled);
                let _ = child.kill().await.inspect_err(|e| trace.io(stage, e));
                Err(DocsError::Cancelled)
            }
            result = timeout(RUN_LIMIT, perform) => match result {
                Ok(result) => result,
                Err(_) => {
                    trace.outcome(stage, ErrorCode::Timeout);
                    let _ = child.kill().await.inspect_err(|e| trace.io(stage, e));
                    Err(DocsError::PdfTimeout)
                }
            },
        }
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Extract,
    Refill,
}

impl Operation {
    fn arg(self) -> &'static str {
        match self {
            Self::Extract => "extract-pdf",
            Self::Refill => "refill-pdf",
        }
    }
    fn failure(self) -> DocsError {
        match self {
            Self::Extract => DocsError::PdfExtract,
            Self::Refill => DocsError::PdfRefill,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PdfExtraction {
    pub units: Vec<PdfText>,
    pub images: Vec<PdfImage>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PdfText {
    pub id: String,
    pub text: String,
    pub page: usize,
    pub bounds: [f64; 4],
    pub angle: f64,
    pub render_mode: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_text: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PdfImage {
    pub id: String,
    pub png: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub continuation: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PdfPlan {
    pub text: Vec<PdfText>,
    pub images: Vec<PdfImage>,
}

#[cfg(test)]
pub(crate) mod tests;
