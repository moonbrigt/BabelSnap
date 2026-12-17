mod archive;
mod cache;
mod private_dir;

pub use cache::{UpdateAttempt, UpdateCache};

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use bs_core::{
    StartupOptions, UiLanguage,
    update::{InstallKind, MAX_UPDATE_BYTES, verify_sha256},
};
use sha2::{Digest, Sha256};
use thiserror::Error;
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION,
    Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW},
};

#[derive(Debug, Error)]
pub enum ApplyError {
    #[error("更新安装包路径无效，请重新下载。")]
    InvalidPackage,
    #[error("安装目录或其中的文件无法替换。请关闭占用文件的程序，或在浏览器下载安装包。")]
    ReadOnly,
    #[error("便携更新包内容无效，无法安全解压。")]
    InvalidArchive,
    #[error("更新安装包的 SHA-256 校验失败，请重新下载。")]
    Integrity,
    #[error("无法准备更新，请检查磁盘空间和更新缓存权限。")]
    Staging,
    #[error("无法启动更新程序，请重试或在浏览器下载安装包。")]
    Launch,
}

impl ApplyError {
    pub fn message(&self, language: UiLanguage) -> String {
        if matches!(self, Self::ReadOnly) && language == UiLanguage::En {
            return "An installed file or folder cannot be replaced. Close programs using the files or download the update in your browser.".into();
        }
        self.to_string()
    }
}

pub fn detect_install_kind(executable: &Path) -> InstallKind {
    if executable.with_file_name("unins000.exe").is_file() {
        InstallKind::Setup
    } else {
        InstallKind::Portable
    }
}

pub fn launch_verified_update(
    attempt: UpdateAttempt,
    kind: InstallKind,
    digest: [u8; 32],
    startup: &StartupOptions,
    data_root: &Path,
    language: UiLanguage,
) -> Result<(), ApplyError> {
    let path = std::env::current_exe().map_err(|_| ApplyError::Launch)?;
    apply_at(
        attempt,
        kind,
        digest,
        startup,
        data_root,
        language,
        RunningApp {
            executable: &path,
            pid: std::process::id(),
        },
    )
}

struct RunningApp<'a> {
    executable: &'a Path,
    pid: u32,
}

fn apply_at(
    mut attempt: UpdateAttempt,
    kind: InstallKind,
    digest: [u8; 32],
    startup: &StartupOptions,
    data_root: &Path,
    language: UiLanguage,
    app: RunningApp<'_>,
) -> Result<(), ApplyError> {
    let path = attempt.package(kind);
    let verified = open_verified(&path, digest)?;
    attempt.begin_handoff().map_err(|_| ApplyError::Staging)?;
    let child = match kind {
        InstallKind::Setup => {
            // The verified handle denies writes and renames through CreateProcess.
            let child = setup_command(&path, &app, startup, language)?
                .spawn()
                .map_err(|_| ApplyError::Launch)?;
            drop(verified);
            child
        }
        InstallKind::Portable => {
            let staged = attempt.directory().join("staged");
            let name = app
                .executable
                .file_name()
                .and_then(OsStr::to_str)
                .ok_or(ApplyError::InvalidPackage)?;
            let manifest = archive::extract(verified, &staged, name)?;
            preflight(
                &staged,
                app.executable.parent().ok_or(ApplyError::InvalidPackage)?,
            )?;
            launch_portable(&attempt, &app, startup, data_root, &manifest)?
        }
    };
    attempt.handed_off(child);
    Ok(())
}

fn open_verified(path: &Path, expected: [u8; 32]) -> Result<File, ApplyError> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| ApplyError::InvalidPackage)?;
    let meta = file.metadata().map_err(|_| ApplyError::InvalidPackage)?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(ApplyError::InvalidPackage);
    }
    let mut digest = Sha256::new();
    let bytes = io::copy(&mut (&mut file).take(MAX_UPDATE_BYTES + 1), &mut digest)
        .map_err(|_| ApplyError::Integrity)?;
    if bytes > MAX_UPDATE_BYTES {
        return Err(ApplyError::Integrity);
    }
    verify_sha256(expected, digest.finalize().into()).map_err(|_| ApplyError::Integrity)?;
    file.rewind().map_err(|_| ApplyError::InvalidPackage)?;
    Ok(file)
}

fn plain_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("update path is a reparse point"));
    }
    Ok(metadata)
}

