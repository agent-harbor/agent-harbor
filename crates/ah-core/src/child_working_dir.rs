// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launching a child process into a working directory — *both* halves of it.
//!
//! `Command::current_dir(X)` changes only the OS-level cwd (`chdir` on unix, the
//! `lpCurrentDirectory` argument to `CreateProcessW` on Windows). It does **not**
//! touch `PWD`, which the child inherits from this process and which therefore
//! still names whatever directory *we* were started from.
//!
//! For a native tool that resolves relative paths through `getcwd()` that
//! divergence is invisible. For anything that reads `$PWD` it is a silent
//! redirect to the wrong directory:
//!
//! * **Node/Bun-based coding agents** frequently prefer `$PWD` over
//!   `process.cwd()` because it preserves symlinked paths. `opencode run` is the
//!   measured case: it bootstraps an instance for `process.cwd()` **and a second
//!   one for `$PWD`**, then runs the turn in the latter. A test harness that set
//!   only `current_dir` drove real opencode against the developer's own
//!   agent-harbor checkout — initialising VCS on the `dev` branch and starting a
//!   whole-worktree snapshot — instead of against its isolated temp workspace
//!   (see `bc9492dc3`).
//! * **The AgentHarborFS interpose shim** seeds its logical cwd from `PWD` on both
//!   platforms (`agentharborfs_interpose_shim::unix::DirfdMapping::new` for `AT_FDCWD`,
//!   and `windows::process_hooks::logical_current_directory_from_pwd`), so a
//!   stale `PWD` mis-bases every relative path the shim rewrites.
//!
//! POSIX is explicit that the two must agree: `PWD` names "an absolute pathname
//! of the current working directory" and a shell that changes directory is
//! required to update it
//! (<https://pubs.opengroup.org/onlinepubs/9699919799/basedefs/V1_chap08.html>).
//! Setting the cwd without setting `PWD` leaves the child in a state the standard
//! does not describe, and the child is free to believe either one.
//!
//! # What does NOT need this
//!
//! A **POSIX shell repairs the divergence itself**. `bash`, `dash` and `zsh` all
//! validate the inherited `PWD` during initialization — they `stat` it and
//! compare it with `.`, and reset `PWD` from `getcwd()` when the two disagree —
//! and then export the corrected value to everything they run. So a bare
//! `current_dir` on `sh -c …` is self-healing, and converting those sites adds
//! noise without removing a defect. What is *not* self-healing is a program that
//! simply reads `process.env.PWD`, which is every Node/Bun agent CLI, and the
//! interpose shim.
//!
//! This module is the single spelling of "put the child in `working_dir`". Use it
//! instead of a bare `current_dir` whenever the child could plausibly consult
//! `$PWD` — every Node/Bun agent, every process launched under the interpose
//! shim. It is never *wrong* for a child that ignores `PWD`; the reason not to
//! convert those blindly is noise, not risk.
//!
//! Callers that build an environment as a `Vec<(String, String)>` rather than
//! configuring a [`std::process::Command`] directly (the sandbox launchers) use
//! [`set_child_pwd_env_var`], which enforces the same rule on that shape.

use std::path::Path;

/// The environment variable naming a process's logical working directory.
pub const PWD_ENV: &str = "PWD";

/// Launch `cmd` into `working_dir` as the OS cwd **and** as `$PWD`.
///
/// See the module documentation for why both are required.
pub fn set_child_working_dir(cmd: &mut std::process::Command, working_dir: impl AsRef<Path>) {
    let working_dir = working_dir.as_ref();
    cmd.current_dir(working_dir);
    cmd.env(PWD_ENV, working_dir);
}

/// [`set_child_working_dir`] for [`tokio::process::Command`].
///
/// Tokio's `Command` is a distinct type rather than a `Deref` wrapper, so the two
/// spellings cannot be collapsed without forcing callers through `as_std_mut()`
/// at every site. Keeping a named counterpart is what makes the invariant
/// greppable — `set_child_working_dir` finds both.
pub fn set_tokio_child_working_dir(
    cmd: &mut tokio::process::Command,
    working_dir: impl AsRef<Path>,
) {
    let working_dir = working_dir.as_ref();
    cmd.current_dir(working_dir);
    cmd.env(PWD_ENV, working_dir);
}

/// Force `PWD` in an environment built as key/value pairs.
///
/// Replaces any inherited entry rather than appending a second one: the sandbox
/// launchers copy the parent environment into this vector first, so an append
/// would leave two `PWD` entries whose winner depends on how the consumer folds
/// the list.
pub fn set_child_pwd_env_var(env_vars: &mut Vec<(String, String)>, working_dir: impl AsRef<Path>) {
    let working_dir = working_dir.as_ref();
    env_vars.retain(|(key, _)| key != PWD_ENV);
    env_vars.push((
        PWD_ENV.to_string(),
        working_dir.to_string_lossy().into_owned(),
    ));
}

