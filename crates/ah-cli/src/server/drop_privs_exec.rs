// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC21 E1+E2: `ah server drop-privs-exec` — internal helper that
//! drops to a non-privileged Unix user before `exec`'ing a target
//! binary.
//!
//! The in-VM enrollment daemon runs as `ah-enroll` (UID 602 per
//! `specs/Cloud-VM-Base-Images.md §3`); when it spawns the
//! agent CLI (codex, claude, …) for an `ExecuteAgent` pull-RPC, the
//! child must NOT inherit `ah-enroll`'s identity:
//!
//! * `ah-enroll`'s `HOME` is `/var/empty` — codex's local SQLite init
//!   at `$HOME/.codex/state_5.sqlite` fails `EACCES` and the process
//!   crashes before completing a single tool call.
//! * `ah-enroll` is not a member of any workspace group, so it can
//!   not enter `/Users/admin/agent-harbor` (mode `0750`) or any other
//!   admin-owned workspace tree.
//!
//! This subcommand fixes both: it looks up the target user via the
//! passwd database (`nix::unistd::User::from_name`), calls
//! `setgroups → setgid → setuid` in that order (the standard
//! privilege-drop sequence), sets `HOME` / `USER` / `LOGNAME` /
//! `SHELL` from the passwd entry, and then `execve`'s the target.
//!
//! ## Why a subcommand instead of an in-process `pre_exec`?
//!
//! The in-VM recorder uses [`portable_pty`] to allocate the PTY pair
//! and spawn the child, which already installs its own `pre_exec`
//! hook (session leader + controlling-TTY setup); Rust's
//! `Command::pre_exec` overwrites rather than chains, so we cannot
//! add our own without forking portable-pty. The cleanest fix is a
//! tiny wrapper binary the recorder invokes as the "command", which
//! does the drop and `exec`'s the real binary. The child inherits the
//! PTY slave fds through this short-lived process; the `exec` keeps
//! the same PID and the same controlling TTY.
//!
//! Env vars carrying recorder context (e.g. `LD_PRELOAD`,
//! `DYLD_INSERT_LIBRARIES`, `AH_CMDTRACE_SOCKET`, `OPENAI_API_BASE`)
//! flow through `execve` verbatim — unlike `sudo`, which strips
//! many of them per `secure_path` / SIP.

use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;

#[derive(Debug, Clone, Args)]
pub struct DropPrivsExecArgs {
    /// Target user name (e.g. `agent`). The user's UID, primary GID,
    /// supplementary groups, HOME, and SHELL are read from the passwd
    /// database via libc's `getpwnam_r`.
    #[arg(long = "user", short = 'u')]
    pub user: String,

    /// Override the target HOME directory. When omitted, the passwd
    /// entry's `pw_dir` is used.
    #[arg(long = "home")]
    pub home: Option<PathBuf>,

    /// Change the process's working directory before `exec`. When
    /// omitted, the wrapper retains the daemon's CWD — the spawned
    /// binary may still `chdir` via its own argv.
    #[arg(long = "cwd")]
    pub cwd: Option<PathBuf>,

    /// The binary path and its arguments. Use `--` on the command
    /// line to separate this trailing argv from `drop-privs-exec`'s
    /// own flags. The first element is the binary; subsequent
    /// elements are its argv.
    #[arg(trailing_var_arg = true, required = true)]
    pub command: Vec<String>,
}

impl DropPrivsExecArgs {
    pub async fn run(self) -> Result<()> {
        self.run_sync()
    }

