// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner of an agent launch as a transient systemd user service of its
//! own (`RunnerPlacement::UserUnit`; `specs/Live-Upgrades.md` § Who starts
//! the runner, rules 1 and 2; Agent Session Supervision §3.2 rule 3).
//!
//! A runner that is this process's child is in this process's cgroup, and when
//! this process is a daemon hosted in a unit, the user manager stops the
//! runner with the daemon (`KillMode=control-group`, the default:
//! <https://www.freedesktop.org/software/systemd/man/latest/systemd.kill.html>).
//! Here the user manager starts the runner as a service of its own, so it is
//! nobody's child but the manager's and outlives the daemon:
//!
//! ```text
//! systemd-run --user --wait --quiet --collect --unit=ah-runner-<id>-<gen>
//!     --property=Type=exec --property=Delegate=yes … --
//!     <ah> __ah-runner-environment <env file> <ah> agent record …
//! ```
//!
//! - **Delegation.** `Delegate=yes`: the runner creates the session cgroup its
//!   agent runs in inside its own unit (Agent Session Supervision §5,
//!   "Implementation").
//! - **The environment** goes through a file the runner reads and deletes
//!   before it starts anything ([`ah_proc_contain::runner_env`]), never on the
//!   `systemd-run` command line, whose values every process of the user could
//!   read back with `systemctl --user show`. The launch's secrets, which a
//!   child gets on an inherited descriptor, cannot cross a unit boundary that
//!   way: they are served once on the launch-secrets socket
//!   ([`ah_proc_contain::launch_secrets::serve_once`]), whose address goes in
//!   the file, exactly as the runner itself hands them to its own child.
//! - **Ownership.** `systemd-run --wait` stays this process's child and ends
//!   when the unit does, with the runner's exit status (255 when the runner
//!   was killed by a signal:
//!   <https://www.freedesktop.org/software/systemd/man/latest/systemd-run.html>).
//!   It is only a watch: a signal that ends it (the daemon's own unit being
//!   stopped) leaves the unit running, and the watch then follows the
//!   runner's process until it is gone. A stop request stops the unit through
//!   the user manager, which retires every process in it, and returns only
//!   once the unit is no longer active, so a caller that then removes the
//!   workspace finds nothing running in it.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::{SpawnObserver, SpawnedRoot, UserUnitRunner};
use crate::agent_executor::{
    AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT, AGENT_PROCESS_OUTPUT_TAIL_BYTES, AgentProcessOutcome,
    output_tail_to_string,
};

/// How long the user manager may take to start the unit and name its main
/// process, on a loaded host.
const START_TIMEOUT: Duration = Duration::from_secs(60);

/// How often the unit's main process is asked for while it starts, and a
/// lost watch looks for the runner.
const POLL: Duration = Duration::from_millis(50);

