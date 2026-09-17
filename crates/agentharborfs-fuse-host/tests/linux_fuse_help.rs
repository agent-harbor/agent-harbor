// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]

#[cfg(target_os = "linux")]
mod linux_tests {
    use std::process::Command;

    /// Verifies that the agentharborfs-fuse-host binary runs successfully with --help
    /// and exits without attempting a mount operation.
    #[test]
    fn fuse_host_binary_help_runs() {
        // The Justfile builds the binary before running tests on Linux.
        // Resolve through `ah-test-paths` so CARGO_TARGET_DIR is honored —
        // otherwise the lookup always misses and this test silently skips.
        let Some(bin_path) = ah_test_paths::find_executable("agentharborfs-fuse-host") else {
            eprintln!(
                "Skipping FUSE help test: agentharborfs-fuse-host not found under {}",
                ah_test_paths::target_dir().display()
            );
            return;
        };

        // Running with --help should not attempt a mount and must succeed
        let status = Command::new(&bin_path)
            .arg("--help")
            .status()
            .expect("able to execute agentharborfs-fuse-host");

        assert!(status.success(), "--help should succeed");
    }
}
