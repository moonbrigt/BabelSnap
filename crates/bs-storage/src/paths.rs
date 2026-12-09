use std::path::PathBuf;

use crate::StorageError;
use bs_core::{APP_NAME, StartupOptions};
use directories::BaseDirs;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDataPaths {
    pub data_root: PathBuf,
    pub models_dir: PathBuf,
    pub results_dir: PathBuf,
    pub settings_dir: PathBuf,
    pub history_db: PathBuf,
    pub is_isolated: bool,
    has_custom_root: bool,
}

impl AppDataPaths {
    /// Resolves paths without creating directories or files.
    pub fn resolve(opts: &StartupOptions) -> Result<Self, StorageError> {
        let (data_root, settings_dir) = match &opts.data_root {
            Some(path) if path.as_os_str().is_empty() => return Err(StorageError::EmptyDataRoot),
            Some(path) => {
                let root = std::path::absolute(path).map_err(StorageError::ResolveDataRoot)?;
                let settings = root.join("settings");
                (root, settings)
            }
            None if opts.isolated => return Err(StorageError::MissingIsolatedDataRoot),
            None => {
                let dirs = BaseDirs::new().ok_or(StorageError::NoUserDirectories)?;
                default_paths(&dirs)
            }
        };

        Ok(Self {
            models_dir: data_root.join("models"),
            results_dir: data_root.join("results"),
            history_db: data_root.join("history.db"),
            data_root,
            settings_dir,
            is_isolated: opts.isolated,
            has_custom_root: opts.data_root.is_some(),
        })
    }
    pub fn restart_options(&self) -> StartupOptions {
        StartupOptions {
            isolated: self.is_isolated,
            data_root: self.has_custom_root.then(|| self.data_root.clone()),
        }
    }
}

fn default_paths(dirs: &BaseDirs) -> (PathBuf, PathBuf) {
    if cfg!(target_os = "linux") {
        let app_dir = APP_NAME.to_ascii_lowercase();
        return (
            dirs.data_dir().join(&app_dir),
            dirs.config_dir().join(app_dir),
        );
    }

    let root = dirs.data_local_dir().join(APP_NAME);
    let settings = root.join("settings");
    (root, settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_native_defaults() {
        let paths = AppDataPaths::resolve(&StartupOptions::default()).unwrap();
        let dirs = BaseDirs::new().unwrap();
        let (root, settings) = if cfg!(target_os = "linux") {
            (
                dirs.data_dir().join("babelsnap"),
                dirs.config_dir().join("babelsnap"),
            )
        } else {
            let root = dirs.data_local_dir().join("BabelSnap");
            let settings = root.join("settings");
            (root, settings)
        };
        assert_eq!(paths.data_root, root);
        assert_eq!(paths.settings_dir, settings);
        assert_eq!(paths.models_dir, root.join("models"));
        assert_eq!(paths.results_dir, root.join("results"));
        assert_eq!(paths.history_db, root.join("history.db"));
        assert!(!paths.is_isolated);
        assert_eq!(paths.restart_options(), StartupOptions::default());
    }

    #[test]
    fn isolates_all_paths_under_the_custom_root() {
        let relative = PathBuf::from(".tmp").join("isolated");
        let opts = StartupOptions {
            isolated: true,
            data_root: Some(relative.clone()),
        };
        let paths = AppDataPaths::resolve(&opts).unwrap();
        let expected = std::env::current_dir().unwrap().join(relative);
        assert_eq!(paths.data_root, expected);
        assert_eq!(paths.models_dir, expected.join("models"));
        assert_eq!(paths.results_dir, expected.join("results"));
        assert_eq!(paths.settings_dir, expected.join("settings"));
        assert_eq!(paths.history_db, expected.join("history.db"));
        assert!(paths.is_isolated);
        assert_eq!(
            paths.restart_options(),
            StartupOptions {
                isolated: true,
                data_root: Some(expected)
            }
        );
    }

    #[test]
    fn requires_an_explicit_isolated_root() {
        let opts = StartupOptions {
            isolated: true,
            data_root: None,
        };
        let error = AppDataPaths::resolve(&opts).unwrap_err();
        assert!(matches!(error, StorageError::MissingIsolatedDataRoot));
        assert_eq!(error.to_string(), "--isolated requires --data-root <path>");
    }

    #[test]
    fn rejects_an_empty_custom_root() {
        let opts = StartupOptions {
            isolated: false,
            data_root: Some(PathBuf::new()),
        };
        assert!(matches!(
            AppDataPaths::resolve(&opts),
            Err(StorageError::EmptyDataRoot)
        ));
    }
}
