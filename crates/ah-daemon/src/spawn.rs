// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detached child-process spawn primitive (Unix `setsid()` + null stdio).

use std::ffi::OsString;

use anyhow::{Context, Result};

#[cfg(unix)]
pub fn spawn_detached(args: Vec<OsString>, env: Vec<(OsString, OsString)>) -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut iter = args.into_iter();
    let program = iter
        .next()
        .context("spawn_detached requires at least the program path as the first arg")?;
    let mut cmd = Command::new(program);
    for arg in iter {
        cmd.arg(arg);
    }
    cmd.envs(env).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    let _child = cmd.spawn().context("spawning detached daemon child")?;
    Ok(())
}

#[cfg(not(unix))]
pub fn spawn_detached(_args: Vec<OsString>, _env: Vec<(OsString, OsString)>) -> Result<()> {
    anyhow::bail!("ah-daemon spawn_detached is not supported on this platform")
}
