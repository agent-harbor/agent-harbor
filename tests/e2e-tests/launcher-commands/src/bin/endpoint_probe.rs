// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A probe that reports what the process running it can reach at a set of
//! paths, then becomes the program it was given.
//!
//! `launcher_acp_recorded_route.rs` puts it in front of the ACP agent of a
//! sandboxed launch (`--acp-agent-cmd`), so it runs inside the launch's real
//! sandbox, where the agent would, and the session then proceeds with the
//! real agent. It replaces nothing in Agent Harbor.
//!
//! ```text
//! endpoint-probe <REPORT> [socket:<LABEL>=<PATH> | file:<LABEL>=<PATH>]... -- <PROGRAM> [ARGS...]
//! ```
//!
//! For a `socket:` entry it records `<LABEL>_connect=ok|failed` (a real
//! `connect(2)`) and `<LABEL>_is_socket=yes|no` (`lstat(2)`); for a `file:`
//! entry `<LABEL>_bytes=<N>|unreadable`. One `key=value` line each, in
//! `REPORT`, which must be writable from where it runs. It never fails the
//! launch: an unwritable report is reported on stderr, and the program runs
//! regardless.

// A test probe with no logger: its only diagnostics are a usage error and an
// unwritable report, on stderr, where the launch's log captures them.
#![allow(clippy::disallowed_methods)]

#[cfg(unix)]
fn main() {
    use std::io::Write as _;
    use std::os::unix::fs::FileTypeExt as _;
    use std::os::unix::process::CommandExt as _;

    let mut args = std::env::args_os().skip(1);
    let Some(report) = args.next() else {
        eprintln!("usage: endpoint-probe <REPORT> [socket:L=P|file:L=P]... -- <PROGRAM> [ARGS...]");
        std::process::exit(2);
    };
    let mut lines = Vec::new();
    let mut program = Vec::new();
    let mut probing = true;
    for arg in args {
        if probing {
            if arg == "--" {
                probing = false;
                continue;
            }
            let arg = arg.to_string_lossy().into_owned();
            let Some((kind, rest)) = arg.split_once(':') else {
                eprintln!("endpoint-probe: not a probe: {arg}");
                std::process::exit(2);
            };
            let Some((label, path)) = rest.split_once('=') else {
                eprintln!("endpoint-probe: not LABEL=PATH: {rest}");
                std::process::exit(2);
            };
            match kind {
                "socket" => {
                    let connect = std::os::unix::net::UnixStream::connect(path).is_ok();
                    let is_socket = std::fs::symlink_metadata(path)
                        .is_ok_and(|meta| meta.file_type().is_socket());
                    lines.push(format!(
                        "{label}_connect={}",
                        if connect { "ok" } else { "failed" }
                    ));
                    lines.push(format!(
                        "{label}_is_socket={}",
                        if is_socket { "yes" } else { "no" }
                    ));
                }
                "file" => match std::fs::read(path) {
                    Ok(bytes) => lines.push(format!("{label}_bytes={}", bytes.len())),
                    Err(_) => lines.push(format!("{label}_bytes=unreadable")),
                },
                other => {
                    eprintln!("endpoint-probe: unknown probe kind {other}");
                    std::process::exit(2);
                }
            }
        } else {
            program.push(arg);
        }
    }
    let written = std::fs::File::create(&report)
        .and_then(|mut file| file.write_all(format!("{}\n", lines.join("\n")).as_bytes()));
    if let Err(error) = written {
        eprintln!(
            "endpoint-probe: cannot write {}: {error}",
            std::path::Path::new(&report).display()
        );
    }
    let Some((program, program_args)) = program.split_first() else {
        return;
    };
    let error = std::process::Command::new(program).args(program_args).exec();
    eprintln!(
        "endpoint-probe: exec {}: {error}",
        program.to_string_lossy()
    );
    std::process::exit(127);
}

#[cfg(not(unix))]
fn main() {
    eprintln!("endpoint-probe runs on Unix only");
    std::process::exit(2);
}
