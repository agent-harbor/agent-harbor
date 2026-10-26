// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Checks the tests of this transport share.
//!
//! A test that drives the relay runs a **binary from the build directory**,
//! not the code it was compiled against: `cargo nextest run -p ah-cli` builds
//! the `ah-cli` test harness, never the separate `ah-command-relay` package.
//! A stale binary makes such a test prove nothing — and silently: it passes,
//! including against a mutation of the relay's source. (Measured: the
//! `relay::release` → `_exit(1)` mutation passed
//! `just test-rust-package-focused ah-cli --test live_anti_halting_record`
//! and failed the moment the binary was rebuilt.)
//!
//! [`stale_against`] is the guard: a helper binary older than the newest
//! source of the crate that builds it is reported, so the test fails with the
//! command to run rather than passing vacuously.

use std::path::Path;
use std::time::SystemTime;

/// Why `binary` cannot be trusted to match `source_dir`, if it cannot: it is
/// missing, unreadable, or older than the newest `.rs` file under it.
///
/// `build` is the command that refreshes it, quoted in the message.
#[must_use]
pub fn stale_against(binary: &Path, source_dir: &Path, build: &str) -> Option<String> {
    let built = match binary.metadata().and_then(|meta| meta.modified()) {
        Ok(built) => built,
        Err(error) => {
            return Some(format!(
                "{} cannot be read ({error}); build it with `{build}`",
                binary.display()
            ));
        }
    };
    let (newest, newest_path) = newest_source(source_dir)?;
    (newest > built).then(|| {
        format!(
            "{} was built before {} changed, so a test running it would exercise the previous \
             build (and pass against a mutation of the current source); rebuild it with \
             `{build}`",
            binary.display(),
            newest_path.display()
        )
    })
}

/// The newest `.rs` file under `dir`, and when it changed.
fn newest_source(dir: &Path) -> Option<(SystemTime, std::path::PathBuf)> {
    let mut newest: Option<(SystemTime, std::path::PathBuf)> = None;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let Ok(changed) = entry.metadata().and_then(|meta| meta.modified()) else {
                continue;
            };
            if newest.as_ref().is_none_or(|(when, _)| changed > *when) {
                newest = Some((changed, path));
            }
        }
    }
    newest
}

/// Panic unless `binary` is at least as new as every source under
/// `source_dir` ([`stale_against`]).
pub fn require_fresh(binary: &Path, source_dir: &Path, build: &str) {
    if let Some(reason) = stale_against(binary, source_dir, build) {
        panic!("{reason}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A binary older than the sources it was built from is reported; a
    /// newer one is not; a missing one is.
    #[test]
    fn a_stale_helper_binary_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sources = dir.path().join("src");
        std::fs::create_dir_all(sources.join("nested")).expect("create src");
        std::fs::write(sources.join("nested/lib.rs"), b"// source").expect("write source");
        let binary = dir.path().join("helper");

        assert!(
            stale_against(&binary, &sources, "cargo build")
                .is_some_and(|reason| reason.contains("cannot be read")),
            "a missing binary is reported"
        );

        // Built now, after the source: fresh.
        let mut file = std::fs::File::create(&binary).expect("create the binary");
        file.write_all(b"binary").expect("write");
        drop(file);
        assert_eq!(stale_against(&binary, &sources, "cargo build"), None);

        // The source changes afterwards: stale.
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(sources.join("nested/lib.rs"))
            .expect("reopen the source")
            .set_modified(later)
            .expect("touch the source");
        let reason = stale_against(&binary, &sources, "cargo build -p x")
            .expect("a source newer than the binary is stale");
        assert!(
            reason.contains("lib.rs") && reason.contains("cargo build -p x"),
            "{reason}"
        );

        // A source tree with nothing to compare against is not a staleness
        // claim.
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).expect("create");
        assert_eq!(stale_against(&binary, &empty, "cargo build"), None);
    }
}
