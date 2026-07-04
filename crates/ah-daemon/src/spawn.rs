// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detached child-process spawn primitive (Unix `setsid()` + null stdio).

use std::ffi::OsString;

use anyhow::{Context, Result};

#[cfg(unix)]
pub fn spawn_detached(args: Vec<OsString>, env: Vec<(OsString, OsString)>) -> Result<()> {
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
    cmd.envs(env).stdin(Stdio::null()).stdout(Stdio::null()).stderr(stderr);

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    let _child = cmd.spawn().context("spawning detached daemon child")?;
    Ok(())
}

#[cfg(windows)]
pub fn spawn_detached(args: Vec<OsString>, env: Vec<(OsString, OsString)>) -> Result<()> {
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
    cmd.envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);

    let _child = cmd.spawn().context("spawning detached daemon child")?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_detached(_args: Vec<OsString>, _env: Vec<(OsString, OsString)>) -> Result<()> {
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
