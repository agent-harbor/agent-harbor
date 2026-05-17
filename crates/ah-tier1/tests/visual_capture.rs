// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use ah_tier1::{DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH};

const CAPTURE_SLUGS: &[&str] = &[
    "coding-empty",
    "coding-filled",
    "coding-error",
    "coding-loading",
    "coding-success",
    "coding-daemon-failure",
    "coding-long-prompt",
    "coding-agent-focus",
    "coding-advanced",
    "chat-empty",
    "chat-filled",
    "chat-launch-ready",
    "chat-validation",
    "chat-loading",
    "chat-draft-ready",
    "chat-partial-fanout",
    "chat-service-focus",
    "chat-mode-switch-draft",
    "chat-unsupported-capability",
    "chat-unavailable",
];

#[test]
fn capture_visuals_writes_complete_nonblank_png_matrix() {
    let temp = tempfile::tempdir().expect("temp capture dir");
    let output_dir = temp.path().join("slint-tier1");
    let log_path = temp.path().join("capture-visuals.log");
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_ah-tier1"));
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");

    let output = capture_command(&repo_root, &binary, &output_dir)
        .output()
        .expect("run capture command");
    write_command_log(&log_path, &output.stdout, &output.stderr);
    if !output.status.success() {
        panic_with_log("capture command failed", &log_path);
    }

    let files = fs::read_dir(&output_dir)
        .unwrap_or_else(|_| panic_with_log("capture output directory missing", &log_path))
        .map(|entry| entry.expect("capture dir entry").path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), CAPTURE_SLUGS.len(), "unexpected capture count");

    for slug in CAPTURE_SLUGS {
        let path = find_capture(&files, slug).unwrap_or_else(|| {
            panic!(
                "missing capture for slug {slug}; log={}",
                log_path.display()
            )
        });
        assert_png_is_expected_size_and_nonblank(&path);
    }
}

fn capture_command(repo_root: &Path, binary: &Path, output_dir: &Path) -> Command {
    let mut command = if cfg!(target_os = "linux") && std::env::var_os("DISPLAY").is_none() {
        let mut command = Command::new(repo_root.join("scripts/xvfb-run-test.sh"));
        command.arg(binary);
        command
    } else {
        Command::new(binary)
    };
    command.current_dir(repo_root).arg("--capture-visuals").arg(output_dir);
    command
}

fn find_capture(files: &[PathBuf], slug: &str) -> Option<PathBuf> {
    let needle = format!(
        "slint-{slug}-{}x{}",
        DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT
    );
    files
        .iter()
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&needle) && name.ends_with("-dark.png"))
        })
        .cloned()
}

fn assert_png_is_expected_size_and_nonblank(path: &Path) {
    let bytes = fs::read(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .unwrap_or_else(|err| panic!("decode {}: {err}", path.display()));
    assert_eq!(
        image.width(),
        DEFAULT_WINDOW_WIDTH,
        "width for {}",
        path.display()
    );
    assert_eq!(
        image.height(),
        DEFAULT_WINDOW_HEIGHT,
        "height for {}",
        path.display()
    );

    let rgba = image.to_rgba8();
    let first = rgba.pixels().next().copied().expect("first pixel");
    assert!(
        rgba.pixels().any(|pixel| *pixel != first),
        "capture has no visible variation: {}",
        path.display()
    );
}

fn write_command_log(path: &Path, stdout: &[u8], stderr: &[u8]) {
    let mut log = Vec::new();
    log.extend_from_slice(b"--- stdout ---\n");
    log.extend_from_slice(stdout);
    log.extend_from_slice(b"\n--- stderr ---\n");
    log.extend_from_slice(stderr);
    fs::write(path, log).expect("write capture command log");
}

fn panic_with_log(message: &str, log_path: &Path) -> ! {
    let size = fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
    panic!("{message}; log={} size={} bytes", log_path.display(), size);
}
