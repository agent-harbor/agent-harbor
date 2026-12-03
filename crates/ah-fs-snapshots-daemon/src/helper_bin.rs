// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of the helper binaries the snapshots daemon spawns:
//! `agentharborfs-fuse-host` (an `agentharborfs-fuse` mount) and
//! `agentharborfs-daemon` (an `agentharborfs-interpose` session).
//!
//! Both are resolved the same way, deterministically and **never through the
//! ambient `PATH`** (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "How the
//! daemon resolves its helper binaries"). A packaged/fleet daemon runs with a
//! `PATH` that carries zfs, btrfs and coreutils but no directory holding a
//! helper, so a bare-name spawn could only ever `ENOENT`, and the supervisor's
//! restart-with-backoff loop turned that into a blind readiness timeout
//! (issues `2026-11-17-ah-branch-create-agentharborfs-fuse-on-linux-...` and
//! `2026-12-01-the-fleet-snapshot-daemon-cannot-start-an-interpose-branch-...`).

use std::io;
use std::path::{Path, PathBuf};

/// A helper binary the daemon spawns, and how an operator overrides it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HelperBinary {
    /// The executable's file name, as installed beside the daemon.
    pub(crate) name: &'static str,
    /// The environment variable that names an explicit path to it.
    pub(crate) env_var: &'static str,
    /// How to build it in a source/dev tree, quoted in the "not found" error.
    pub(crate) build_hint: &'static str,
}

/// The FUSE host an `agentharborfs-fuse` mount runs.
pub(crate) const FUSE_HOST: HelperBinary = HelperBinary {
    name: "agentharborfs-fuse-host",
    env_var: "AGENTHARBORFS_FUSE_HOST_BIN",
    build_hint: "cargo build -p agentharborfs-fuse-host --features fuse",
};

/// The per-session daemon an `agentharborfs-interpose` session runs.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(crate) const INTERPOSE_DAEMON: HelperBinary = HelperBinary {
    name: "agentharborfs-daemon",
    env_var: "AGENTHARBORFS_INTERPOSE_DAEMON_BIN",
    build_hint: "cargo build -p agentharborfs-daemon",
};

impl HelperBinary {
    /// Resolve the helper for the running daemon (see [`Self::locate_from`]).
    pub(crate) fn locate(&self) -> Result<PathBuf, String> {
        self.locate_from(daemon_exe_dir().as_deref())
    }

    /// Resolve the helper as if the daemon ran from `exe_dir`.
    ///
    /// Order, first existing executable wins:
    ///   1. The override variable ([`Self::env_var`]). When it is set but does
    ///      not name an executable file this is an error naming it, rather
    ///      than a silent fall-through, so the mistake is reported.
    ///   2. The candidates of [`Self::candidates`].
    ///
    /// The error names the helper, its override variable and every searched
    /// candidate, so the caller can surface the real cause at once.
    pub(crate) fn locate_from(&self, exe_dir: Option<&Path>) -> Result<PathBuf, String> {
        if let Some(value) = std::env::var_os(self.env_var) {
            let explicit = PathBuf::from(value);
            if is_executable_file(&explicit) {
                return Ok(explicit);
            }
            return Err(format!(
                "{} does not name an executable file: {}",
                self.env_var,
                explicit.display()
            ));
        }

        let candidates = self.candidates(exe_dir);
        if let Some(found) = candidates.iter().find(|c| is_executable_file(c)) {
            return Ok(found.clone());
        }

        Err(format!(
            "{name} not found. Set {env_var} to its path, or install it beside the \
             daemon ({dir}) or under a sibling libexec/. Searched: {candidates:?}. \
             For a source/dev tree build it with: {hint}.",
            name = self.name,
            env_var = self.env_var,
            dir = exe_dir
                .map(|d| d.display().to_string())
                .unwrap_or_else(|| "<current_exe unavailable>".to_string()),
            hint = self.build_hint,
        ))
    }