/// Start the runner `args` (`args[0]` is the `ah` that runs it) as the unit
/// `placement`, report its main process to `on_spawned`, and own it until it
/// ends or `cancel` stops it.
///
/// `env` and `env_remove` apply to this process's environment as they do for
/// a child: `env_remove` is removed, then `env` is set.
pub(super) async fn run(
    placement: UserUnitRunner,
    args: Vec<String>,
    env: Vec<(String, String)>,
    env_remove: Vec<String>,
    on_spawned: Option<SpawnObserver>,
    secrets: ah_proc_contain::launch_secrets::LaunchSecrets,
    cancel: CancellationToken,
) -> AgentProcessOutcome {
    let UserUnitRunner {
        unit,
        env_file,
        log,
    } = placement;
    let Some((program, rest)) = args.split_first() else {
        return AgentProcessOutcome::failure(None, "empty runner command");
    };
    // A unit of the same name already loaded is another runner of this
    // session's generation (or one still being collected): never adopted as
    // this launch's, and never stopped by it.
    match unit_load_state(&unit).await {
        Ok(state) if state == "not-found" => {}
        Ok(state) => {
            return AgentProcessOutcome::failure(
                None,
                format!(
                    "the runner unit `{unit}` already exists (its load state is `{state}`); no \
                     runner was started"
                ),
            );
        }
        Err(error) => {
            return AgentProcessOutcome::failure(
                None,
                format!("the user manager cannot be asked for the runner unit `{unit}`: {error}"),
            );
        }
    }
    let environment = match runner_environment(env, &env_remove, secrets) {
        Ok(environment) => environment,
        Err(error) => return AgentProcessOutcome::failure(None, error),
    };
    let Some(program) = resolve_program(OsStr::new(program), &environment) else {
        return AgentProcessOutcome::failure(
            None,
            format!("the runner program `{program}` is not found on the launch's PATH"),
        );
    };
    let working_dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => {
            return AgentProcessOutcome::failure(
                None,
                format!("cannot read the directory the runner starts in: {error}"),
            );
        }
    };
    for dir in [env_file.parent(), log.parent()].into_iter().flatten() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            return AgentProcessOutcome::failure(
                None,
                format!(
                    "cannot create the runner's directory {}: {error}",
                    dir.display()
                ),
            );
        }
    }
    match ah_proc_contain::runner_env::write_file(&env_file, &environment) {
        Ok(left_out) => {
            for name in left_out {
                tracing::warn!(
                    unit = %unit,
                    variable = %name.to_string_lossy(),
                    "not passing an environment variable whose name or value no environment can \
                     hold to the runner"
                );
            }
        }
        Err(error) => {
            return AgentProcessOutcome::failure(
                None,
                format!(
                    "cannot write the runner's environment file {}: {error}",
                    env_file.display()
                ),
            );
        }
    }
    let rest: Vec<OsString> = rest.iter().map(OsString::from).collect();
    let command = systemd_run_arguments(&unit, &working_dir, &log, &env_file, &program, &rest);
    let outcome = own(&unit, &log, command, on_spawned, &cancel).await;
    // The runner deletes the file once it has read it; one it never read
    // (the unit did not start, or ended first) still holds the secrets.
    if let Err(error) = std::fs::remove_file(&env_file).or_else(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    }) {
        tracing::warn!(
            unit = %unit,
            file = %env_file.display(),
            %error,
            "the runner's environment file could not be removed"
        );
    }
    if !outcome.success {
        tracing::warn!(
            unit = %unit,
            outcome = %outcome.description(),
            cancelled = cancel.is_cancelled(),
            output = %outcome.output_tail_summary().unwrap_or_default(),
            "the runner unit ended unsuccessfully"
        );
    }
    outcome
}

/// The runner's environment: this process's, less `env_remove` and the
/// variables the service manager set for this process's own unit, with `env`
/// over it and, when the launch has secrets, the address of the one-shot
/// socket that serves them.
fn runner_environment(
    env: Vec<(String, String)>,
    env_remove: &[String],
    secrets: ah_proc_contain::launch_secrets::LaunchSecrets,
) -> Result<Vec<(OsString, OsString)>, String> {
    let set: Vec<(OsString, OsString)> =
        env.into_iter().map(|(name, value)| (name.into(), value.into())).collect();
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            !ah_proc_contain::runner_env::is_service_manager_unit_variable(name)
                && !env_remove.iter().any(|removed| name == OsStr::new(removed))
                && !set.iter().any(|(set_name, _)| set_name == name)
        })
        .collect();
    environment.extend(set);
    if !secrets.is_empty() {
        let address = ah_proc_contain::launch_secrets::serve_once(secrets)
            .map_err(|error| format!("cannot serve the launch's secrets to the runner: {error}"))?;
        environment.retain(|(name, _)| {
            name != OsStr::new(ah_proc_contain::launch_secrets::SOCKET_ENV)
                && name != OsStr::new(ah_proc_contain::launch_secrets::FD_ENV)
        });
        environment.push((
            OsString::from(ah_proc_contain::launch_secrets::SOCKET_ENV),
            address.into_os_string(),
        ));
    }
    Ok(environment)
}

