#![cfg(windows)]

use std::{
    io,
    process::{Command, Stdio},
};

#[test]
fn version_exits_cleanly_when_stdout_pipe_has_no_reader() {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_bs-app"))
        .arg("--version")
        .stdout(Stdio::from(writer))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{:?}", output.stderr);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}