fn detached(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn setup_command(
    package: &Path,
    app: &RunningApp<'_>,
    startup: &StartupOptions,
    language: UiLanguage,
) -> Result<Command, ApplyError> {
    let parent = app.executable.parent().ok_or(ApplyError::Launch)?;
    let mut command = detached(package);
    command
        .args([
            "/SILENT",
            "/CLOSEAPPLICATIONS",
            "/RESTARTAPPLICATIONS",
            "/NORESTART",
            "/SUPPRESSMSGBOXES",
            "/SP-",
        ])
        .arg(match language {
            UiLanguage::ZhHans => "/LANG=chinesesimplified",
            UiLanguage::En => "/LANG=english",
        })
        .arg(format!("/BABELSNAPPID={}", app.pid));
    setup_path_arg(&mut command, "/DIR=", parent)?;
    if startup.isolated {
        command.arg("/BABELSNAPISOLATED=1");
    }
    if let Some(root) = &startup.data_root {
        setup_path_arg(&mut command, "/BABELSNAPDATAROOT=", root)?;
    }
    Ok(command)
}

fn setup_path_arg(command: &mut Command, prefix: &str, path: &Path) -> Result<(), ApplyError> {
    if !path.is_absolute()
        || path
            .as_os_str()
            .encode_wide()
            .any(|unit| unit == 34 || unit < 32)
    {
        return Err(ApplyError::Launch);
    }
    // Inno's GetParamStr treats backslashes literally, even before its closing quote.
    let mut argument = OsString::from("\"");
    argument.push(prefix);
    argument.push(path);
    argument.push("\"");
    command.raw_arg(argument);
    Ok(())
}

fn preflight(staged: &Path, target: &Path) -> Result<(), ApplyError> {
    preflight_with_wait(staged, target, std::thread::sleep)
}

fn preflight_with_wait(
    staged: &Path,
    target: &Path,
    mut wait: impl FnMut(Duration),
) -> Result<(), ApplyError> {
    probe_target(target).map_err(|error| preflight_error("directory probe", error))?;
    // A newly started executable can briefly be open without delete sharing.
    // Bound the wait across the entire package, and recheck the file on each retry.
    let mut retries_left = 10;
    for entry in fs::read_dir(staged).map_err(|_| ApplyError::Staging)? {
        let destination = target.join(entry.map_err(|_| ApplyError::Staging)?.file_name());
        while let Err(error) = check_replaceable(&destination) {
            if retries_left == 0 || error.raw_os_error() != Some(ERROR_SHARING_VIOLATION as i32) {
                return Err(preflight_error("destination check", error));
            }
            retries_left -= 1;
            wait(Duration::from_millis(25));
        }
    }
    Ok(())
}

fn preflight_error(_step: &str, _error: io::Error) -> ApplyError {
    #[cfg(test)]
    eprintln!("portable preflight {_step}: {_error:?}");
    ApplyError::ReadOnly
}

fn check_replaceable(destination: &Path) -> io::Result<()> {
    match plain_metadata(destination) {
        Ok(meta) if meta.is_file() && !meta.permissions().readonly() => {}
        Ok(_) => return Err(io::ErrorKind::PermissionDenied.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(destination)?;
    Ok(())
}

fn launch_portable(
    attempt: &UpdateAttempt,
    app: &RunningApp<'_>,
    startup: &StartupOptions,
    data_root: &Path,
    manifest: &str,
) -> Result<Child, ApplyError> {
    let directory = attempt.directory();
    let script = directory.join("apply-update.ps1");
    File::create_new(&script)
        .and_then(|mut file| {
            file.write_all(include_bytes!("update/apply-update.ps1"))?;
            file.sync_all()
        })
        .map_err(|_| ApplyError::Staging)?;

    let root = std::env::var_os("SystemRoot").ok_or(ApplyError::Launch)?;
    let powershell = PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = detached(&powershell);
    command
        .env("BABELSNAP_UPDATE_MANIFEST", manifest)
        .current_dir(app.executable.parent().ok_or(ApplyError::InvalidPackage)?)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(script)
        .arg("-AppPid")
        .arg(app.pid.to_string())
        .arg("-Executable")
        .arg(app.executable)
        .arg("-FailureNotice")
        .arg(attempt.rollback_notice(data_root));
    if startup.isolated {
        command.arg("-Isolated");
    }
    if let Some(data_root) = &startup.data_root {
        command.arg("-DataRoot").arg(data_root);
    }
    let mut helper = command.spawn().map_err(|_| ApplyError::Launch)?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if directory.join("ready").is_file() {
            return Ok(helper);
        }
        if !matches!(helper.try_wait(), Ok(None)) {
            return Err(ApplyError::Launch);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = helper.kill();
    let _ = helper.wait();
    Err(ApplyError::Launch)
}

fn probe_target(directory: &Path) -> io::Result<()> {
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    let path = directory.join(format!(
        ".babelsnap-probe-{:016x}",
        u64::from_ne_bytes(nonce)
    ));
    drop(File::create_new(&path)?);
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    fs::remove_dir(path)
}

#[cfg(test)]
mod tests;
