use std::{env, path::PathBuf, process::Command};

fn sdk_resource_compiler() -> PathBuf {
    #[cfg(windows)]
    if let Some(sdk) = find_msvc_tools::find_windows_sdk(std::env::consts::ARCH)
        && let Some(rc) = sdk
            .path()
            .map(|dir| dir.join("rc.exe"))
            .find(|rc| rc.is_file())
    {
        return rc;
    }
    PathBuf::from("rc.exe")
}

fn link_window_icon() {
    println!("cargo:rerun-if-changed=assets/window.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let resource = out.join(if msvc { "window.res" } else { "window.o" });
    let mut compiler = if msvc {
        let mut cmd = Command::new(sdk_resource_compiler());
        cmd.args(["/nologo", "/fo"]).arg(&resource).arg("window.rc");
        cmd
    } else {
        println!("cargo:rerun-if-env-changed=WINDRES");
        let mut cmd = Command::new(env::var_os("WINDRES").unwrap_or_else(|| "windres".into()));
        cmd.args(["-i", "window.rc", "-O", "coff", "-o"])
            .arg(&resource);
        cmd
    };
    assert!(
        compiler
            .current_dir("assets")
            .status()
            .expect("Windows resource compiler")
            .success()
    );
    println!("cargo:rustc-link-arg-bin=bs-app={}", resource.display());
}

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        link_window_icon();
    }
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-light".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", config).expect("compile BabelSnap Slint UI");
}
