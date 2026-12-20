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

/// The FSKit adapter decides what a call with no caller identity does from
/// the core's own permission setting
/// (`specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md` § Caller Identity,
/// SEC-984). The Swift binding must name the exported query with the same
/// signature, and the volume must ask it rather than keep a setting of its own.
#[test]
fn fskit_extension_asks_the_core_whether_it_enforces_permissions() {
    let root = workspace_root();
    let log = log_path(&root, "fskit-extension-enforces-permissions");
    let volume_path = root
        .join("adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFsVolume.swift");
    let c_api_path = root.join("crates/agentharborfs-ffi/src/c_api.rs");

    let read = |path: &Path| {
        fs::read_to_string(path).unwrap_or_else(|err| {
            panic_with_log(
                &format!("failed to read {}", path.display()),
                &log,
                Some(&err.to_string()),
            )
        })
    };
    let volume = read(&volume_path);
    let c_api = read(&c_api_path);
    write_log(
        &log,
        &format!(
            "volume={}\nc_api={}\nvolume_bytes={}\nc_api_bytes={}",
            volume_path.display(),
            c_api_path.display(),
            volume.len(),
            c_api.len()
        ),
    );

    assert_contains(
        &c_api,
        "pub unsafe extern \"C\" fn af_fs_enforces_permissions(fs: AfFs) -> i32 {",
        "the core's C API must export the permission-enforcement query",
        &log,
    );
    assert_contains(
        &volume,
        "@_silgen_name(\"af_fs_enforces_permissions\")\nfunc af_fs_enforces_permissions(_ fs: UInt64) -> Int32",
        "Swift extension must bind the permission-enforcement query with the exported signature",
        &log,
    );
    assert_contains(
        &volume,
        "CallerResolution.coreEnforcesPermissions(queryAnswer: af_fs_enforces_permissions(fs))",
        "the volume's caller resolution must take the core's answer to the query",
        &log,
    );
}

/// An FSKit call runs only under a PID the core registered: the caller's,
/// or the extension's own when the core does not enforce permissions; with
/// neither it fails with `EPERM` (`specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md`
/// § Caller Identity, `specs/AgentHarborFS/AgentHarborFS-Permissions.md`
/// § Terminology, SEC-984). The decision itself is tested in the
/// `AgentHarborFSOpenRecords` package (`just test-fskit-open-records`); this
/// test pins the volume's side of it, which that package cannot reach: the
/// registration answers nil when refused rather than a PID of its own, the
/// volume's PID for core calls comes only from the resolution, and the
/// extension's own PID is read in one place, for its identity.
#[test]
fn fskit_extension_runs_calls_only_under_registered_pids() {
    let root = workspace_root();
    let log = log_path(&root, "fskit-extension-registered-pids");
    let volume_path = root
        .join("adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFsVolume.swift");
    let volume = fs::read_to_string(&volume_path).unwrap_or_else(|err| {
        panic_with_log(
            &format!("failed to read {}", volume_path.display()),
            &log,
            Some(&err.to_string()),
        )
    });
    write_log(
        &log,
        &format!(
            "volume={}\nvolume_bytes={}",
            volume_path.display(),
            volume.len()
        ),
    );

    let registration = function_body(
        &volume,
        "private func registeredPid(for identity: CallerProcessIdentity) -> UInt32? {",
        &log,
    );
    let returns: Vec<&str> = registration
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("return"))
        .collect();
    write_log(&log, &format!("registeredPid returns: {returns:?}"));
    if returns != ["return cached", "return nil", "return registeredPid"] {
        panic_with_log(
            "the volume's registration must answer the cached or newly registered PID, or nil when the core refuses",
            &log,
            Some(&format!("returns: {returns:?}")),
        );
    }

    assert_contains(
        &volume,
        "fileprivate func getCallingPid() throws -> UInt32 {\n        guard let caller = callerResolution().resolve() else {\n            throw fs_errorForPOSIXError(POSIXError.EPERM.rawValue)\n        }\n        return caller.registeredPid\n    }",
        "the volume's PID for a core call must come from the caller resolution, and a call with no caller must fail with EPERM",
        &log,
    );

    let raw_pid_reads = volume.matches("getpid()").count();
    write_log(&log, &format!("getpid() occurrences: {raw_pid_reads}"));
    assert_contains(
        &volume,
        "private static let extensionIdentity = CallerProcessIdentity(\n        pid: getpid(),",
        "the extension's own identity must be read from its process",
        &log,
    );
    if raw_pid_reads != 1 {
        panic_with_log(
            "the extension's PID must be read only for its identity, never used as a call's PID directly",
            &log,
            Some(&format!("getpid() occurrences: {raw_pid_reads}")),
        );
    }
}

/// The body of the Swift function whose declaration line is `signature`: the
/// text after it up to the first line that closes it at the declaration's
/// indentation.
fn function_body<'a>(source: &'a str, signature: &str, log: &Path) -> &'a str {
    let start = source.find(signature).unwrap_or_else(|| {
        panic_with_log(
            "function not found",
            log,
            Some(&format!("missing fragment: {signature}")),
        )
    });
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = &source[line_start..start];
    let body_start = start + signature.len();
    let closing = format!("\n{indent}}}");
    let len = source[body_start..].find(&closing).unwrap_or_else(|| {
        panic_with_log(
            "function end not found",
            log,
            Some(&format!("no closing brace for: {signature}")),
        )
    });
    &source[body_start..body_start + len]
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
