use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

pub const AUTOSTART_FLAG: &str = "--autostart";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StartupOptions {
    pub isolated: bool,
    pub data_root: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliOptions {
    Help,
    Version,
    Run {
        autostart: bool,
        startup: StartupOptions,
        smoke_exit_ms: Option<u64>,
        smoke_tray_exit_ms: Option<u64>,
    },
}

/// Parses arguments after the executable name.
pub fn parse_cli_args(
    args: impl IntoIterator<Item = impl Into<OsString>>,
) -> Result<CliOptions, String> {
    let mut args = args.into_iter().map(Into::into);
    let mut startup = StartupOptions::default();
    let mut autostart = false;
    let mut smoke_exit_ms = None;
    let mut smoke_tray_exit_ms = None;

    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(CliOptions::Help),
            Some("-V" | "--version") => return Ok(CliOptions::Version),
            Some("--isolated") => startup.isolated = true,
            Some(AUTOSTART_FLAG) => autostart = true,
            Some("--data-root") => {
                let value = args
                    .next()
                    .filter(|value| {
                        !value.is_empty() && !value.as_encoded_bytes().starts_with(b"-")
                    })
                    .ok_or("--data-root requires a non-empty path")?;
                startup.data_root = Some(value.into());
            }
            Some(flag @ ("--smoke-exit-ms" | "--smoke-tray-exit-ms")) => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str()?.parse::<u64>().ok())
                    .ok_or_else(|| {
                        format!("{flag} requires a non-negative integer in milliseconds")
                    })?;
                if flag == "--smoke-tray-exit-ms" {
                    smoke_tray_exit_ms = Some(value);
                } else {
                    smoke_exit_ms = Some(value);
                }
            }
            _ => {
                let Some(value) = arg.as_encoded_bytes().strip_prefix(b"--data-root=") else {
                    return Err(format!("unknown argument: {}", arg.to_string_lossy()));
                };
                if value.is_empty() {
                    return Err("--data-root requires a non-empty path".into());
                }
                // The slice follows an ASCII prefix in this OsString's own encoding.
                let value = unsafe { OsStr::from_encoded_bytes_unchecked(value) };
                startup.data_root = Some(value.into());
            }
        }
    }

    if smoke_exit_ms.is_some() && smoke_tray_exit_ms.is_some() {
        return Err("choose either --smoke-exit-ms or --smoke-tray-exit-ms".into());
    }
    if autostart && smoke_tray_exit_ms.is_some() {
        return Err("--smoke-tray-exit-ms requires a foreground launch".into());
    }
    Ok(CliOptions::Run {
        autostart,
        startup,
        smoke_exit_ms,
        smoke_tray_exit_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_run_help_and_version() {
        assert_eq!(
            parse_cli_args([] as [&str; 0]),
            Ok(CliOptions::Run {
                autostart: false,
                startup: StartupOptions::default(),
                smoke_exit_ms: None,
                smoke_tray_exit_ms: None,
            })
        );
        for flag in ["--help", "-h"] {
            assert_eq!(parse_cli_args(["--isolated", flag]), Ok(CliOptions::Help));
        }
        for flag in ["--version", "-V"] {
            assert_eq!(parse_cli_args([flag]), Ok(CliOptions::Version));
        }
    }

    #[test]
    fn autostart_is_explicit_and_preserves_isolation() {
        assert_eq!(
            parse_cli_args([
                "--autostart",
                "--isolated",
                "--data-root=fixture",
                "--smoke-exit-ms",
                "500"
            ]),
            Ok(CliOptions::Run {
                autostart: true,
                startup: StartupOptions {
                    isolated: true,
                    data_root: Some("fixture".into())
                },
                smoke_exit_ms: Some(500),
                smoke_tray_exit_ms: None,
            })
        );
        assert!(parse_cli_args(["--autostart", "--smoke-tray-exit-ms", "500"]).is_err());
        assert!(parse_cli_args(["--autostart=false"]).is_err());
    }

    #[test]
    fn parses_isolated_without_resolving_paths() {
        assert_eq!(
            parse_cli_args(["--isolated"]),
            Ok(CliOptions::Run {
                autostart: false,
                startup: StartupOptions {
                    isolated: true,
                    data_root: None,
                },
                smoke_exit_ms: None,
                smoke_tray_exit_ms: None,
            })
        );
    }

    #[test]
    fn parses_custom_root_in_both_forms() {
        let expected = Ok(CliOptions::Run {
            autostart: false,
            startup: StartupOptions {
                isolated: true,
                data_root: Some(PathBuf::from("测试 data")),
            },
            smoke_exit_ms: None,
            smoke_tray_exit_ms: None,
        });
        assert_eq!(
            parse_cli_args(["--isolated", "--data-root", "测试 data"]),
            expected
        );
        assert_eq!(
            parse_cli_args(["--data-root=测试 data", "--isolated"]),
            expected
        );
    }

    #[cfg(unix)]
    #[test]
    fn preserves_non_utf8_paths() {
        use std::os::unix::ffi::OsStringExt;
        let path = OsString::from_vec(vec![0xff]);
        let mut equals_arg = OsString::from("--data-root=");
        equals_arg.push(&path);
        let expected = Ok(CliOptions::Run {
            autostart: false,
            startup: StartupOptions {
                isolated: false,
                data_root: Some(path.clone().into()),
            },
            smoke_exit_ms: None,
            smoke_tray_exit_ms: None,
        });
        assert_eq!(parse_cli_args([equals_arg]), expected);
        assert_eq!(
            parse_cli_args([OsString::from("--data-root"), path]),
            expected
        );
    }

    #[test]
    fn rejects_missing_paths_and_unknown_arguments() {
        for args in [
            vec!["--data-root"],
            vec!["--data-root="],
            vec!["--data-root", "--isolated"],
        ] {
            assert_eq!(
                parse_cli_args(args).unwrap_err(),
                "--data-root requires a non-empty path"
            );
        }
        assert_eq!(
            parse_cli_args(["--unknown"]).unwrap_err(),
            "unknown argument: --unknown"
        );
    }

    #[test]
    fn parses_smoke_delay_and_rejects_invalid_values() {
        for value in [0, 400, u64::MAX] {
            assert_eq!(
                parse_cli_args(["--smoke-exit-ms", &value.to_string()]),
                Ok(CliOptions::Run {
                    autostart: false,
                    startup: StartupOptions::default(),
                    smoke_exit_ms: Some(value),
                    smoke_tray_exit_ms: None,
                })
            );
        }
        for args in [
            vec!["--smoke-exit-ms"],
            vec!["--smoke-exit-ms", "-1"],
            vec!["--smoke-exit-ms", "18446744073709551616"],
        ] {
            assert_eq!(
                parse_cli_args(args).unwrap_err(),
                "--smoke-exit-ms requires a non-negative integer in milliseconds"
            );
        }
    }

    #[test]
    fn parses_tray_smoke_delay_and_keeps_smoke_modes_exclusive() {
        assert_eq!(
            parse_cli_args(["--smoke-tray-exit-ms", "500"]),
            Ok(CliOptions::Run {
                autostart: false,
                startup: StartupOptions::default(),
                smoke_exit_ms: None,
                smoke_tray_exit_ms: Some(500),
            })
        );
        assert_eq!(
            parse_cli_args(["--smoke-tray-exit-ms", "-1"]).unwrap_err(),
            "--smoke-tray-exit-ms requires a non-negative integer in milliseconds"
        );
        assert!(parse_cli_args(["--smoke-tray-exit-ms", "500", "--smoke-exit-ms", "400"]).is_err());
    }
}
