// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-sandbox evidence probe used by the real `ah agent sandbox` E2E.
//!
//! Unix-only body of the `cgroup_probe` binary; see `cgroup_probe.rs` for the
//! platform dispatch and why the boundary is declared here rather than left
//! implicit.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::time::{Duration, Instant};

const DELEGATED_SCOPE_ENV: &str = "AH_INTERNAL_CGROUP_DELEGATED_SCOPE";
const TRANSPORT_ENV: &str = "AH_CGROUP_E2E_TRANSPORT";
const TRANSPORT_FLAG: &str = "--transport";
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// Entry point invoked by `cgroup_probe.rs`'s `#[cfg(unix)]` arm.
pub(crate) fn run() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let result = if arguments.first().is_some_and(|value| value == "--populate-root") {
        run_populated_root(&arguments[1..])
    } else {
        run_probe(&arguments)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "cgroup probe failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_probe(arguments: &[std::ffi::OsString]) -> Result<(), String> {
    let report = required_path(arguments.first().cloned(), "REPORT")?;
    let status = required_path(arguments.get(1).cloned(), "STATUS")?;
    let ack = required_path(arguments.get(2).cloned(), "ACK")?;
    let (helper, transport_argument) = match arguments.get(3) {
        Some(value) if value == TRANSPORT_FLAG => {
            let value = arguments
                .get(4)
                .ok_or_else(|| "--transport requires an exact argument".to_string())?;
            if arguments.len() != 5 {
                return Err("usage: cgroup_probe REPORT STATUS ACK --transport VALUE".to_string());
            }
            (None, Some(value.to_string_lossy().into_owned()))
        }
        Some(helper) if arguments.len() == 4 => (Some(PathBuf::from(helper)), None),
        None => (None, None),
        _ => return Err("usage: cgroup_probe REPORT STATUS ACK [HELPER]".to_string()),
    };

    let marker_present = std::env::var_os(DELEGATED_SCOPE_ENV).is_some();
    let transport_environment = std::env::var(TRANSPORT_ENV).ok();
    let cgroup = unified_cgroup_path()?;
    let working_directory = std::env::current_dir()
        .map_err(|error| format!("failed to inspect workload working directory: {error}"))?;
    create_new(
        &report,
        &format!(
            "pid={}\ncgroup={}\nworking_directory={}\nmarker_present={marker_present}\ntransport_argument={}\ntransport_environment={}\n",
            std::process::id(),
            cgroup.display(),
            working_directory.display(),
            transport_argument.as_deref().unwrap_or("<absent>"),
            transport_environment.as_deref().unwrap_or("<absent>")
        ),
    )?;
    writeln!(std::io::stdout().lock(), "AH_CGROUP_E2E_STDOUT")
        .map_err(|error| format!("failed to write stdout evidence: {error}"))?;
    writeln!(std::io::stderr().lock(), "AH_CGROUP_E2E_STDERR")
        .map_err(|error| format!("failed to write stderr evidence: {error}"))?;

    let mut child = match helper {
        Some(helper) => {
            let mut command = Command::new(&helper);
            command.env("SANDBOX_TEST_MODE", "1");
            Some(
                command
                    .spawn()
                    .map_err(|error| format!("failed to spawn {}: {error}", helper.display()))?,
            )
        }
        None => None,
    };

    let deadline = Instant::now() + ACK_TIMEOUT;
    loop {
        if ack.exists() {
            stop_child(&mut child)?;
            return Ok(());
        }
        if let Some(process) = child.as_mut() {
            if let Some(exit) = process
                .try_wait()
                .map_err(|error| format!("failed to wait for pressure helper: {error}"))?
            {
                let observed = if let Some(code) = exit.code() {
                    format!("exit={code}\n")
                } else if let Some(signal) = exit.signal() {
                    format!("signal={signal}\n")
                } else {
                    return Err(format!(
                        "pressure helper returned unclassifiable status {exit}"
                    ));
                };
                create_new(&status, &observed)?;
                child = None;
            }
        }
        if Instant::now() >= deadline {
            stop_child(&mut child)?;
            return Err(format!(
                "evidence acknowledgement {} was not created within {ACK_TIMEOUT:?}",
                ack.display()
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Keep one established process in a delegated root while invoking AH as a
/// second member. Production must reject the populated root without migrating
/// this runner or starting the requested workload.
fn run_populated_root(arguments: &[std::ffi::OsString]) -> Result<(), String> {
    let ready = required_path(arguments.first().cloned(), "READY")?;
    let result = required_path(arguments.get(1).cloned(), "RESULT")?;
    let release = required_path(arguments.get(2).cloned(), "RELEASE")?;
    let command = arguments
        .get(3)
        .ok_or_else(|| "populated-root mode omitted COMMAND".to_string())?;
    let command_arguments = arguments
        .get(4..)
        .ok_or_else(|| "populated-root mode omitted command arguments".to_string())?;

    let mut child = Command::new(command)
        .args(command_arguments)
        .spawn()
        .map_err(|error| format!("failed to start populated-root command: {error}"))?;
    create_new(
        &ready,
        &format!(
            "runner_pid={}\ncommand_pid={}\n",
            std::process::id(),
            child.id()
        ),
    )?;

    let command_deadline = Instant::now() + ACK_TIMEOUT;
    let exit = loop {
        if let Some(exit) = child
            .try_wait()
            .map_err(|error| format!("failed to wait for populated-root command: {error}"))?
        {
            break exit;
        }
        if Instant::now() >= command_deadline {
            child
                .kill()
                .map_err(|error| format!("failed to stop populated-root command: {error}"))?;
            let _ = child.wait();
            return Err("populated-root command did not exit within its bound".to_string());
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    let observed = if let Some(code) = exit.code() {
        format!("exit={code}\n")
    } else if let Some(signal) = exit.signal() {
        format!("signal={signal}\n")
    } else {
        return Err(format!(
            "populated-root command returned unclassifiable status {exit}"
        ));
    };
    create_new(&result, &observed)?;

    let release_deadline = Instant::now() + ACK_TIMEOUT;
    while !release.exists() {
        if Instant::now() >= release_deadline {
            return Err(format!(
                "populated-root release {} was not created within {ACK_TIMEOUT:?}",
                release.display()
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

fn required_path(value: Option<std::ffi::OsString>, name: &str) -> Result<PathBuf, String> {
    value.map(PathBuf::from).ok_or_else(|| format!("missing required {name} path"))
}

fn unified_cgroup_path() -> Result<PathBuf, String> {
    let raw = fs::read_to_string("/proc/self/cgroup")
        .map_err(|error| format!("failed to read /proc/self/cgroup: {error}"))?;
    let value = raw
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| "no unified cgroup v2 entry in /proc/self/cgroup".to_string())?;
    let path = PathBuf::from(value);
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(format!("invalid unified cgroup path {value:?}"));
    }
    Ok(path)
}

fn create_new(path: &Path, contents: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("failed to create {}: {error}", path.display()))?;
    file.write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("failed to persist {}: {error}", path.display()))
}

fn stop_child(child: &mut Option<Child>) -> Result<(), String> {
    let Some(mut child) = child.take() else {
        return Ok(());
    };
    if child
        .try_wait()
        .map_err(|error| format!("failed to inspect pressure helper: {error}"))?
        .is_none()
    {
        child
            .kill()
            .map_err(|error| format!("failed to stop pressure helper: {error}"))?;
    }
    child
        .wait()
        .map_err(|error| format!("failed to reap pressure helper: {error}"))?;
    Ok(())
}
