// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Source-level contract tests for the macOS FSKit extension.
//!
//! The extension is Swift code that is built and deployed outside the Rust test
//! process. These tests keep critical Swift-to-Rust FFI handoffs covered by the
//! regular Rust suite.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[test]
fn fskit_extension_capacity_backstore_honors_explicit_backing_dir() {
    let root = workspace_root();
    let log = log_path(&root, "fskit-extension-backstore-backing-dir");
    let volume_path = root
        .join("adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFsVolume.swift");
    let header_path =
        root.join("adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitFFI.h");

    let volume = fs::read_to_string(&volume_path).unwrap_or_else(|err| {
        panic_with_log(
            &format!("failed to read {}", volume_path.display()),
            &log,
            Some(&err.to_string()),
        )
    });
    let header = fs::read_to_string(&header_path).unwrap_or_else(|err| {
        panic_with_log(
            &format!("failed to read {}", header_path.display()),
            &log,
            Some(&err.to_string()),
        )
    });
    write_log(
        &log,
        &format!(
            "volume={}\nheader={}\nvolume_bytes={}\nheader_bytes={}",
            volume_path.display(),
            header_path.display(),
            volume.len(),
            header.len()
        ),
    );

    assert_contains(
        &volume,
        "@_silgen_name(\"af_set_backstore_create_in_dir\")",
        "Swift extension must bind the explicit-directory BumpAllocator FFI",
        &log,
    );
    assert_contains(
        &header,
        "int af_set_backstore_create_in_dir(uint64_t fs, uint64_t capacity_bytes, uint64_t block_size, const char* backing_dir);",
        "bridging header must declare the explicit-directory BumpAllocator FFI",
        &log,
    );
    assert_contains(
        &volume,
        "json[\"backing_dir\"] as? String, !backingDir.isEmpty",
        "Swift backstore xattr handling must parse non-empty backing_dir",
        &log,
    );
    assert_contains(
        &volume,
        "backingDir.withCString",
        "Swift must pass backing_dir as a stable C string for the FFI call",
        &log,
    );
    assert_contains(
        &volume,
        "af_set_backstore_create_in_dir(handleId, capacity, blockSize, cBackingDir)",
        "capacity mode with backing_dir must call the explicit-directory FFI",
        &log,
    );
    assert_contains(
        &volume,
        "af_set_backstore_create(handleId, capacity, blockSize)",
        "capacity mode without backing_dir must keep the sandbox-safe fallback",
        &log,
    );
}

fn assert_contains(haystack: &str, needle: &str, message: &str, log: &Path) {
    if !haystack.contains(needle) {
        panic_with_log(message, log, Some(&format!("missing fragment: {needle}")));
    }
}

fn write_log(log: &Path, message: &str) {
    if let Some(parent) = log.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|err| panic!("failed to create {}: {err}", parent.display()));
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap_or_else(|err| panic!("failed to open {}: {err}", log.display()));
    writeln!(file, "{message}")
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
}

fn panic_with_log(prefix: &str, log: &Path, detail: Option<&str>) -> ! {
    if let Some(detail) = detail {
        write_log(log, detail);
    }
    let size = fs::metadata(log).map(|metadata| metadata.len()).unwrap_or(0);
    panic!("{prefix}; log={} ({size} bytes)", log.display());
}

fn log_path(root: &Path, name: &str) -> PathBuf {
    target_dir(root)
        .join("test-logs")
        .join("fskit-extension-contract")
        .join(format!("{name}-{}.log", std::process::id()))
}

fn target_dir(root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => {
            let dir = PathBuf::from(dir);
            if dir.is_absolute() {
                dir
            } else {
                root.join(dir)
            }
        }
        _ => root.join("target"),
    }
}

fn workspace_root() -> PathBuf {
    let mut current = std::env::current_dir().expect("current dir");
    loop {
        let cargo_toml = current.join("Cargo.toml");
        if cargo_toml.exists() {
            let content = fs::read_to_string(&cargo_toml)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", cargo_toml.display()));
            if content.contains("[workspace]") {
                return current;
            }
        }
        current = current
            .parent()
            .unwrap_or_else(|| panic!("could not find workspace root from current directory"))
            .to_path_buf();
    }
}
