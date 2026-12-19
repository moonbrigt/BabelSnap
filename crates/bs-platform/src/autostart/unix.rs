use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use directories::BaseDirs;

use super::{OsAutoStart, PlatformError};

#[cfg(target_os = "linux")]
const FILE_NAME: &str = "babelsnap.desktop";
#[cfg(target_os = "macos")]
const FILE_NAME: &str = "com.babelsnap.app.plist";

fn path(startup: &OsAutoStart) -> Result<PathBuf, PlatformError> {
    if let Some(directory) = &startup.custom_dir {
        return Ok(directory.join(FILE_NAME));
    }
    let base = BaseDirs::new().ok_or(PlatformError::Unavailable("无法定位系统开机启动目录"))?;
    #[cfg(target_os = "linux")]
    let directory = base.config_dir().join("autostart");
    #[cfg(target_os = "macos")]
    let directory = base.home_dir().join("Library").join("LaunchAgents");
    Ok(directory.join(FILE_NAME))
}

pub(super) fn read(startup: &OsAutoStart) -> Result<Option<Vec<u8>>, PlatformError> {
    match fs::read(path(startup)?) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn write(startup: &OsAutoStart, entry: Option<&Vec<u8>>) -> Result<(), PlatformError> {
    let path = path(startup)?;
    if let Some(bytes) = entry {
        let directory = path.parent().expect("startup entry has a parent directory");
        fs::create_dir_all(directory)?;
        let mut pending = tempfile::NamedTempFile::new_in(directory)?;
        pending.write_all(bytes)?;
        pending.as_file().sync_all()?;
        pending.persist(&path).map_err(|error| error.error)?;
    } else if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

pub(super) fn set(startup: &OsAutoStart, enabled: bool) -> Result<(), PlatformError> {
    let entry = enabled
        .then(|| entry(startup.executable()?, true))
        .transpose()?;
    write(startup, entry.as_ref())
}

#[cfg(target_os = "linux")]
fn text(path: &Path) -> Result<&str, PlatformError> {
    path.to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or(PlatformError::Unavailable(
            "开机启动项无法表示此可执行文件路径",
        ))
}

#[cfg(target_os = "linux")]
pub(super) fn entry(executable: &Path, silent: bool) -> Result<Vec<u8>, PlatformError> {
    // The Exec argument is quoted first, then backslashes are escaped for the desktop file.
    let mut argument = String::from("\"");
    for character in text(executable)?.chars() {
        if character == '%' {
            argument.push('%');
        }
        if matches!(character, '"' | '\u{60}' | '$' | '\\') {
            argument.push('\\');
        }
        argument.push(character);
    }
    argument.push('"');
    if silent {
        argument.push(' ');
        argument.push_str(bs_core::cli::AUTOSTART_FLAG);
    }
    let argument = argument.replace('\\', "\\\\");
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=BabelSnap\nExec={argument}\nTerminal=false\n"
    )
    .into_bytes())
}

#[cfg(target_os = "macos")]
pub(super) fn entry(executable: &Path, silent: bool) -> Result<Vec<u8>, PlatformError> {
    crate::macos_common::launch_agent(executable, silent)
}

#[cfg(test)]
pub(super) fn test_entry(directory: &tempfile::TempDir) -> OsAutoStart {
    OsAutoStart::new("BabelSnap", directory.path().join("app & 20%"), false)
        .with_directory(directory.path().join("startup"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AutoStart;

    #[test]
    fn creates_and_removes_native_entry_in_custom_directory() {
        let directory = tempfile::tempdir().unwrap();
        let startup = test_entry(&directory);
        assert!(!startup.is_enabled().unwrap());
        startup.set_enabled(true).unwrap();
        let text = fs::read_to_string(directory.path().join("startup").join(FILE_NAME)).unwrap();
        #[cfg(target_os = "linux")]
        {
            assert!(text.starts_with("[Desktop Entry]\nType=Application\n"));
            assert!(text.contains(&format!(
                "Exec=\"{}/app & 20%%\" --autostart\n",
                directory.path().display()
            )));
        }
        #[cfg(target_os = "macos")]
        {
            assert!(text.contains("<key>Label</key><string>com.babelsnap.app</string>"));
            assert!(text.contains(&format!(
                "<string>{}/app &amp; 20%</string><string>--autostart</string>",
                directory.path().display()
            )));
        }
        assert!(startup.is_enabled().unwrap());
        startup.set_enabled(false).unwrap();
        startup.set_enabled(false).unwrap();
        assert!(!startup.is_enabled().unwrap());
    }

    #[test]
    fn rollback_restores_the_original_entry_contents() {
        let directory = tempfile::tempdir().unwrap();
        let startup = test_entry(&directory);
        let original = b"previous launch configuration";
        write(&startup, Some(&original.to_vec())).unwrap();
        assert!(
            startup
                .persist_enabled(false, || {
                    assert!(!startup.is_enabled().unwrap());
                    Err(PlatformError::Unavailable("save failed"))
                })
                .is_err()
        );
        assert_eq!(
            read(&startup).unwrap().as_deref(),
            Some(original.as_slice())
        );
    }
}
