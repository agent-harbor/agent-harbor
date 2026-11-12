// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use ah_background::{
    DEFAULT_WINDOW_WIDTH, MAX_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT, VISUAL_CAPTURE_SLUGS,
};

const THEMES: &[&str] = &["dark", "light"];

#[test]
fn capture_visuals_writes_complete_nonblank_png_matrix() {
    let temp = tempfile::tempdir().expect("temp capture dir");
    let output_dir = temp.path().join("launcher");
    let log_path = temp.path().join("capture-visuals.log");
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_ah-background"));
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");

    let output = capture_command(&repo_root, &binary, &output_dir)
        .reliable_output()
        .expect("run capture command");
    write_command_log(&log_path, &output.stdout, &output.stderr);
    if !output.status.success() {
        panic_with_log("capture command failed", &log_path);
    }

    let files = fs::read_dir(&output_dir)
        .unwrap_or_else(|_| panic_with_log("capture output directory missing", &log_path))
        .map(|entry| entry.expect("capture dir entry").path())
        .collect::<Vec<_>>();
    assert_eq!(
        files.len(),
        VISUAL_CAPTURE_SLUGS.len() * THEMES.len(),
        "unexpected capture count"
    );

    for slug in VISUAL_CAPTURE_SLUGS {
        let mut corner_pixels = Vec::new();
        for theme in THEMES {
            let path = find_capture(&files, slug, theme).unwrap_or_else(|| {
                panic!(
                    "missing {theme} capture for slug {slug}; log={}",
                    log_path.display()
                )
            });
            corner_pixels.push(assert_png_is_expected_size_and_nonblank(&path));
        }
        assert_ne!(
            corner_pixels[0], corner_pixels[1],
            "dark and light captures of {slug} share the same surface color"
        );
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

fn find_capture(files: &[PathBuf], slug: &str, theme: &str) -> Option<PathBuf> {
    let prefix = format!("slint-{slug}-{DEFAULT_WINDOW_WIDTH}x");
    let suffix = format!("-{theme}.png");
    files
        .iter()
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(&suffix))
        })
        .cloned()
}

/// Check size and content, and return a pixel from inside the composer
/// surface so the caller can compare themes.
fn assert_png_is_expected_size_and_nonblank(path: &Path) -> image::Rgba<u8> {
    let bytes = fs::read(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .unwrap_or_else(|err| panic!("decode {}: {err}", path.display()));
    assert_eq!(
        image.width(),
        DEFAULT_WINDOW_WIDTH,
        "width for {}",
        path.display()
    );
    assert!(
        (MIN_WINDOW_HEIGHT..=MAX_WINDOW_HEIGHT).contains(&image.height()),
        "height {} for {}",
        image.height(),
        path.display()
    );

    let rgba = image.to_rgba8();
    let first = rgba.pixels().next().copied().expect("first pixel");
    assert!(
        rgba.pixels().any(|pixel| *pixel != first),
        "capture has no visible variation: {}",
        path.display()
    );
    *rgba.get_pixel(DEFAULT_WINDOW_WIDTH - 24, image.height() - 6)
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

#[test]
fn tray_gallery_renders_every_state() {
    let temp = tempfile::tempdir().expect("temp gallery dir");
    let output = temp.path().join("tray-gallery.png");
    let log_path = temp.path().join("tray-gallery.log");
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_ah-background"));
    let result = Command::new(binary)
        .arg("--capture-tray-gallery")
        .arg(&output)
        .reliable_output()
        .expect("run tray gallery");
    write_command_log(&log_path, &result.stdout, &result.stderr);
    if !result.status.success() {
        panic_with_log("tray gallery command failed", &log_path);
    }
    let image = image::open(&output).expect("decode tray gallery").to_rgba8();
    // 7 columns × 60px per panel, two panels; 8 states × 2 rendering modes.
    assert_eq!((image.width(), image.height()), (840, 960));
    let background = *image.get_pixel(0, 0);
    let drawn = image.pixels().filter(|pixel| **pixel != background).count();
    assert!(
        drawn > 10_000,
        "gallery has too little drawn content: {drawn}"
    );
}