    /// The pure path search, without the override variable or any filesystem
    /// access, so its order can be unit-tested. `exe_dir` is the directory of
    /// the running daemon (`None` when `current_exe()` is unavailable, which
    /// yields no candidates: never a bare `PATH` name).
    ///
    ///   1. Beside the daemon. On Linux `current_exe()` resolves
    ///      `/proc/self/exe` to the *real* binary, so this is the daemon's own
    ///      build/install directory even when it was reached through a
    ///      `symlinkJoin` bundle. A dev build puts the daemon and its helpers
    ///      side by side in one cargo profile directory, and the packaged
    ///      daemon ships its helpers beside itself.
    ///   2. A sibling `../libexec/<name>` and `../libexec/agent-harbor/<name>`:
    ///      the documented install layout (the activation-store upgrade tests
    ///      stage the FUSE host at `libexec/`; the remote-session daemon ships
    ///      under `libexec/agent-harbor/`).
    ///   3. When the daemon is a cargo test binary (`exe_dir` is `deps/`), the
    ///      profile directory one level up, where cargo drops the stable copy
    ///      of a sibling binary.
    pub(crate) fn candidates(&self, exe_dir: Option<&Path>) -> Vec<PathBuf> {
        let mut candidates = Vec::new();
        let Some(dir) = exe_dir else {
            return candidates;
        };
        candidates.push(dir.join(self.name));
        if let Some(prefix) = dir.parent() {
            candidates.push(prefix.join("libexec").join(self.name));
            candidates.push(prefix.join("libexec").join("agent-harbor").join(self.name));
        }
        if dir.file_name().is_some_and(|name| name == "deps") {
            if let Some(profile_dir) = dir.parent() {
                candidates.push(profile_dir.join(self.name));
            }
        }
        candidates
    }
}

/// Whether a failed spawn of a resolved helper is terminal: the executable
/// (or its interpreter) is missing, or may not be executed. Retrying such a
/// spawn with backoff cannot succeed and only hides the cause behind the
/// readiness timeout, so the supervisor reports it as the session's failure.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(crate) fn is_terminal_spawn_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
    )
}

/// The directory of the running daemon's real binary.
fn daemon_exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf))
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const TEST_HELPER: HelperBinary = HelperBinary {
        name: "agentharborfs-test-helper",
        env_var: "AGENTHARBORFS_TEST_HELPER_BIN_UNIT",
        build_hint: "cargo build -p agentharborfs-test-helper",
    };

    fn make_executable(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn locate_from_prefers_beside_the_daemon_over_libexec() {
        let prefix = tempfile::tempdir().unwrap();
        let bin = prefix.path().join("bin");
        make_executable(&bin.join(TEST_HELPER.name));
        make_executable(&prefix.path().join("libexec").join(TEST_HELPER.name));
        assert_eq!(
            TEST_HELPER.locate_from(Some(&bin)).unwrap(),
            bin.join(TEST_HELPER.name)
        );
    }

    #[test]
    fn locate_from_falls_back_to_libexec() {
        let prefix = tempfile::tempdir().unwrap();
        let bin = prefix.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let libexec = prefix.path().join("libexec/agent-harbor").join(TEST_HELPER.name);
        make_executable(&libexec);
        assert_eq!(TEST_HELPER.locate_from(Some(&bin)).unwrap(), libexec);
    }

    #[test]
    fn locate_from_skips_a_candidate_that_is_not_executable() {
        let prefix = tempfile::tempdir().unwrap();
        let bin = prefix.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(TEST_HELPER.name), "not executable").unwrap();
        let error = TEST_HELPER.locate_from(Some(&bin)).unwrap_err();
        assert!(
            error.contains("agentharborfs-test-helper not found"),
            "{error}"
        );
        assert!(error.contains(TEST_HELPER.env_var), "{error}");
        assert!(error.contains(TEST_HELPER.build_hint), "{error}");
    }

    #[test]
    fn is_terminal_spawn_error_covers_missing_and_forbidden_executables() {
        assert!(is_terminal_spawn_error(&io::Error::from(
            io::ErrorKind::NotFound
        )));
        assert!(is_terminal_spawn_error(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(!is_terminal_spawn_error(&io::Error::from(
            io::ErrorKind::WouldBlock
        )));
    }
}
