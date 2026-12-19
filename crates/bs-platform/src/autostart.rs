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
            custom_dir: None,
        }
    }

    /// Use an isolated directory instead of the live login configuration.
    /// On Windows the directory holds a private registry hive.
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

    /// Only upgrade the exact entry previously generated for this executable.
    /// A missing entry, another installation or user-supplied arguments win.
    pub fn migrate_enabled(&self) -> Result<(), PlatformError> {
        if !self.isolated
            && let Some(current) = imp::read(self)?
            && current == imp::entry(self.executable()?, false)?
        {
            self.set_enabled(true)?;
        }
        Ok(())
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
    fn migration_only_replaces_our_legacy_entry() {
        let dir = tempfile::tempdir().unwrap();
        let startup = super::imp::test_entry(&dir);
        startup.migrate_enabled().unwrap();
        assert!(!startup.is_enabled().unwrap());
        let path = startup.executable().unwrap();
        let other = imp::entry(&dir.path().join("other app"), false).unwrap();
        imp::write(&startup, Some(&other)).unwrap();
        startup.migrate_enabled().unwrap();
        assert!(imp::read(&startup).unwrap() == Some(other));
        imp::write(&startup, Some(&imp::entry(path, false).unwrap())).unwrap();
        for _ in 0..2 {
            startup.migrate_enabled().unwrap();
            assert!(imp::read(&startup).unwrap() == Some(imp::entry(path, true).unwrap()));
        }
    }

    #[test]
    fn isolated_setting_never_touches_the_existing_startup_entry() {
        let dir = tempfile::tempdir().unwrap();
        let startup = super::imp::test_entry(&dir);
        let actual: &OsAutoStart = &startup;
        actual.set_enabled(true).unwrap();
        let mut isolated = OsAutoStart::new("BabelSnap", actual.executable.clone(), true);
        #[cfg(windows)]
        isolated.app_name.clone_from(&actual.app_name);
        isolated.custom_dir.clone_from(&actual.custom_dir);
        assert!(!isolated.is_enabled().unwrap());
        let legacy = imp::entry(actual.executable().unwrap(), false).unwrap();
        imp::write(actual, Some(&legacy)).unwrap();
        isolated.migrate_enabled().unwrap();
        assert!(imp::read(actual).unwrap() == Some(legacy));
        isolated.set_enabled(false).unwrap();
        assert!(actual.is_enabled().unwrap());
        actual.set_enabled(false).unwrap();
        isolated.set_enabled(true).unwrap();
        assert!(!actual.is_enabled().unwrap());
    }
}
