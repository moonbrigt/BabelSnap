use std::path::{Path, PathBuf};

use crate::{AutoStart, PlatformError};

#[cfg(unix)]
#[path = "autostart/unix.rs"]
mod imp;
#[cfg(windows)]
#[path = "autostart/windows.rs"]
mod imp;

pub struct OsAutoStart {
    #[cfg(windows)]
    app_name: String,
    executable: PathBuf,
    isolated: bool,
    #[cfg(unix)]
    custom_dir: Option<PathBuf>,
}

impl OsAutoStart {
    pub fn new(app_name: &str, executable: PathBuf, isolated: bool) -> Self {
        #[cfg(not(windows))]
        let _ = app_name;
        Self {
            #[cfg(windows)]
            app_name: app_name.into(),
            executable,
            isolated,
            #[cfg(unix)]
            custom_dir: None,
        }
    }

    #[cfg(unix)]
    pub fn with_directory(mut self, directory: PathBuf) -> Self {
        self.custom_dir = Some(directory);
        self
    }

    /// Restores the previous OS entry verbatim if persisting the app setting fails.
    pub fn persist_enabled<E: From<PlatformError>>(
        &self,
        enabled: bool,
        persist: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        if self.isolated {
            return persist();
        }
        let previous = imp::read(self)?;
        imp::set(self, enabled)?;
        if let Err(error) = persist() {
            imp::write(self, previous.as_ref())
                .map_err(|_| PlatformError::AutoStartRollbackFailed)?;
            return Err(error);
        }
        Ok(())
    }

    fn executable(&self) -> Result<&Path, PlatformError> {
        if !self.executable.is_absolute() {
            return Err(PlatformError::Unavailable(
                "开机启动需要可执行文件的绝对路径",
            ));
        }
        Ok(&self.executable)
    }
}

impl AutoStart for OsAutoStart {
    fn is_enabled(&self) -> Result<bool, PlatformError> {
        if self.isolated {
            return Ok(false);
        }
        Ok(imp::read(self)?.is_some())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError> {
        if self.isolated {
            return Ok(());
        }
        imp::set(self, enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_setting_never_touches_the_existing_startup_entry() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let startup = super::imp::TestEntry::new(&dir);
        #[cfg(unix)]
        let startup = super::imp::test_entry(&dir);
        let actual: &OsAutoStart = &startup;
        actual.set_enabled(true).unwrap();
        let mut isolated = OsAutoStart::new("BabelSnap", actual.executable.clone(), true);
        #[cfg(windows)]
        isolated.app_name.clone_from(&actual.app_name);
        #[cfg(unix)]
        isolated.custom_dir.clone_from(&actual.custom_dir);
        assert!(!isolated.is_enabled().unwrap());
        isolated.set_enabled(false).unwrap();
        assert!(actual.is_enabled().unwrap());
        actual.set_enabled(false).unwrap();
        isolated.set_enabled(true).unwrap();
        assert!(!actual.is_enabled().unwrap());
    }
}
