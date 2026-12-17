use std::io::Write;

use zip::{ZipWriter, write::SimpleFileOptions};

use super::*;

#[test]
fn detects_setup_only_with_sibling_uninstaller() {
    let work = tempfile::tempdir().unwrap();
    let executable = work.path().join("BabelSnap.exe");
    assert_eq!(detect_install_kind(&executable), InstallKind::Portable);
    File::create_new(work.path().join("unins000.exe")).unwrap();
    assert_eq!(detect_install_kind(&executable), InstallKind::Setup);
}

fn package(path: &Path, names: &[&str]) {
    let mut zip = ZipWriter::new(File::create_new(path).unwrap());
    for name in names {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(name.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn extracts_actual_release_layout_and_optional_wrapper() {
    for wrapper in ["", "BabelSnap-v0.1.3/"] {
        let work = tempfile::tempdir().unwrap();
        let zip = work.path().join("app.zip");
        let names = [
            format!("{wrapper}BabelSnap.exe"),
            format!("{wrapper}onnxruntime.dll"),
            format!("{wrapper}LICENSE"),
            format!("{wrapper}README.md"),
        ];
        package(&zip, &names.iter().map(String::as_str).collect::<Vec<_>>());
        let stage = work.path().join("staged");
        let manifest = archive::extract(File::open(&zip).unwrap(), &stage, "bs-app.exe").unwrap();
        assert!(manifest.lines().any(|line| {
            line == format!("{:x} bs-app.exe", Sha256::digest(names[0].as_bytes()))
        }));
        assert_eq!(
            fs::read_to_string(stage.join("bs-app.exe")).unwrap(),
            names[0]
        );
        assert!(stage.join("onnxruntime.dll").is_file());
    }
}

#[test]
fn rejects_unsafe_entries_before_creating_staging() {
    for name in [
        "../evil.exe",
        "folder/../evil.exe",
        "..\\evil.exe",
        "/evil.exe",
        "C:evil.exe",
        "C:\\evil.exe",
        "helper.dll:stream",
        "NUL.exe",
        "file.exe.",
        "babelsnap.EXE",
    ] {
        let work = tempfile::tempdir().unwrap();
        let zip = work.path().join("app.zip");
        let stage = work.path().join("staged");
        package(&zip, &["BabelSnap.exe", name]);
        assert!(
            matches!(
                archive::extract(File::open(&zip).unwrap(), &stage, "BabelSnap.exe"),
                Err(ApplyError::InvalidArchive)
            ),
            "{name}"
        );
        assert!(!stage.exists());
    }
    let work = tempfile::tempdir().unwrap();
    let zip = work.path().join("links.zip");
    let mut writer = ZipWriter::new(File::create_new(&zip).unwrap());
    writer
        .add_symlink(
            "BabelSnap.exe",
            "../library.exe",
            SimpleFileOptions::default(),
        )
        .unwrap();
    writer.finish().unwrap();
    assert!(matches!(
        archive::extract(
            File::open(&zip).unwrap(),
            &work.path().join("staged"),
            "BabelSnap.exe"
        ),
        Err(ApplyError::InvalidArchive)
    ));
}

const TAG: &str = "v0.1.3";

#[test]
fn private_cache_rejects_shared_acl_and_rehashes_before_launch() {
    let work = tempfile::tempdir().unwrap();
    let shared = work.path().join("shared profile");
    fs::create_dir_all(shared.join("BabelSnap-updates")).unwrap();
    private_dir::set_test_dacl(&shared.join("BabelSnap-updates"), "D:P(A;OICI;FA;;;WD)");
    assert!(matches!(
        UpdateCache::for_test(&shared),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied
    ));

    let cache = UpdateCache::for_test(work.path()).unwrap();
    // Reopening checks the Windows owner, exact inheritable ACEs and protected DACL.
    let reopened = UpdateCache::for_test(work.path()).unwrap();
    assert_eq!(cache.path(), reopened.path());
    let attempt = cache.new_attempt(TAG).unwrap();
    let path = attempt.package(InstallKind::Setup);
    assert!(path.starts_with(reopened.path()));
    assert!(!path.starts_with(&shared));
    let part = path.with_extension("exe.part");
    let content = b"original payload";
    let digest = Sha256::digest(content).into();
    fs::write(&part, content).unwrap();
    fs::rename(part, &path).unwrap();
    let verified = open_verified(&path, digest).unwrap();
    assert!(
        fs::write(&path, b"tampered").is_err(),
        "verified file must deny writes"
    );
    drop(verified);
    fs::write(&path, b"tampered").unwrap();

    let result = apply_at(
        attempt,
        InstallKind::Setup,
        digest,
        &StartupOptions::default(),
        &shared,
        UiLanguage::En,
        RunningApp {
            executable: &shared.join("BabelSnap.exe"),
            pid: std::process::id(),
        },
    );
    assert!(matches!(result, Err(ApplyError::Integrity)));
    assert!(!path.exists());
}

#[test]
fn setup_command_and_inno_forward_default_custom_and_isolated_context() {
    let app = RunningApp {
        executable: Path::new(r"C:\Program Files\BabelSnap\BabelSnap.exe"),
        pid: 123,
    };
    let installer = Path::new(r"C:\private\setup.exe");
    let root = PathBuf::from(r"F:\配置 {测试} & 用户\");
    for (isolated, custom_root) in [
        (false, None),
        (false, Some(root.clone())),
        (true, Some(root.clone())),
    ] {
        let options = StartupOptions {
            isolated,
            data_root: custom_root.clone(),
        };
        let command = setup_command(installer, &app, &options, UiLanguage::En).unwrap();
        assert_eq!(command.get_program(), installer);
        let args = command.get_args().collect::<Vec<_>>();
        assert!(args.contains(&OsStr::new("/BABELSNAPPID=123")));
        assert!(args.contains(&OsStr::new(r#""/DIR=C:\Program Files\BabelSnap""#)));
        assert_eq!(args.contains(&OsStr::new("/BABELSNAPISOLATED=1")), isolated);
        assert_eq!(
            args.iter()
                .find(|arg| arg.to_string_lossy().contains("/BABELSNAPDATAROOT="))
                .copied(),
            custom_root
                .as_ref()
                .map(|_| OsStr::new(r#""/BABELSNAPDATAROOT=F:\配置 {测试} & 用户\""#))
        );
    }

    let script = include_str!("../../../../packaging/windows/BabelSnap.iss");
    let forwarding_lines: Vec<_> = script
        .lines()
        .filter(|line| line.contains("Check: IsInAppUpdate"))
        .collect();
    assert_eq!(forwarding_lines.len(), 1);
    assert!(forwarding_lines[0].contains("Parameters: \"{code:UpdateLaunchArguments}\""));
    assert!(script.contains("Root := ExpandConstant('{param:BABELSNAPDATAROOT|}');"));
    assert!(script.contains("if ExpandConstant('{param:BABELSNAPISOLATED|0}') = '1' then"));
    assert!(
        script.contains("Result := Result + '--data-root \"' + Root + TrailingSlashes + '\"';")
    );
}

#[test]
fn same_version_retries_after_cancelled_setup_and_keeps_active_attempts() {
    let work = tempfile::tempdir().unwrap();
    let make_cache = || UpdateCache::for_test(work.path()).unwrap();
    let first = make_cache().new_attempt(TAG).unwrap();
    let first_path = first.directory().to_owned();
    let mut cancelled = make_cache().new_attempt(TAG).unwrap();
    let cancelled_path = cancelled.directory().to_owned();
    cancelled.begin_handoff().unwrap();
    let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
    let mut setup = detached(&cmd)
        .args(["/D", "/C"])
        .raw_arg("exit /b 2")
        .spawn()
        .unwrap();
    assert!(!setup.wait().unwrap().success());
    cancelled.handed_off(setup);
    drop(cancelled);
    let retry = make_cache().new_attempt(TAG).unwrap();
    assert_ne!(retry.directory(), first_path);
    assert_ne!(retry.directory(), cancelled_path);
    assert!(first_path.is_dir(), "concurrent download was removed");
    assert!(
        !cancelled_path.exists(),
        "finished installer directory was retained"
    );
    fs::write(retry.package(InstallKind::Setup), b"retry").unwrap();
}

#[test]
fn startup_cleanup_retries_after_setup_exits() {
    let work = tempfile::tempdir().unwrap();
    let mut attempt = UpdateCache::for_test(work.path())
        .unwrap()
        .new_attempt(TAG)
        .unwrap();
    let directory = attempt.directory().to_owned();
    let package = attempt.package(InstallKind::Setup);
    fs::write(&package, b"setup fixture").unwrap();
    attempt.begin_handoff().unwrap();
    let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
    let mut setup = detached(&cmd)
        .args(["/D", "/Q"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = setup.stdin.take().unwrap();
    attempt.handed_off(setup);
    drop(attempt);

    UpdateCache::for_test(work.path())
        .unwrap()
        .cleanup_after_startup();
    assert!(package.is_file(), "running Setup was removed");
    stdin.write_all(b"exit\r\n").unwrap();
    drop(stdin);
    let started = Instant::now();
    while directory.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(18),
            "finished Setup should be removed by the delayed pass"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn portable_preflight_rejects_directory_without_add_subdirectory_permission() {
    let work = tempfile::tempdir().unwrap();
    let target = work.path().join("install");
    let staged = work.path().join("staged");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&staged).unwrap();
    // FILE_ADD_SUBDIRECTORY is 0x4. Leave FILE_ADD_FILE and DELETE allowed.
    private_dir::set_test_dacl(&target, "D:P(D;;0x4;;;WD)(A;OICI;FA;;;WD)");
    let file = target.join("file-probe");
    drop(File::create_new(&file).unwrap());
    fs::remove_file(file).unwrap();
    assert!(matches!(
        preflight(&staged, &target),
        Err(ApplyError::ReadOnly)
    ));
    private_dir::set_test_dacl(&target, "D:P(A;OICI;FA;;;WD)");
    assert!(preflight(&staged, &target).is_ok());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
}

#[test]
fn portable_preflight_rejects_existing_file_without_delete_sharing() {
    let work = tempfile::tempdir().unwrap();
    let target = work.path().join("install");
    let staged = work.path().join("staged");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&staged).unwrap();
    let dll = target.join("onnxruntime.dll");
    fs::write(&dll, b"old dll").unwrap();
    fs::write(staged.join("onnxruntime.dll"), b"new dll").unwrap();
    let pinned = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&dll)
        .unwrap();
    assert!(matches!(
        preflight(&staged, &target),
        Err(ApplyError::ReadOnly)
    ));
    drop(pinned);
    assert!(preflight(&staged, &target).is_ok());
}

#[test]
fn portable_preflight_recovers_when_delete_sharing_becomes_available() {
    let work = tempfile::tempdir().unwrap();
    let staged = work.path().join("staged");
    fs::create_dir(&staged).unwrap();
    let exe = work.path().join("BabelSnap.exe");
    fs::write(&exe, b"old").unwrap();
    fs::write(staged.join("BabelSnap.exe"), b"new").unwrap();
    let pinned = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&exe)
        .unwrap();
    assert_eq!(
        check_replaceable(&exe).unwrap_err().raw_os_error(),
        Some(ERROR_SHARING_VIOLATION as i32)
    );
    let mut lock = Some(pinned);
    preflight_with_wait(&staged, work.path(), |_| {
        drop(lock.take().expect("unexpected second retry"));
    })
    .unwrap();
    assert!(lock.is_none(), "no retry after the sharing violation");
    assert_eq!(fs::read(exe).unwrap(), b"old");
}

#[test]
fn portable_applies_or_rolls_back_and_consumes_notice_on_relaunch() {
    let work = tempfile::Builder::new()
        .prefix("BabelSnap & [更新] ")
        .tempdir()
        .unwrap();
    let binary = fixture_exe(work.path());
    for change in [PortableChange::None, PortableChange::LockDestination] {
        exercise_portable(work.path(), &binary, change);
    }
}

#[test]
fn portable_rejects_changed_staging_and_emits_failure_notice() {
    let work = tempfile::tempdir().unwrap();
    let binary = fixture_exe(work.path());
    for change in [
        PortableChange::Tamper,
        PortableChange::Missing,
        PortableChange::Unexpected,
    ] {
        exercise_portable(work.path(), &binary, change);
    }
}

fn fixture_exe(root: &Path) -> Vec<u8> {
    let source = root.join("fixture.rs");
    let binary = root.join("fixture.exe");
    fs::write(
        &source,
        r#"
        use std::{fs, io::{self, Read}, path::Path};
        fn main() {
            let args: Vec<_> = std::env::args_os().skip(1).collect();
            if args.first().is_some_and(|arg| arg == "--wait") {
                let exe = std::env::current_exe().unwrap();
                fs::write(exe.with_extension("waiting"), []).unwrap();
                assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
                return;
            }
            assert_eq!(args.len(), 3);
            assert_eq!(args[0], "--isolated");
            assert_eq!(args[1], "--data-root");
            fs::write(Path::new(&args[2]).join("restarted.txt"), b"restarted").unwrap();
        }
    "#,
    )
    .unwrap();
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let result = Command::new(compiler)
        .arg(source)
        .arg("-o")
        .arg(&binary)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read(binary).unwrap()
}

#[derive(Debug)]
enum PortableChange {
    None,
    LockDestination,
    Tamper,
    Missing,
    Unexpected,
}

fn exercise_portable(root: &Path, binary: &[u8], change: PortableChange) {
    let profile = root.join(format!("配置 {change:?}"));
    let install = profile.join("install directory");
    fs::create_dir_all(&install).unwrap();
    let cache = UpdateCache::for_test(root).unwrap();
    let attempt = UpdateCache::for_test(root)
        .unwrap()
        .new_attempt(TAG)
        .unwrap();
    let attempt_path = attempt.directory().to_owned();
    let executable = install.join("BabelSnap.exe");
    let mut updated_binary = binary.to_vec();
    updated_binary.extend_from_slice(b"updated");
    fs::write(&executable, binary).unwrap();
    let dll = install.join("onnxruntime.dll");
    fs::write(&dll, b"old DLL").unwrap();
    let replaced_before_failure = install.join("a first.dll");
    fs::write(&replaced_before_failure, b"first old DLL").unwrap();
    let zip_path = attempt.package(InstallKind::Portable);
    let mut zip = ZipWriter::new(File::create_new(&zip_path).unwrap());
    for (name, content) in [
        ("a first.dll", b"first new DLL".as_slice()),
        ("Count", b"count payload".as_slice()),
        ("Values", b"".as_slice()),
        ("onnxruntime.dll", b"new DLL".as_slice()),
        ("BabelSnap.exe", updated_binary.as_slice()),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
    let digest = Sha256::digest(fs::read(zip_path).unwrap()).into();
    let mut original = detached(&executable)
        .arg("--wait")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let waiting = executable.with_extension("waiting");
    while !waiting.is_file() {
        assert!(
            original.try_wait().unwrap().is_none(),
            "fixture exited early"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "fixture did not start"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let applied = apply_at(
        attempt,
        InstallKind::Portable,
        digest,
        &StartupOptions {
            isolated: true,
            data_root: Some(profile.clone()),
        },
        &profile,
        UiLanguage::ZhHans,
        RunningApp {
            executable: &executable,
            pid: original.id(),
        },
    );
    // Child::wait closes stdin, releasing the fixture even on a failed handoff.
    if let Err(error) = applied {
        let status = original.wait();
        panic!("portable handoff failed for {change:?}: {error:?} (fixture: {status:?})");
    }
    let lock = matches!(change, PortableChange::LockDestination).then(|| {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&dll)
            .unwrap()
    });
    let staged = attempt_path.join("staged");
    match change {
        PortableChange::Tamper => fs::write(staged.join("onnxruntime.dll"), b"tampered").unwrap(),
        PortableChange::Missing => fs::remove_file(staged.join("onnxruntime.dll")).unwrap(),
        PortableChange::Unexpected => fs::write(staged.join("extra.dll"), b"extra").unwrap(),
        _ => {}
    }
    assert!(original.wait().unwrap().success());
    let start = Instant::now();
    while !profile.join("restarted.txt").is_file() || attempt_path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "portable helper did not finish"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(lock);
    assert!(!cache.take_rollback_notice(&root.join("other profile")));
    let should_fail = !matches!(change, PortableChange::None);
    assert_eq!(cache.take_rollback_notice(&profile), should_fail);
    assert!(!cache.take_rollback_notice(&profile));
    if should_fail {
        assert_eq!(fs::read(executable).unwrap(), binary);
        assert_eq!(fs::read(dll).unwrap(), b"old DLL");
        assert_eq!(fs::read(replaced_before_failure).unwrap(), b"first old DLL");
        assert!(!install.join("Count").exists());
        assert!(!install.join("Values").exists());
        assert!(!install.join("extra.dll").exists());
    } else {
        assert_eq!(fs::read(executable).unwrap(), updated_binary);
        assert_eq!(fs::read(dll).unwrap(), b"new DLL");
        assert_eq!(fs::read(install.join("Count")).unwrap(), b"count payload");
        assert!(fs::read(install.join("Values")).unwrap().is_empty());
    }
}