/// `program` as a path the user manager can execute: unchanged when it names
/// a path, otherwise found on the `PATH` of `environment`, which is what a
/// child started with that environment would run.
fn resolve_program(program: &OsStr, environment: &[(OsString, OsString)]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let as_path = Path::new(program);
    if as_path.components().count() > 1 || as_path.is_absolute() {
        return std::path::absolute(as_path).ok();
    }
    let path = environment
        .iter()
        .rev()
        .find(|(name, _)| name == OsStr::new("PATH"))
        .map(|(_, value)| value.clone())?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|candidate| {
        std::fs::metadata(candidate)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

/// The `systemd-run` arguments that start the runner as `unit`. Every
/// argument of the runner is escaped for the service manager, which expands
/// `$NAME` in a unit's command line.
fn systemd_run_arguments(
    unit: &str,
    working_dir: &Path,
    log: &Path,
    env_file: &Path,
    program: &Path,
    args: &[OsString],
) -> Vec<OsString> {
    let with = |option: &str, value: &OsStr| {
        let mut argument = OsString::from(option);
        argument.push(value);
        argument
    };
    let mut command: Vec<OsString> =
        ["--user", "--wait", "--quiet", "--collect"].map(OsString::from).into();
    command.push(with("--unit=", OsStr::new(unit)));
    // `systemd-run` returns from the start only once the program has been
    // executed (`Type=exec`), so a missing program fails the start.
    command.push(OsString::from("--property=Type=exec"));
    // The runner's cgroup subtree is its own: it creates the session cgroup
    // its agent runs in (specs/Agent-Session-Supervision.md §5;
    // `ah_proc_contain::linux::delegation`).
    command.push(OsString::from("--property=Delegate=yes"));
    // A stop gives the runner the grace a child runner gets before it is
    // killed (`AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT`).
    command.push(OsString::from(format!(
        "--property=TimeoutStopSec={}ms",
        AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT.as_millis()
    )));
    command.push(with("--working-directory=", working_dir.as_os_str()));
    command.push(with("--property=StandardOutput=append:", log.as_os_str()));
    command.push(with("--property=StandardError=append:", log.as_os_str()));
    command.push(OsString::from("--"));
    let mut runner = vec![program.as_os_str().to_os_string()];
    runner.extend(ah_proc_contain::runner_env::wrap(
        env_file,
        program.as_os_str(),
        args,
    ));
    command.extend(
        runner
            .iter()
            .map(|argument| ah_proc_contain::runner_env::escape_unit_argument(argument)),
    );
    command
}

/// How the watch on a started unit ended.
enum Watched {
    /// `systemd-run --wait` returned the runner's exit status.
    Ended(std::process::ExitStatus),
    /// The watch was lost and the runner is gone, with no status.
    Gone(String),
    /// A stop was requested and the unit is stopped.
    Stopped,
}

/// Start the unit with `command`, report its main process and own it.
async fn own(
    unit: &str,
    log: &Path,
    command: Vec<OsString>,
    on_spawned: Option<SpawnObserver>,
    cancel: &CancellationToken,
) -> AgentProcessOutcome {
    let mut watch = match Command::new("systemd-run")
        .args(&command)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(false)
        .spawn()
    {
        Ok(watch) => watch,
        Err(error) => {
            return AgentProcessOutcome::failure(None, format!("cannot run systemd-run: {error}"));
        }
    };
    let pid = match main_process(unit, &mut watch, cancel).await {
        Ok(pid) => pid,
        Err(error) => {
            // From here no runner is reported started, so none may be left
            // running: whatever the unit holds goes.
            stop_unit(unit).await;
            let _ = watch.wait().await;
            let refusal = read_watch_errors(&mut watch).await;
            return AgentProcessOutcome::failure(
                None,
                match refusal {
                    Some(refusal) => format!("{error}: {refusal}"),
                    None => error,
                },
            );
        }
    };
    tracing::info!(unit, pid, "the runner unit started");
    if let Some(observer) = on_spawned {
        observer(SpawnedRoot { pid });
    }
    let start = process_start_ticks(pid);
    let ended = tokio::select! {
        status = watch.wait() => Some(status),
        () = cancel.cancelled() => None,
    };
    let watched = match ended {
        Some(Ok(status)) if status.code().is_some() => Watched::Ended(status),
        Some(Ok(status)) => lost_watch(unit, pid, start, cancel, &status.to_string()).await,
        Some(Err(error)) => lost_watch(unit, pid, start, cancel, &error.to_string()).await,
        None => {
            stop_unit(unit).await;
            let _ = watch.wait().await;
            Watched::Stopped
        }
    };
    // `systemd-run --wait` returns once the unit is inactive, and a stop once
    // it is stopped; a unit still active here (a watch lost to a signal) is
    // stopped, so the outcome is never resolved over a running runner.
    if unit_is_active(unit).await {
        stop_unit(unit).await;
    }
    let tail = log_tail(log);
    let outcome = match watched {
        Watched::Ended(status) if status.success() => AgentProcessOutcome::success(status.code()),
        Watched::Ended(status) => AgentProcessOutcome::failure(
            status.code(),
            format!(
                "the runner unit `{unit}` ended unsuccessfully: {status} (systemd-run reports 255 \
                 for a runner killed by a signal)"
            ),
        ),
        Watched::Gone(why) => AgentProcessOutcome::failure(None, why),
        Watched::Stopped => {
            AgentProcessOutcome::failure(None, "agent process cancelled after retirement")
        }
    };
    outcome.with_output_tails(None, tail)
}

/// Wait for the user manager to name the unit's main process. Fails when
/// `systemd-run` ends first (it could not start the unit, or the runner ended
/// at once), on a stop request, or after [`START_TIMEOUT`].
async fn main_process(
    unit: &str,
    watch: &mut tokio::process::Child,
    cancel: &CancellationToken,
) -> Result<u32, String> {
    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(Some(status)) = watch.try_wait() {
            return Err(format!(
                "systemd-run could not start the runner unit `{unit}`, or the runner ended as it \
                 started ({status})"
            ));
        }
        if let Some(pid) = unit_main_pid(unit).await {
            return Ok(pid);
        }
        if cancel.is_cancelled() {
            return Err(format!(
                "the launch was stopped before the runner unit `{unit}` started"
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "the user manager named no main process for the runner unit `{unit}` within \
                 {START_TIMEOUT:?}"
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The watch ended without the runner's status (it was signalled, or could
/// not be waited for). The unit is not stopped for that: wait for the runner
/// itself to be gone, or for a stop request.
async fn lost_watch(
    unit: &str,
    pid: u32,
    start: Option<u64>,
    cancel: &CancellationToken,
    why: &str,
) -> Watched {
    tracing::warn!(
        unit,
        pid,
        why,
        "the watch on the runner unit ended without its status; following the runner instead"
    );
    loop {
        if start.is_none() || process_start_ticks(pid) != start || !unit_is_active(unit).await {
            return Watched::Gone(format!(
                "the runner unit `{unit}` ended while its watch was lost ({why}); its exit \
                 status is unknown"
            ));
        }
        tokio::select! {
            () = cancel.cancelled() => {
                stop_unit(unit).await;
                return Watched::Stopped;
            }
            () = tokio::time::sleep(POLL * 10) => {}
        }
    }
}

/// What `systemd-run` wrote on its standard error, when it wrote anything.
async fn read_watch_errors(watch: &mut tokio::process::Child) -> Option<String> {
    use tokio::io::AsyncReadExt as _;
    let mut stderr = watch.stderr.take()?;
    let mut text = Vec::new();
    let _ = stderr.read_to_end(&mut text).await;
    output_tail_to_string(text)
}

/// The last [`AGENT_PROCESS_OUTPUT_TAIL_BYTES`] of the unit's log.
fn log_tail(log: &Path) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(log).ok()?;
    let length = file.metadata().ok()?.len();
    let from = length.saturating_sub(AGENT_PROCESS_OUTPUT_TAIL_BYTES as u64);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    output_tail_to_string(tail)
}

/// The start time of `pid` in clock ticks since boot (`/proc/<pid>/stat`
/// field 22), so a reused PID is not taken for the runner.
fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name, field 2, is parenthesised and may hold spaces.
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(19)?.parse().ok()
}

/// `systemctl --user <args> <unit>.service`, its standard output.
async fn systemctl(args: &[&str], unit: &str) -> std::io::Result<std::process::Output> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .arg(format!("{unit}.service"))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .await
}

/// The unit's `LoadState` (`not-found` for a unit the manager does not know).
async fn unit_load_state(unit: &str) -> Result<String, String> {
    let output = systemctl(&["show", "--property=LoadState", "--value"], unit)
        .await
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("`systemctl show` failed ({})", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The unit's main process, once it has one.
async fn unit_main_pid(unit: &str) -> Option<u32> {
    let output = systemctl(&["show", "--property=MainPID", "--value"], unit).await.ok()?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid != 0)
}

/// Whether the user manager reports the unit active (or activating).
async fn unit_is_active(unit: &str) -> bool {
    systemctl(&["is-active", "--quiet"], unit)
        .await
        .is_ok_and(|output| output.status.success())
}

/// Stop the unit and wait for the stop to complete: the manager signals every
/// process in it, and kills what is left after `TimeoutStopSec`. Best effort:
/// a unit that is gone needs no stopping.
async fn stop_unit(unit: &str) {
    let _ = systemctl(&["stop"], unit).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The runner's own arguments reach it unexpanded, after the environment
    /// mode that takes the file, and the unit is a delegated service that is
    /// collected when it ends.
    #[test]
    fn the_unit_runs_the_runner_under_its_environment_file() {
        let command = systemd_run_arguments(
            "ah-runner-s-1",
            Path::new("/work"),
            Path::new("/run/r/s.runner.log"),
            Path::new("/run/r/ah-runner-s-1.env"),
            Path::new("/bin/ah"),
            &[
                OsString::from("agent"),
                OsString::from("record"),
                OsString::from("$HOME"),
            ],
        );
        let text: Vec<String> =
            command.iter().map(|argument| argument.to_string_lossy().into_owned()).collect();
        for expected in [
            "--user",
            "--wait",
            "--collect",
            "--unit=ah-runner-s-1",
            "--property=Type=exec",
            "--property=Delegate=yes",
            "--working-directory=/work",
            "--property=StandardOutput=append:/run/r/s.runner.log",
        ] {
            assert!(
                text.iter().any(|argument| argument == expected),
                "{expected}: {text:?}"
            );
        }
        assert!(
            !text
                .iter()
                .any(|argument| argument.starts_with("--setenv")
                    || argument.contains("Environment="))
        );
        let runner = &text[text.iter().position(|argument| argument == "--").unwrap() + 1..];
        assert_eq!(
            runner,
            [
                "/bin/ah",
                ah_proc_contain::runner_env::ARGUMENT,
                "/run/r/ah-runner-s-1.env",
                "/bin/ah",
                "agent",
                "record",
                "$$HOME",
            ]
        );
    }

    /// The environment is this process's with the removals and the values
    /// applied as a child's would be, without the service manager's
    /// variables of this process's own unit.
    #[test]
    fn the_runner_environment_is_what_a_child_would_get() {
        let inherited: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let removed = inherited
            .iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .find(|name| name != "PATH")
            .unwrap_or_else(|| "NOT_SET_ANYWHERE".to_string());
        let environment = runner_environment(
            vec![("AH_TEST_RUNNER_ENV".to_string(), "set".to_string())],
            std::slice::from_ref(&removed),
            ah_proc_contain::launch_secrets::LaunchSecrets::default(),
        )
        .expect("environment");
        assert!(environment.contains(&("AH_TEST_RUNNER_ENV".into(), "set".into())));
        assert!(!environment.iter().any(|(name, _)| name == OsStr::new(&removed)));
        assert!(!environment.iter().any(|(name, _)| {
            ah_proc_contain::runner_env::is_service_manager_unit_variable(name)
        }));
        assert!(
            !environment
                .iter()
                .any(|(name, _)| name == OsStr::new(ah_proc_contain::launch_secrets::SOCKET_ENV)),
            "a launch with no secrets names no secrets socket"
        );
    }

    #[test]
    fn a_bare_program_is_found_on_the_launch_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("ah-test-runner");
        std::fs::write(&program, "#!/bin/sh\n").expect("write");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let environment = vec![(
            OsString::from("PATH"),
            dir.path().as_os_str().to_os_string(),
        )];
        assert_eq!(
            resolve_program(OsStr::new("ah-test-runner"), &environment),
            Some(program.clone())
        );
        assert_eq!(resolve_program(OsStr::new("missing"), &environment), None);
        assert_eq!(resolve_program(program.as_os_str(), &[]), Some(program));
    }
}
