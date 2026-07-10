#![allow(clippy::disallowed_methods)]
// Build scripts must emit Cargo directives via println!
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-cli that embeds git metadata for version identification.
//!
//! This enables distinguishing between release builds and development builds:
//! - Release: `0.1.0`
//! - Dev/CI:  `0.1.0-dev+a1b2c3d.main`
//! - Dirty:   `0.1.0-dev+a1b2c3d.dirty`
//!
//! The embedded metadata is available via environment variables:
//! - `GIT_SHA`: Short commit hash (e.g., "a1b2c3d")
//! - `GIT_BRANCH`: Current branch name (e.g., "main")
//! - `GIT_DIRTY`: "true" if working tree has uncommitted changes
//! - `BUILD_PROFILE`: "debug" or "release"
//! - `BUILD_TIMESTAMP`: ISO 8601 build time

use std::process::Command;

fn main() {
    // Windows default stack size is 1 MB which causes stack overflows in deeply
    // nested async code paths (access-point, ACP bridge, etc.). Increase to 8 MB
    // to match the typical Linux default.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-arg=/STACK:8388608");
    }

    // Re-run when HEAD moves (branch switch or new commit).
    emit_git_rerun();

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
