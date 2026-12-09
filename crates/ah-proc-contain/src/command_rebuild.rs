// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rebuilding a runnable [`Command`] from a borrowed one.
//!
//! [`ProcessContainer::spawn`](crate::ProcessContainer::spawn) takes
//! `&Command`, but spawning needs `&mut`, so every container has to
//! reconstruct the command. `std::process::Command` exposes accessors for the
//! program, arguments, environment *changes* and working directory
//! (<https://doc.rust-lang.org/std/process/struct.Command.html#method.get_program>),
//! and for nothing else. The following therefore cannot be carried over:
//!
//! - **stdio configuration** (`stdin`/`stdout`/`stderr`): the child inherits
//!   this process's descriptors.
//! - **`env_clear()`**: `get_envs()` reports the explicit additions and
//!   removals but not whether the inherited environment was cleared, so a
//!   cleared command is rebuilt as a non-cleared one.
//! - **`uid`/`gid`/`pre_exec` hooks** from `std::os::unix::process::CommandExt`.
//!
//! A container that needs any of those offers an inherent spawn taking an
//! owned `Command` (the Linux session container's `spawn_owned`, the macOS
//! container's `adopt`).

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::Command;

/// Rebuild `cmd` with its program, arguments, working directory and
/// environment changes; see the [module docs](self) for what is lost.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn rebuild_command(cmd: &Command) -> Command {
    let mut rebuilt = Command::new(cmd.get_program());
    rebuilt.args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        rebuilt.current_dir(dir);
    }
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => rebuilt.env(key, value),
            None => rebuilt.env_remove(key),
        };
    }
    rebuilt
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    /// Program, arguments, working directory and both kinds of environment
    /// change survive; the earlier Linux cgroup container dropped the
    /// arguments, which this guards against.
    #[test]
    fn a_rebuilt_command_keeps_program_args_cwd_and_env_changes() {
        let mut original = Command::new("/bin/echo");
        original
            .args(["a", "b c"])
            .current_dir("/tmp")
            .env("SET_ME", "1")
            .env_remove("DROP_ME");
        let rebuilt = rebuild_command(&original);
        assert_eq!(rebuilt.get_program(), OsStr::new("/bin/echo"));
        assert_eq!(
            rebuilt.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("a"), OsStr::new("b c")]
        );
        assert_eq!(
            rebuilt.get_current_dir(),
            Some(std::path::Path::new("/tmp"))
        );
        let envs: Vec<_> = rebuilt.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("SET_ME"), Some(OsStr::new("1")))));
        assert!(envs.contains(&(OsStr::new("DROP_ME"), None)));
    }
}
