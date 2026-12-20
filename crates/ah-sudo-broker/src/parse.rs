// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Front-end flag parsing for privileged invocations.
//!
//! The broker must not trust the *shape* of the argv it receives. An agent
//! could pass `sudo -E bash -c '<evil>'` and hope the policy engine only looks
//! at `bash`. This module strips the recognized front-end (`sudo` / `runas` /
//! Windows `sudo`) flags, extracts the requested run-as identity, and yields
//! the *target* program + argv so the policy engine evaluates what will
//! actually run as root.
//!
//! Unknown or dangerous front-end flags are surfaced so the engine can deny
//! them rather than silently passing them through.

use crate::{ElevationKind, RunAsIdentity};
use std::path::PathBuf;
use thiserror::Error;

/// A failure to parse a front-end invocation into a target command.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    /// The invocation had a front-end binary but no target command.
    #[error("no command supplied to {front_end}")]
    NoCommand {
        /// The front-end whose argv was empty after flag stripping.
        front_end: String,
    },
    /// A front-end flag that the broker refuses to honor was supplied.
    #[error("rejected {front_end} flag: {flag}")]
    RejectedFlag {
        /// The front-end the flag belongs to.
        front_end: String,
        /// The offending flag.
        flag: String,
    },
    /// A flag that takes a value was given without one.
    #[error("{front_end} flag {flag} requires a value")]
    MissingFlagValue {
        /// The front-end the flag belongs to.
        front_end: String,
        /// The flag missing its value.
        flag: String,
    },
}

/// A parsed invocation prior to program canonicalization.
///
/// `program` is still the raw (possibly relative) program name as the agent
/// wrote it; the policy engine resolves it against `PATH` and canonicalizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawInvocation {
    /// Which front-end produced the invocation.
    pub front_end: ElevationKind,
    /// Raw target program name (argv[0] of the elevated command).
    pub program: PathBuf,
    /// Full target argv (argv[0] == program).
    pub argv: Vec<String>,
    /// Requested run-as identity.
    pub run_as: RunAsIdentity,
}

/// Flags the broker refuses for `sudo`: anything that preserves the agent's
/// environment, opens an interactive shell, or otherwise broadens the blast
/// radius beyond "run this specific command".
const SUDO_REJECTED_FLAGS: &[&str] = &[
    "-E",
    "--preserve-env",
    "-s",
    "--shell",
    "-i",
    "--login",
    "--preserve-groups",
    "-P",
    // The run-as group is not carried to either backend, so `sudo -g grp cmd`
    // would run as root (the default run-as user) instead of as the invoking
    // user with that group, as real sudo does. Refused until group support
    // exists.
    "-g",
    "--group",
];

/// Parse a front-end argv (e.g. `["sudo", "-u", "pg", "psql", "-c", "..."]`)
/// into the target command. `argv[0]` is the front-end binary name.
pub fn parse_invocation(
    front_end: ElevationKind,
    argv: &[String],
) -> Result<RawInvocation, ParseError> {
    match front_end {
        ElevationKind::Sudo => parse_sudo(argv),
        ElevationKind::Runas | ElevationKind::WindowsSudo => parse_windows(front_end, argv),
        ElevationKind::RequestSudo => parse_passthrough(front_end, argv),
    }
}

fn front_end_name(front_end: ElevationKind) -> &'static str {
    match front_end {
        ElevationKind::Sudo => "sudo",
        ElevationKind::Runas => "runas",
        ElevationKind::WindowsSudo => "sudo",
        ElevationKind::RequestSudo => "request-sudo",
    }
}

/// Parse POSIX `sudo` flags. Supports the common option surface; the value-less
/// `--` separator ends option parsing.
fn parse_sudo(argv: &[String]) -> Result<RawInvocation, ParseError> {
    let name = front_end_name(ElevationKind::Sudo);
    let mut run_as = RunAsIdentity::Root;
    let mut i = 1; // skip argv[0] == "sudo"
    while i < argv.len() {
        let tok = &argv[i];
        if tok == "--" {
            i += 1;
            break;
        }
        if !tok.starts_with('-') {
            break; // first non-flag token is the target program
        }
        if SUDO_REJECTED_FLAGS.contains(&tok.as_str()) {
            return Err(ParseError::RejectedFlag {
                front_end: name.to_string(),
                flag: tok.clone(),
            });
        }
        match tok.as_str() {
            // Value-taking flags we understand and allow.
            "-u" | "--user" | "-C" | "--close-from" | "-p" | "--prompt" | "-r" | "--role"
            | "-t" | "--type" => {
                let val = argv.get(i + 1).ok_or_else(|| ParseError::MissingFlagValue {
                    front_end: name.to_string(),
                    flag: tok.clone(),
                })?;
                if tok == "-u" || tok == "--user" {
                    run_as = RunAsIdentity::User(val.clone());
                }
                i += 2;
            }
            // Value-attached form: -u=pg / --user=pg.
            _ if tok.starts_with("--user=") => {
                run_as = RunAsIdentity::User(tok["--user=".len()..].to_string());
                i += 1;
            }
            // Bare boolean flags we tolerate (non-broadening).
            "-n" | "--non-interactive" | "-k" | "-A" | "--askpass" | "-S" | "--stdin" => {
                i += 1;
            }
            other => {
                return Err(ParseError::RejectedFlag {
                    front_end: name.to_string(),
                    flag: other.to_string(),
                });
            }
        }
    }
    build_target(ElevationKind::Sudo, run_as, &argv[i..])
}

