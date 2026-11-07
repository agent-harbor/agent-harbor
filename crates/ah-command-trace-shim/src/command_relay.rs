// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `auto_background` takeover's spawn-time interposition
//! (`specs/Agent-Anti-Halting.md` § "Interactive Process Background
//! Management" → "Implementation"; Agent Notification Channel M11 phase 2b).
//!
//! In a session that can take hung commands over, the recorder sets
//! [`TAKEOVER_SOCKET_ENV`] and [`RELAY_PATH_ENV`] in the agent's environment.
//! The exec and spawn hooks then rewrite the spawn of every **command** the
//! agent starts — the live monitor's selection, applied here at spawn time
//! ([`interposes_on`]) — into the relay:
//!
//! ```text
//! /bin/bash -c 'npm init'   ⟶   <relay> --exec /bin/bash -- /bin/bash -c 'npm init'
//! ```
//!
//! with the environment, the file actions and the spawn attributes unchanged
//! (they now apply to the relay, which hands them on to the command). The
//! relay removes both variables before it runs the command, so nothing the
//! command starts is rewritten again. A spawn whose program cannot be
//! resolved to an executable file is left alone, so its error is the one the
//! caller would have had. Fail-open: anything unexpected leaves the spawn as
//! it was.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::os::unix::ffi::OsStrExt as _;

use ah_command_trace_proto::command_relay::{
    RELAY_PATH_ENV, TAKEOVER_SOCKET_ENV, interposes_on, quiet_relay_env, relay_argv,
};

use crate::passthrough::{RewriteBuffers, collect_args, collect_env};

/// The interposition the environment asks for, if any.
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// The relay binary.
    relay: CString,
}

impl RelayConfig {
    /// The configuration from this process's environment: both
    /// [`TAKEOVER_SOCKET_ENV`] and [`RELAY_PATH_ENV`] set (non-empty), the
    /// relay an absolute path. `None` otherwise — no interposition.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let socket = crate::fork_window::var_os(TAKEOVER_SOCKET_ENV)?;
        let relay = crate::fork_window::var_os(RELAY_PATH_ENV)?;
        if socket.is_empty() || !relay.as_bytes().starts_with(b"/") {
            return None;
        }
        Some(Self {
            relay: CString::new(relay.as_bytes()).ok()?,
        })
    }

    /// The relay's path (the program the rewritten spawn executes).
    #[must_use]
    pub fn relay(&self) -> &CStr {
        &self.relay
    }

    /// Rewrite the spawn of `target` with `argv`/`envp` into the relay, when
    /// it is a command ([`interposes_on`]). `search`: `target` is resolved
    /// through `PATH` as `execvp`/`posix_spawnp` would (the caller's `PATH`);
    /// `spawner`: the process that will be the new process's parent (the
    /// caller for a spawn, the caller's parent for an exec after `fork`).
    ///
    /// # Safety
    ///
    /// `target`, `argv` and `envp` must satisfy the validity requirements of
    /// the exec/spawn call they come from (`envp` may be null: the process
    /// environment); the returned buffers must be used immediately.
    pub unsafe fn rewrite(
        &self,
        target: *const c_char,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
        search: bool,
        spawner: u32,
    ) -> Option<RewriteBuffers> {
        if target.is_null() || argv.is_null() {
            return None;
        }
        let target = CStr::from_ptr(target).to_bytes().to_vec();
        let args = collect_args(argv);
        let env = collect_env(envp);
        let program = resolve_program(&target, search)?;
        if !interposes_on(&program, &args, &env, spawner) {
            return None;
        }
        let words = relay_argv(self.relay.as_bytes(), &program, &args);
        let argv_storage: Vec<CString> =
            words.into_iter().map(CString::new).collect::<Result<_, _>>().ok()?;
        // The relay's standard error is the command's, and the shim is loaded
        // in the relay too: its diagnostics must not land in the command's
        // output. The agent's own setting is saved for the relay to restore.
        let env_storage: Vec<CString> = quiet_relay_env(&env)
            .into_iter()
            .map(CString::new)
            .collect::<Result<_, _>>()
            .ok()?;
        Some(RewriteBuffers::new(argv_storage, env_storage))
    }
}

/// The program a spawn of `target` executes: `target` itself when it holds a
/// `/` (or no search was asked for), else the first executable regular file
/// of that name in the caller's `PATH` (`_PATH_DEFPATH` when unset), as
/// `execvp` searches. `None` when it does not name an executable regular file
/// — the spawn is then left to fail (or succeed) as it would have.
fn resolve_program(target: &[u8], search: bool) -> Option<Vec<u8>> {
    if target.is_empty() {
        return None;
    }
    let candidates: Vec<Vec<u8>> = if !search || target.contains(&b'/') {
        vec![target.to_vec()]
    } else {
        let path = crate::fork_window::var_os("PATH")
            .map(|path| path.as_bytes().to_vec())
            .unwrap_or_else(|| b"/usr/bin:/bin".to_vec());
        path.split(|byte| *byte == b':')
            .map(|dir| {
                // An empty PATH entry is the working directory.
                let dir: &[u8] = if dir.is_empty() { b"." } else { dir };
                let mut candidate = dir.to_vec();
                candidate.push(b'/');
                candidate.extend_from_slice(target);
                candidate
            })
            .collect()
    };
    candidates.into_iter().find(|candidate| is_executable_file(candidate))
}

/// Whether `path` names an executable regular file.
fn is_executable_file(path: &[u8]) -> bool {
    let Ok(path) = CString::new(path) else {
        return false;
    };
    // SAFETY: stat/access on a NUL-terminated path.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        libc::stat(path.as_ptr(), &mut stat) == 0
            && stat.st_mode & libc::S_IFMT == libc::S_IFREG
            && libc::access(path.as_ptr(), libc::X_OK) == 0
    }
}

/// The pid of the process that will be the new process's parent: this one
/// for a spawn, this one's parent for an exec in a forked child.
#[must_use]
pub fn spawner(exec_in_child: bool) -> u32 {
    // SAFETY: getpid/getppid have no preconditions.
    unsafe {
        if exec_in_child {
            libc::getppid() as u32
        } else {
            libc::getpid() as u32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bare name is found on `PATH` as `execvp` finds it; a path is taken as
    /// it is; anything that is not an executable regular file is not.
    #[test]
    fn programs_are_resolved_like_execvp() {
        assert_eq!(
            resolve_program(b"/bin/sh", false),
            Some(b"/bin/sh".to_vec())
        );
        assert_eq!(resolve_program(b"/bin/sh", true), Some(b"/bin/sh".to_vec()));
        let found = resolve_program(b"sh", true).expect("sh on PATH");
        assert!(
            found.ends_with(b"/sh"),
            "{}",
            String::from_utf8_lossy(&found)
        );
        assert_eq!(
            resolve_program(b"sh", false),
            None,
            "no search: a bare name is relative"
        );
        assert_eq!(resolve_program(b"/nonexistent/bash", false), None);
        assert_eq!(resolve_program(b"/tmp", false), None, "a directory");
        assert_eq!(resolve_program(b"", true), None);
    }
}