    /// Synchronous implementation so the subcommand can also be
    /// invoked from non-async contexts and so the `execve` returns
    /// `Result<!>` without tokio runtime ownership concerns.
    pub fn run_sync(self) -> Result<()> {
        use nix::unistd::{Gid, Uid, User, setgid, setuid};

        if self.command.is_empty() {
            bail!("drop-privs-exec: command is empty");
        }

        // M13: this wrapper IS the privilege boundary, so it asks the question
        // itself rather than trusting its caller to have asked. A "drop" to
        // root is not a drop, and `agent-session-user` — the value that decides
        // the target — is settable by a repository-scoped `.agents/config.toml`.
        if let Some(principal) = ah_core::session_identity::privileged_principal(&self.user) {
            bail!(
                "drop-privs-exec: refusing to run as '{}': that is {}. See \
                 specs/Configuration.md 'Agent session identity'.",
                self.user,
                principal.explanation()
            );
        }

        let user = User::from_name(self.user.as_str())
            .with_context(|| format!("look up user '{}' in passwd db", self.user))?
            .ok_or_else(|| anyhow::anyhow!("user '{}' not found in passwd database", self.user))?;

        // …and the same question of the passwd database, because on Unix the
        // privilege is in the uid rather than in the string: an account spelled
        // anything at all with uid 0 is the superuser.
        if user.uid.is_root() {
            bail!(
                "drop-privs-exec: refusing to run as '{}': it is uid 0, so this would not be a \
                 privilege drop at all. See specs/Configuration.md 'Agent session \
                 identity'.",
                self.user
            );
        }

        // Resolve HOME (override > passwd entry).
        let home_path = self.home.clone().unwrap_or_else(|| user.dir.clone());
        let shell_path = user.shell.clone();

        // chdir BEFORE the drop so the new CWD is valid for the
        // target uid (since the daemon's CWD may not be readable by
        // `agent`).
        if let Some(cwd) = self.cwd.as_ref() {
            std::env::set_current_dir(cwd).with_context(|| {
                format!(
                    "drop-privs-exec: chdir to {} failed (caller responsible for ensuring \
                     this path is readable by '{}')",
                    cwd.display(),
                    self.user
                )
            })?;
        }

        // Resolve supplementary groups via `getgrouplist` so the
        // target user inherits every group it is listed in (the
        // workspace's read-write group, the MITM CA group, etc.).
        let supplementary = supplementary_group_ids(&self.user, user.gid.as_raw())?;

        // setgroups MUST run before setgid + setuid: once we drop the
        // saved-uid we lose CAP_SETGID and the call would fail. We
        // call libc::setgroups directly since `nix::unistd::setgroups`
        // is gated off on apple_targets due to signature differences
        // (the underlying libc symbol works identically on both).
        let raw_groups: Vec<libc::gid_t> =
            supplementary.iter().map(|g| g.as_raw() as libc::gid_t).collect();
        let rc = unsafe { libc::setgroups(raw_groups.len() as _, raw_groups.as_ptr()) };
        if rc < 0 {
            return Err(anyhow::anyhow!(
                "setgroups failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        setgid(Gid::from_raw(user.gid.as_raw())).context("setgid failed")?;
        setuid(Uid::from_raw(user.uid.as_raw())).context("setuid failed")?;

        // Reset the env vars that carry the previous user's identity.
        // The recorder-provided env (LD_PRELOAD, OPENAI_API_BASE, …)
        // stays intact because we set, not clear.
        apply_target_identity_env(&self.user, &home_path, &shell_path);

        // execve the target. We use `nix::unistd::execvp` so PATH
        // resolution applies — the recorder passes `/usr/local/bin/codex`
        // or just `codex` depending on the host probe. On success,
        // `execvp` does not return; on failure it surfaces an errno.
        let prog = CString::new(self.command[0].as_str())
            .with_context(|| format!("CString for program '{}'", self.command[0]))?;
        let argv: Vec<CString> = self
            .command
            .iter()
            .map(|a| CString::new(a.as_str()))
            .collect::<Result<Vec<_>, _>>()
            .context("CString for argv")?;

        // execvp consults PATH. The full env (modified above) is
        // inherited via the process env, so we don't need execvpe.
        // We use the lower-level `nix::unistd::execvp` so the type
        // signature is `Result<Infallible>` — on success the process
        // is replaced; we never return.
        let err = nix::unistd::execvp(&prog, &argv).err();
        bail!(
            "execvp of '{}' failed: {:?}",
            self.command[0],
            err.map(|e| e.to_string()).unwrap_or_else(|| "(no error)".to_string())
        );
    }
}

fn apply_target_identity_env(user: &str, home_path: &Path, shell_path: &Path) {
    // Safety: setting env vars from a single-threaded context is safe; this
    // binary is invoked as a fresh process every time and has not spawned any
    // threads. Tests that call this helper directly serialize env mutation.
    unsafe {
        std::env::set_var("HOME", home_path);
        std::env::set_var("USER", user);
        std::env::set_var("LOGNAME", user);
        if !shell_path.as_os_str().is_empty() {
            std::env::set_var("SHELL", shell_path);
        }

        // `sudo -E` intentionally preserves recorder and credential variables
        // for the ah-enroll -> root -> agent bridge. It also preserves the
        // enrollment daemon's XDG directories unless we replace them here; if
        // they remain under `/var/lib/ah/enrollment-daemon`, the dropped
        // `agent` process hits EACCES while creating ACP/Cargo/session state.
        std::env::set_var("XDG_CONFIG_HOME", home_path.join(".config"));
        std::env::set_var("XDG_CACHE_HOME", home_path.join(".cache"));
        std::env::set_var("XDG_DATA_HOME", home_path.join(".local").join("share"));
        std::env::set_var("XDG_STATE_HOME", home_path.join(".local").join("state"));
    }
}

/// Look up the supplementary group ids the named user is a member of.
///
/// Uses libc's `getgrouplist`, which scans /etc/group + nsswitch. The
/// passed-in `primary_gid` is always included in the result, so
/// `setgroups` can use the slice directly.
fn supplementary_group_ids(user: &str, primary_gid: u32) -> Result<Vec<nix::unistd::Gid>> {
    let user_cstr = CString::new(<&str as AsRef<OsStr>>::as_ref(&user).as_bytes())
        .context("CString for user name")?;
    // getgrouplist takes a max-len pointer; pre-size to a generous
    // limit. NGROUPS_MAX is 16 on macOS, 65536 on Linux; 64 covers
    // every realistic in-VM workload.
    //
    // Platform note: macOS's libc declares both `basegid` and the
    // groups-out pointer as `c_int` (signed) — Linux uses `gid_t`
    // (unsigned). We cast through `c_int` on macOS so the same call
    // shape compiles on both. Conversion back into `Gid` is by-raw
    // truncation, which is safe (gid_t fits trivially in both).
    let mut ngroups: libc::c_int = 64;
    #[cfg(target_os = "macos")]
    type GroupSlot = libc::c_int;
    #[cfg(not(target_os = "macos"))]
    type GroupSlot = libc::gid_t;
    let mut groups: Vec<GroupSlot> = vec![0; ngroups as usize];
    let rc = unsafe {
        libc::getgrouplist(
            user_cstr.as_ptr(),
            primary_gid as GroupSlot,
            groups.as_mut_ptr(),
            &mut ngroups,
        )
    };
    if rc < 0 {
        // Buffer was too small; ngroups now holds the required size.
        groups.resize(ngroups as usize, 0);
        let rc2 = unsafe {
            libc::getgrouplist(
                user_cstr.as_ptr(),
                primary_gid as GroupSlot,
                groups.as_mut_ptr(),
                &mut ngroups,
            )
        };
        if rc2 < 0 {
            bail!(
                "getgrouplist('{}') failed even after resizing to {} slots",
                user,
                ngroups
            );
        }
    }
    groups.truncate(ngroups as usize);
    Ok(groups
        .into_iter()
        .map(|g| nix::unistd::Gid::from_raw(g as libc::gid_t))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(key);
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match self.previous.as_ref() {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    /// `supplementary_group_ids` must include the primary GID. The
    /// test runs against the current user so we don't depend on a
    /// specific passwd entry being present.
    #[test]
    #[serial_test::parallel(env)]
    fn supplementary_group_ids_includes_primary_gid() {
        // Probe the current user's name + primary gid.
        let user = std::env::var("USER").unwrap_or_else(|_| "nobody".into());
        let primary = nix::unistd::getgid().as_raw();
        let groups = match supplementary_group_ids(&user, primary) {
            Ok(g) => g,
            Err(_) => return, // skip if passwd lookup fails (CI / sandbox)
        };
        assert!(
            groups.iter().any(|g| g.as_raw() == primary),
            "primary gid {primary} must be included in getgrouplist; got {groups:?}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn target_identity_env_resets_xdg_dirs_to_target_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _home = EnvGuard::set("HOME", "/var/lib/ah/enrollment-daemon");
        let _user = EnvGuard::set("USER", "ah-enroll");
        let _logname = EnvGuard::set("LOGNAME", "ah-enroll");
        let _shell = EnvGuard::set("SHELL", "/sbin/nologin");
        let _xdg_config = EnvGuard::set("XDG_CONFIG_HOME", "/var/lib/ah/enrollment-daemon/.config");
        let _xdg_cache = EnvGuard::set("XDG_CACHE_HOME", "/var/lib/ah/enrollment-daemon/.cache");
        let _xdg_data = EnvGuard::set(
            "XDG_DATA_HOME",
            "/var/lib/ah/enrollment-daemon/.local/share",
        );
        let _xdg_state = EnvGuard::set(
            "XDG_STATE_HOME",
            "/var/lib/ah/enrollment-daemon/.local/state",
        );

        apply_target_identity_env("agent", Path::new("/home/agent"), Path::new("/bin/bash"));

        assert_eq!(std::env::var("HOME").as_deref(), Ok("/home/agent"));
        assert_eq!(std::env::var("USER").as_deref(), Ok("agent"));
        assert_eq!(std::env::var("LOGNAME").as_deref(), Ok("agent"));
        assert_eq!(std::env::var("SHELL").as_deref(), Ok("/bin/bash"));
        assert_eq!(
            std::env::var("XDG_CONFIG_HOME").as_deref(),
            Ok("/home/agent/.config")
        );
        assert_eq!(
            std::env::var("XDG_CACHE_HOME").as_deref(),
            Ok("/home/agent/.cache")
        );
        assert_eq!(
            std::env::var("XDG_DATA_HOME").as_deref(),
            Ok("/home/agent/.local/share")
        );
        assert_eq!(
            std::env::var("XDG_STATE_HOME").as_deref(),
            Ok("/home/agent/.local/state")
        );
    }
}