/// Parse Windows `runas` / `sudo.exe`. `runas` uses `/user:NAME`; Windows
/// `sudo` largely mirrors POSIX but elevates via UAC.
fn parse_windows(front_end: ElevationKind, argv: &[String]) -> Result<RawInvocation, ParseError> {
    let mut run_as = RunAsIdentity::Root;
    let mut i = 1;
    while i < argv.len() {
        let tok = &argv[i];
        let lower = tok.to_ascii_lowercase();
        if front_end == ElevationKind::Runas && lower.starts_with("/user:") {
            run_as = RunAsIdentity::User(tok["/user:".len()..].to_string());
            i += 1;
            continue;
        }
        // runas switches start with '/'; Windows sudo mirrors POSIX '-' flags.
        if tok.starts_with('/') {
            i += 1;
            continue;
        }
        if front_end == ElevationKind::WindowsSudo && tok.starts_with('-') {
            if tok == "--" {
                i += 1;
                break;
            }
            i += 1;
            continue;
        }
        break;
    }
    build_target(front_end, run_as, &argv[i..])
}

/// `request-sudo` already supplies the bare target command (no front-end
/// flags); pass it through unchanged.
fn parse_passthrough(
    front_end: ElevationKind,
    argv: &[String],
) -> Result<RawInvocation, ParseError> {
    build_target(front_end, RunAsIdentity::Root, &argv[1.min(argv.len())..])
}

fn build_target(
    front_end: ElevationKind,
    run_as: RunAsIdentity,
    target: &[String],
) -> Result<RawInvocation, ParseError> {
    if target.is_empty() {
        return Err(ParseError::NoCommand {
            front_end: front_end_name(front_end).to_string(),
        });
    }
    Ok(RawInvocation {
        front_end,
        program: PathBuf::from(&target[0]),
        argv: target.to_vec(),
        run_as,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_simple_sudo() {
        let r = parse_invocation(ElevationKind::Sudo, &v(&["sudo", "apt-get", "update"])).unwrap();
        assert_eq!(r.program, PathBuf::from("apt-get"));
        assert_eq!(r.argv, v(&["apt-get", "update"]));
        assert_eq!(r.run_as, RunAsIdentity::Root);
    }

    #[test]
    fn parses_run_as_user() {
        let r =
            parse_invocation(ElevationKind::Sudo, &v(&["sudo", "-u", "postgres", "psql"])).unwrap();
        assert_eq!(r.run_as, RunAsIdentity::User("postgres".into()));
        assert_eq!(r.program, PathBuf::from("psql"));
    }

    #[test]
    fn rejects_preserve_env() {
        let err = parse_invocation(ElevationKind::Sudo, &v(&["sudo", "-E", "make"])).unwrap_err();
        assert!(matches!(err, ParseError::RejectedFlag { .. }));
    }

    /// `sudo -g grp cmd` runs as the invoking user with group `grp` under real
    /// sudo, but no backend carries the group, so the broker would have run
    /// it as root (root-test-daemon item 4 review). It is refused instead.
    #[test]
    fn rejects_run_as_group() {
        for flag in ["-g", "--group"] {
            let err = parse_invocation(ElevationKind::Sudo, &v(&["sudo", flag, "wheel", "id"]))
                .unwrap_err();
            assert!(
                matches!(&err, ParseError::RejectedFlag { flag: f, .. } if f == flag),
                "{flag}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_login_shell() {
        let err = parse_invocation(ElevationKind::Sudo, &v(&["sudo", "-i"])).unwrap_err();
        assert!(matches!(err, ParseError::RejectedFlag { .. }));
    }

    #[test]
    fn double_dash_ends_options() {
        let r = parse_invocation(ElevationKind::Sudo, &v(&["sudo", "--", "-weirdprog"])).unwrap();
        assert_eq!(r.program, PathBuf::from("-weirdprog"));
    }

    #[test]
    fn runas_user_switch() {
        let r =
            parse_invocation(ElevationKind::Runas, &v(&["runas", "/user:svc", "cmd.exe"])).unwrap();
        assert_eq!(r.run_as, RunAsIdentity::User("svc".into()));
        assert_eq!(r.program, PathBuf::from("cmd.exe"));
    }

    #[test]
    fn empty_command_errors() {
        let err = parse_invocation(ElevationKind::Sudo, &v(&["sudo", "-u", "pg"])).unwrap_err();
        assert!(matches!(err, ParseError::NoCommand { .. }));
    }
}