/// Read back the `PWD` a [`std::process::Command`] will hand its child.
///
/// `None` means the variable is not overridden at all (the child inherits ours);
/// `Some(None)` means it is explicitly removed. Both are divergences from the
/// cwd, which is why this deliberately does not flatten them into one.
///
/// Exposed because assertions on the *launch contract* are the only way to pin
/// this invariant without a live agent: the failure it prevents is a working
/// child that quietly operates on the wrong directory, so there is nothing to
/// observe short of the child's own side effects.
pub fn child_pwd_override(cmd: &std::process::Command) -> Option<Option<std::path::PathBuf>> {
    cmd.get_envs().find_map(|(key, value)| {
        (key == std::ffi::OsStr::new(PWD_ENV)).then(|| value.map(std::path::PathBuf::from))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A directory that is definitely not this process's cwd, so a command that
    /// merely inherits `PWD` cannot accidentally satisfy the assertions below.
    fn decoy_and_target() -> (PathBuf, tempfile::TempDir) {
        let target = tempfile::TempDir::new().expect("create target working dir");
        let decoy = std::env::current_dir().expect("read this process's cwd");
        assert_ne!(
            decoy,
            target.path(),
            "the fixture is meaningless unless the target differs from our own cwd"
        );
        (decoy, target)
    }

    /// The invariant, stated on the shape the production launchers use.
    ///
    /// Regression for `bc9492dc3`: a bare `cmd.current_dir(dir)` leaves `PWD`
    /// inherited, and `child_pwd_override` returns `None` for it — which is what
    /// this asserts against.
    #[test]
    #[serial_test::parallel(env)]
    fn set_child_working_dir_pins_both_cwd_and_pwd() {
        let (decoy, target) = decoy_and_target();

        let mut bare = std::process::Command::new("does-not-need-to-exist");
        bare.current_dir(target.path());
        assert_eq!(
            child_pwd_override(&bare),
            None,
            "a bare current_dir() must leave PWD inherited — if this ever stops \
             being true the regression below is no longer testing anything"
        );

        let mut cmd = std::process::Command::new("does-not-need-to-exist");
        set_child_working_dir(&mut cmd, target.path());

        assert_eq!(
            cmd.get_current_dir(),
            Some(target.path()),
            "the OS cwd must be the requested working dir"
        );
        assert_eq!(
            child_pwd_override(&cmd),
            Some(Some(target.path().to_path_buf())),
            "PWD must name the requested working dir, not the launcher's {}",
            decoy.display()
        );
    }

    /// Same contract for the tokio spelling, asserted through `as_std()` so the
    /// two implementations cannot drift apart unnoticed.
    #[test]
    #[serial_test::parallel(env)]
    fn set_tokio_child_working_dir_pins_both_cwd_and_pwd() {
        let (_decoy, target) = decoy_and_target();

        let mut cmd = tokio::process::Command::new("does-not-need-to-exist");
        set_tokio_child_working_dir(&mut cmd, target.path());

        assert_eq!(cmd.as_std().get_current_dir(), Some(target.path()));
        assert_eq!(
            child_pwd_override(cmd.as_std()),
            Some(Some(target.path().to_path_buf()))
        );
    }

    /// The env-vector shape must end with exactly ONE `PWD`, and it must be ours.
    ///
    /// Appending without removing is the subtle failure: the vector is seeded
    /// from the parent environment, so an append leaves the inherited value
    /// still present and lets the consumer's fold order decide the winner.
    #[test]
    #[serial_test::parallel(env)]
    fn set_child_pwd_env_var_replaces_the_inherited_entry() {
        let mut env_vars = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            (PWD_ENV.to_string(), "/outer/checkout".to_string()),
        ];

        set_child_pwd_env_var(&mut env_vars, Path::new("/inner/workspace"));

        let pwd_entries: Vec<&str> =
            env_vars.iter().filter(|(k, _)| k == PWD_ENV).map(|(_, v)| v.as_str()).collect();
        assert_eq!(
            pwd_entries,
            vec!["/inner/workspace"],
            "exactly one PWD must survive, naming the requested working dir"
        );
        assert!(
            env_vars.iter().any(|(k, v)| k == "PATH" && v == "/usr/bin"),
            "unrelated variables must be preserved"
        );
    }

    /// An explicitly removed `PWD` is a divergence too, and must not be reported
    /// as "no override" — the child would then see no `PWD` at all while its cwd
    /// is somewhere specific, which sends the interpose shim's `AT_FDCWD` seed to
    /// `/`.
    #[test]
    #[serial_test::parallel(env)]
    fn child_pwd_override_distinguishes_removal_from_inheritance() {
        let mut removed = std::process::Command::new("does-not-need-to-exist");
        removed.env_remove(PWD_ENV);
        assert_eq!(child_pwd_override(&removed), Some(None));

        let inherited = std::process::Command::new("does-not-need-to-exist");
        assert_eq!(child_pwd_override(&inherited), None);
    }
}
