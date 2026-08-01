// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detached child-process spawn primitive (Unix `setsid()` + null stdio).

use std::ffi::{OsStr, OsString};

use anyhow::{Context, Result};

/// Spawn the detached child and hand back its [`std::process::Child`].
///
/// The handle is returned rather than dropped so the caller can arm
/// [`ah_ipc::ReadinessWaiter::watch_child`] with it: on Windows that process
/// handle is the only way a child that dies before signalling readiness can be
/// observed as an event instead of as an elapsed timeout. Callers that do not
/// need it may drop it immediately — the child is already detached, so dropping
/// the handle neither kills nor waits for it.
#[cfg(unix)]
pub fn spawn_detached(
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
) -> Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let stderr = stderr_for_log_file(&args)?;
    let mut iter = args.into_iter();
    let program = iter
        .next()
        .context("spawn_detached requires at least the program path as the first arg")?;
    let mut cmd = Command::new(program);
    for arg in iter {
        cmd.arg(arg);
    }
    configure_detached_daemon_env(&mut cmd, env);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(stderr);

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    cmd.spawn().context("spawning detached daemon child")
}

/// See the Unix variant for why the [`std::process::Child`] is returned.
#[cfg(windows)]
pub fn spawn_detached(
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
) -> Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    // CreateProcessW flags. Mirror what the Unix path achieves with
    // `setsid()` + null stdio: detach the child from the parent's
    // console group so it survives the parent's exit, and give it its
    // own process group so Ctrl+C in the parent's console does not
    // reach it. Values are from Windows API documentation
    // (winbase.h); we hard-code them here to avoid pulling
    // `windows-sys` for two integer constants.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let stderr = stderr_for_log_file(&args)?;
    let mut iter = args.into_iter();
    let program = iter
        .next()
        .context("spawn_detached requires at least the program path as the first arg")?;
    let mut cmd = Command::new(program);
    for arg in iter {
        cmd.arg(arg);
    }
    configure_detached_daemon_env(&mut cmd, env);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);

    cmd.spawn().context("spawning detached daemon child")
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_detached(
    _args: Vec<OsString>,
    _env: Vec<(OsString, OsString)>,
) -> Result<std::process::Child> {
    anyhow::bail!("ah-daemon spawn_detached is not supported on this platform")
}

#[cfg(any(unix, windows))]
fn stderr_for_log_file(args: &[OsString]) -> Result<std::process::Stdio> {
    let Some(log_file) = args.windows(2).find_map(|window| {
        (window[0] == "--log-file").then(|| std::path::PathBuf::from(&window[1]))
    }) else {
        return Ok(std::process::Stdio::null());
    };
    if let Some(parent) = log_file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating daemon log parent {}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
        .with_context(|| format!("opening daemon stderr log {}", log_file.display()))?;
    Ok(std::process::Stdio::from(file))
}

#[cfg(any(unix, windows))]
fn configure_detached_daemon_env(cmd: &mut std::process::Command, env: Vec<(OsString, OsString)>) {
    cmd.env_clear();
    cmd.envs(sanitized_detached_daemon_env(std::env::vars_os(), env));
}

#[cfg(any(unix, windows))]
fn sanitized_detached_daemon_env<I, J>(inherited: I, explicit: J) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
    J: IntoIterator<Item = (OsString, OsString)>,
{
    inherited
        .into_iter()
        .chain(explicit)
        .filter(|(key, _)| !is_recorder_scoped_env_key(key))
        .collect()
}

#[cfg(any(unix, windows))]
fn is_recorder_scoped_env_key(key: &OsStr) -> bool {
    let key = key.to_string_lossy();
    key.starts_with("AH_CMDTRACE_")
        || matches!(
            key.as_ref(),
            "AH_RECORDER_IPC_SOCKET"
                | "LD_PRELOAD"
                | "DYLD_INSERT_LIBRARIES"
                | "STACKABLE_HOOKS_LOG"
                | "STACKABLE_HOOKS_FORK_PROBE_DIR"
        )
}

#[cfg(test)]
mod tests {
    use super::sanitized_detached_daemon_env;
    use std::collections::HashMap;
    use std::ffi::OsString;

    fn os_pair(key: &str, value: &str) -> (OsString, OsString) {
        (OsString::from(key), OsString::from(value))
    }

    #[test]
    fn detached_daemon_spawn_strips_recorder_trace_environment() {
        let env = sanitized_detached_daemon_env(
            [
                os_pair("AH_CMDTRACE_SOCKET", "/tmp/session-cmdtrace.sock"),
                os_pair("AH_RECORDER_IPC_SOCKET", "/tmp/recorder.sock"),
                os_pair("LD_PRELOAD", "/tmp/libah_command_trace_shim.so"),
                os_pair("STACKABLE_HOOKS_LOG", "0"),
                os_pair("AH_DAEMON_DB_PATH", "/tmp/daemon.sqlite"),
            ],
            [
                os_pair("AH_CMDTRACE_LOG", "1"),
                os_pair(
                    "DYLD_INSERT_LIBRARIES",
                    "/tmp/libah_command_trace_shim.dylib",
                ),
                os_pair("AH_DAEMON_READY_TOKEN", "ready-token"),
                os_pair("CUSTOM_DAEMON_ENV", "kept"),
            ],
        );
        let env = env.into_iter().collect::<HashMap<_, _>>();

        for stripped in [
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_LOG",
            "AH_RECORDER_IPC_SOCKET",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "STACKABLE_HOOKS_LOG",
        ] {
            assert!(
                !env.contains_key(OsString::from(stripped).as_os_str()),
                "detached daemon must not inherit per-session recorder env {stripped}"
            );
        }

        assert_eq!(
            env.get(OsString::from("AH_DAEMON_DB_PATH").as_os_str()),
            Some(&OsString::from("/tmp/daemon.sqlite"))
        );
        assert_eq!(
            env.get(OsString::from("AH_DAEMON_READY_TOKEN").as_os_str()),
            Some(&OsString::from("ready-token"))
        );
        assert_eq!(
            env.get(OsString::from("CUSTOM_DAEMON_ENV").as_os_str()),
            Some(&OsString::from("kept"))
        );
    }
}
