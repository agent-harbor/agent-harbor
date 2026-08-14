// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("cargo-test-catalog must live at <workspace>/crates/cargo-test-catalog")
        .to_owned()
}

fn log_size(path: &std::path::Path) -> u64 {
    fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

#[test]
fn cargo_lock_matches_windows_dependency_resolution() {
    let root = workspace_root();
    let log_dir = root.join("target/test-logs/cargo-lock-contract");
    fs::create_dir_all(&log_dir).expect("create Cargo lock contract log directory");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after the Unix epoch")
        .as_nanos();
    let log = log_dir.join(format!(
        "windows-resolution-{}-{}.log",
        std::process::id(),
        nonce
    ));
    let command_line = "cargo metadata --locked --offline --filter-platform \
                        x86_64-pc-windows-msvc --format-version 1";
    fs::write(
        &log,
        format!("contract: detours-rs must not directly depend on cc\ncommand: {command_line}\nstatus: not started\n"),
    )
    .expect("initialize Cargo lock contract log");

    let lock_path = root.join("Cargo.lock");
    let lock_text = fs::read_to_string(&lock_path).unwrap_or_else(|error| {
        let _ = fs::write(&log, format!("read {}: {error}\n", lock_path.display()));
        panic!(
            "read Cargo.lock: {error}; log={} ({} bytes)",
            log.display(),
            log_size(&log)
        )
    });
    let lock: toml::Value = lock_text.parse().unwrap_or_else(|error| {
        let _ = fs::write(&log, format!("parse {}: {error}\n", lock_path.display()));
        panic!(
            "parse Cargo.lock: {error}; log={} ({} bytes)",
            log.display(),
            log_size(&log)
        )
    });
    let packages = lock.get("package").and_then(toml::Value::as_array).unwrap_or_else(|| {
        let _ = fs::write(&log, "Cargo.lock has no package array\n");
        panic!(
            "Cargo.lock has no package array; log={} ({} bytes)",
            log.display(),
            log_size(&log)
        )
    });
    let detours_packages: Vec<_> = packages
        .iter()
        .filter(|package| package.get("name").and_then(toml::Value::as_str) == Some("detours-rs"))
        .collect();
    let detours_dependencies = detours_packages
        .first()
        .and_then(|package| package.get("dependencies"))
        .and_then(toml::Value::as_array);
    let direct_cc_edges: Vec<_> = detours_dependencies
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .filter(|dependency| *dependency == "cc" || dependency.starts_with("cc "))
        .collect();
    if detours_packages.len() != 1 || !direct_cc_edges.is_empty() {
        fs::write(
            &log,
            format!(
                "detours-rs package count: {}\ndirect cc edges: {direct_cc_edges:?}\n",
                detours_packages.len()
            ),
        )
        .expect("record Cargo.lock dependency contract failure");
        panic!(
            "detours-rs Cargo.lock dependency contract failed; log={} ({} bytes)",
            log.display(),
            log_size(&log)
        );
    }

    let output = Command::new("cargo")
        .current_dir(&root)
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--filter-platform",
            "x86_64-pc-windows-msvc",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap_or_else(|error| {
            fs::write(
                &log,
                format!("command: {command_line}\nlaunch error: {error}\n"),
            )
            .expect("record Cargo metadata launch error");
            panic!(
                "launch cargo metadata: {error}; log={} ({} bytes)",
                log.display(),
                log_size(&log)
            )
        });
    fs::write(
        &log,
        format!(
            "command: {command_line}\nstatus: {}\n\
             --- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )
    .unwrap_or_else(|error| panic!("write Cargo lock contract log {}: {error}", log.display()));
    let size = log_size(&log);

    assert!(
        output.status.success(),
        "Cargo.lock does not match the Windows-target dependency graph; log={} ({size} bytes)",
        log.display()
    );
}
