#![allow(clippy::disallowed_methods)]
// Build scripts must emit Cargo directives via println!
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-rest-server that embeds git metadata for version identification.
//!
//! This enables distinguishing between release builds and development builds,
//! consistent with the ah-cli version format.

use std::process::Command;

fn main() {
    // Re-run when HEAD moves (branch switch or new commit).
    emit_git_rerun();

    // Re-run if the embedded webui bundle changes. `rust_embed` (see
    // `src/webui_assets.rs`, `#[folder = "../../webui/app/dist/client/"]`)
    // embeds these files at compile time, but Cargo does not otherwise track
    // them, so without this directive an incremental build can re-link `ah`
    // against a stale (or empty) webui embed after the CSR bundle is rebuilt.
    // The directory may be absent (`#[allow_missing = true]`); watching a
    // not-yet-existent path is fine — Cargo re-runs the build script once it
    // appears. Watch the directory and its Vite manifest so any rebuild shows.
    println!("cargo:rerun-if-changed=../../webui/app/dist/client");
    println!("cargo:rerun-if-changed=../../webui/app/dist/client/.vite/manifest.json");
    // Escape hatch for CI/release tooling to force a re-embed (e.g. right after
    // `build-webui-csr-embed`) without having to touch tracked source.
    println!("cargo:rerun-if-env-changed=AH_WEBUI_EMBED_REBUILD");

    // Get git SHA (short hash)
    let git_sha = run_git(&["rev-parse", "--short", "HEAD"]).unwrap_or_default();
    println!("cargo:rustc-env=GIT_SHA={}", git_sha);

    // Get git branch
    let git_branch = run_git(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    println!("cargo:rustc-env=GIT_BRANCH={}", git_branch);

    // Check if working tree is dirty
    let git_dirty = run_git(&["status", "--porcelain"]).map(|s| !s.is_empty()).unwrap_or(false);
    println!("cargo:rustc-env=GIT_DIRTY={}", git_dirty);

    // Get git describe (includes tag info if available)
    let git_describe = run_git(&["describe", "--tags", "--always", "--dirty"]).unwrap_or_default();
    println!("cargo:rustc-env=GIT_DESCRIBE={}", git_describe);

    // Build profile
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=BUILD_PROFILE={}", profile);

    // Build timestamp (ISO 8601)
    let timestamp = chrono_lite_timestamp();
    println!("cargo:rustc-env=BUILD_TIMESTAMP={}", timestamp);

    // AgentFS import-mount FUSE gate.
    //
    // The `fuser` crate's build script links macFUSE UNCONDITIONALLY on macOS
    // (pkg-config `-lfuse`), so any macOS build that compiles `fuser` produces a
    // hard `LC_LOAD_DYLIB /usr/local/lib/libfuse.2.dylib`. In the shipped,
    // hardened-runtime app that dylib is absent on most machines and, when
    // present, is rejected by Library Validation (different Team ID). So on macOS
    // `fuser` is an OPT-IN dependency behind the `agentfs-import-fuse` feature and
    // the shipped build omits it, falling back to static materialization. On Linux
    // `fuser` uses the pure-Rust mount path (no external dylib) and is always on.
    //
    // Expose a single `agentfs_fuse` cfg so the source gates all fuser-using code
    // in one consistent way instead of repeating the platform+feature predicate.
    println!("cargo:rustc-check-cfg=cfg(agentfs_fuse)");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let fuse_feature = std::env::var("CARGO_FEATURE_AGENTFS_IMPORT_FUSE").is_ok();
    if target_os == "linux" || (target_os == "macos" && fuse_feature) {
        println!("cargo:rustc-cfg=agentfs_fuse");
    }
}

/// Emit `rerun-if-changed` for the files that move when HEAD changes.
///
/// This is a workspace where `.git` is a symlink/pointer at the repo root, NOT
/// inside the crate directory. The naive crate-relative `.git/HEAD` therefore
/// resolves to a perpetually-MISSING `crates/<crate>/.git/HEAD`, and Cargo treats
/// a missing `rerun-if-changed` target as always-stale — forcing a full rebuild
/// of this crate (and everything downstream) on EVERY invocation. Resolve the
/// real git dir with `git rev-parse` and watch its `HEAD` (branch switch) and
/// `logs/HEAD` (new commits). Only emit paths that actually exist, so a missing
/// reflog can never reintroduce the always-rebuild. Note: we intentionally do NOT
/// watch `.git/index` — the build script's own `git status` call refreshes the
/// index stat cache, which would churn its mtime every build; the resulting
/// `GIT_DIRTY` staleness only affects a cosmetic version string.
fn emit_git_rerun() {
    if let Some(git_dir) = run_git(&["rev-parse", "--absolute-git-dir"]) {
        for rel in ["HEAD", "logs/HEAD"] {
            let path = format!("{}/{}", git_dir, rel);
            if std::path::Path::new(&path).exists() {
                println!("cargo:rerun-if-changed={}", path);
            }
        }
    }
}

/// Run a git command and return trimmed stdout, or None if it fails.
fn run_git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Generate an ISO 8601 timestamp without external dependencies.
/// Format: YYYY-MM-DD (we keep it simple, just the date)
fn chrono_lite_timestamp() -> String {
    // Use the SOURCE_DATE_EPOCH if set (for reproducible builds)
    if let Ok(epoch) = std::env::var("SOURCE_DATE_EPOCH") {
        if let Ok(secs) = epoch.parse::<i64>() {
            return format_unix_timestamp(secs);
        }
    }

    // Otherwise use current time via date command (portable)
    Command::new("date")
        .args(["+%Y-%m-%d"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Format a Unix timestamp as YYYY-MM-DD
fn format_unix_timestamp(secs: i64) -> String {
    // Simple calculation - days since epoch, then to year/month/day
    // This is a simplified version that works for dates from 1970-2099
    let days_since_epoch = secs / 86400;

    // Calculate year, month, day from days since 1970-01-01
    let mut year = 1970;
    let mut remaining_days = days_since_epoch;

    loop {
        let days_in_year = if is_leap_year(year) { 366 } else { 365 };
        if remaining_days < days_in_year {
            break;
        }
        remaining_days -= days_in_year;
        year += 1;
    }

    let leap = is_leap_year(year);
    let days_in_months: [i64; 12] = if leap {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };

    let mut month = 1;
    for days in days_in_months {
        if remaining_days < days {
            break;
        }
        remaining_days -= days;
        month += 1;
    }

    let day = remaining_days + 1;

    format!("{:04}-{:02}-{:02}", year, month, day)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}
