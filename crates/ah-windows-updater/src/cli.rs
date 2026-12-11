// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The command line of `ah-update-helper.exe`, and the commands that run on
//! every operating system (`check --print-feed`, `verdict sums`, `verdict
//! compare`).
//!
//! - `check --json` — is there an update? One JSON object on stdout.
//! - `check --print-feed` — the compiled-in feed; no network, no checks.
//! - `stage [--json]` — copy the helper into a new private directory and
//!   verify the copy.
//! - `apply --install-dir <dir> --version <ver> --gui-pid <pid>` — from the
//!   staged copy only: download, verify, wait, `msiexec`, relaunch. JSON
//!   lines on stdout.
//! - `verdict sums --file <p> --arch <x64|arm64>`, `verdict compare <a> <b>`,
//!   `verdict signature --file <p> [--organization O] [--identity-eku OID]
//!   [--no-eku-check]` — the verdicts the parity test compares with
//!   `install/install.ps1` (`signature` on Windows only).

use crate::constants::FEED;
use crate::status::HelperStatus;
use crate::sums::{Arch, SelectError, parse_sums, select_release};
use crate::version::{compare_versions_sign, is_version_format};
use serde_json::{Value, json};
use std::io::Write;

/// A parsed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    CheckJson,
    PrintFeed,
    Stage,
    Apply {
        install_dir: String,
        version: String,
        gui_pid: u32,
    },
    VerdictSums {
        file: String,
        arch: Arch,
    },
    VerdictCompare {
        left: String,
        right: String,
    },
    VerdictSignature {
        file: String,
        organization: Option<String>,
        identity_eku: Option<String>,
        no_eku_check: bool,
    },
}

impl Command {
    /// Whether the command runs on this operating system: on anything but
    /// Windows only the portable ones do.
    pub fn runs_here(&self) -> bool {
        cfg!(windows)
            || matches!(
                self,
                Command::Help
                    | Command::PrintFeed
                    | Command::VerdictSums { .. }
                    | Command::VerdictCompare { .. }
            )
    }
}

/// The text for `--help` and for a usage error.
pub const USAGE: &str = "\
usage: ah-update-helper check --json
       ah-update-helper check --print-feed
       ah-update-helper stage [--json]
       ah-update-helper apply --install-dir <dir> --version <version> --gui-pid <pid>
       ah-update-helper verdict sums --file <path> --arch <x64|arm64>
       ah-update-helper verdict compare <left> <right>
       ah-update-helper verdict signature --file <path> [--organization <O>] [--identity-eku <OID>] [--no-eku-check]
";

/// The message for a command that runs only on Windows.
pub const WINDOWS_ONLY: &str = "ah-update-helper runs on Windows only";

/// Collects `--name value` options; each may appear once.
struct Options<'a> {
    rest: &'a [String],
    seen: Vec<String>,
}

impl<'a> Options<'a> {
    fn new(rest: &'a [String]) -> Self {
        Options {
            rest,
            seen: Vec::new(),
        }
    }

    /// Walks the options; `takes_value` says which need a value.
    fn parse(
        mut self,
        takes_value: &[&str],
        flags: &[&str],
    ) -> Result<Vec<(String, Option<String>)>, String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.rest.len() {
            let a = &self.rest[i];
            let name = a.as_str();
            if self.seen.iter().any(|s| s == name) {
                return Err(format!("{name} is given twice"));
            }
            if takes_value.contains(&name) {
                let v = self.rest.get(i + 1).ok_or_else(|| format!("{name} needs a value"))?;
                out.push((name.to_string(), Some(v.clone())));
                i += 2;
            } else if flags.contains(&name) {
                out.push((name.to_string(), None));
                i += 1;
            } else {
                return Err(format!("unknown argument: {}", shown(name)));
            }
            self.seen.push(name.to_string());
        }
        Ok(out)
    }
}

/// An argument as it may be printed: up to 40 printable ASCII characters
/// (the same rule as install.ps1's unknown-argument message).
fn shown(a: &str) -> String {
    let s: String = a
        .chars()
        .map(|c| {
            if ('\x21'..='\x7e').contains(&c) {
                c
            } else {
                '?'
            }
        })
        .collect();
    if s.chars().count() > 40 {
        format!("{}...", s.chars().take(40).collect::<String>())
    } else {
        s
    }
}

fn value(opts: &[(String, Option<String>)], name: &str) -> Option<String> {
    opts.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.clone())
}

fn flag(opts: &[(String, Option<String>)], name: &str) -> bool {
    opts.iter().any(|(n, _)| n == name)
}

/// Parses the arguments after the program name.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some(first) = args.first() else {
        return Err("no command given".to_string());
    };
    let rest = &args[1..];
    match first.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "check" => {
            let o = Options::new(rest).parse(&[], &["--json", "--print-feed"])?;
            match (flag(&o, "--json"), flag(&o, "--print-feed")) {
                (true, false) => Ok(Command::CheckJson),
                (false, true) => Ok(Command::PrintFeed),
                _ => Err("check needs exactly one of --json and --print-feed".to_string()),
            }
        }
        "stage" => {
            Options::new(rest).parse(&[], &["--json"])?;
            Ok(Command::Stage)
        }
        "apply" => {
            let o = Options::new(rest).parse(&["--install-dir", "--version", "--gui-pid"], &[])?;
            let install_dir = value(&o, "--install-dir").ok_or("apply needs --install-dir")?;
            let version = value(&o, "--version").ok_or("apply needs --version")?;
            let gui_pid = value(&o, "--gui-pid").ok_or("apply needs --gui-pid")?;
            if install_dir.trim().is_empty() {
                return Err("--install-dir is empty".to_string());
            }
            if version == "latest" || version.starts_with('v') || !is_version_format(&version) {
                return Err(format!(
                    "--version must be a release version such as 0.7.1, not {}",
                    shown(&version)
                ));
            }
            let gui_pid = gui_pid.parse::<u32>().ok().filter(|p| *p != 0).ok_or_else(|| {
                format!("--gui-pid must be a process id, not {}", shown(&gui_pid))
            })?;
            Ok(Command::Apply {
                install_dir,
                version,
                gui_pid,
            })
        }
        "verdict" => {
            let Some(kind) = rest.first() else {
                return Err("verdict needs sums, compare or signature".to_string());
            };
            let rest = &rest[1..];
            match kind.as_str() {
                "sums" => {
                    let o = Options::new(rest).parse(&["--file", "--arch"], &[])?;
                    let file = value(&o, "--file").ok_or("verdict sums needs --file")?;
                    let arch = value(&o, "--arch").ok_or("verdict sums needs --arch")?;
                    let arch = Arch::parse(&arch).ok_or_else(|| {
                        format!("--arch must be x64 or arm64, not {}", shown(&arch))
                    })?;
                    Ok(Command::VerdictSums { file, arch })
                }
                "compare" => match rest {
                    [l, r] => Ok(Command::VerdictCompare {
                        left: l.clone(),
                        right: r.clone(),
                    }),
                    _ => Err("verdict compare needs two versions".to_string()),
                },
                "signature" => {
                    let o = Options::new(rest).parse(
                        &["--file", "--organization", "--identity-eku"],
                        &["--no-eku-check"],
                    )?;
                    Ok(Command::VerdictSignature {
                        file: value(&o, "--file").ok_or("verdict signature needs --file")?,
                        organization: value(&o, "--organization"),
                        identity_eku: value(&o, "--identity-eku"),
                        no_eku_check: flag(&o, "--no-eku-check"),
                    })
                }
                other => Err(format!("unknown verdict: {}", shown(other))),
            }
        }
        other => Err(format!("unknown command: {}", shown(other))),
    }
}

/// Writes one JSON value as a line on stdout. A write error (the GUI may
/// have exited and closed the pipe while `apply` runs) is ignored: the
/// helper never dies on its output.
pub fn emit(value: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

/// Writes a line on stdout, ignoring write errors.
pub fn emit_text(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

/// Writes a line on stderr, ignoring write errors.
pub fn emit_error(text: &str) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{text}");
}

/// The `verdict sums` result for a SHA256SUMS text: `ok` with the release,
/// or `ok: false` with the script's reason; `noUpdate` marks "no line for
/// the architecture", which the updater treats as no update.
pub fn sums_verdict(text: &str, arch: Arch) -> Value {
    let sums = match parse_sums(text) {
        Ok(s) => s,
        Err(reason) => return json!({ "ok": false, "reason": reason, "noUpdate": false }),
    };
    match select_release(&sums, arch) {
        Ok(r) => json!({
            "ok": true,
            "reason": "",
            "noUpdate": false,
            "fileName": r.file_name,
            "version": r.version,
            "hash": r.hash,
        }),
        Err(e) => json!({
            "ok": false,
            "reason": e.message(),
            "noUpdate": matches!(e, SelectError::NoArchitecture(_)),
        }),
    }
}

/// Runs a command that needs no Windows API. Returns `None` for the others.
pub fn run_portable(cmd: &Command) -> Option<HelperStatus> {
    match cmd {
        Command::Help => {
            emit_text(USAGE.trim_end());
            Some(HelperStatus::Done)
        }
        Command::PrintFeed => {
            emit_text(FEED);
            Some(HelperStatus::Done)
        }
        Command::VerdictCompare { left, right } => {
            emit_text(&compare_versions_sign(left, right).to_string());
            Some(HelperStatus::Done)
        }
        Command::VerdictSums { file, arch } => match std::fs::read(file) {
            Ok(bytes) => {
                emit(&sums_verdict(&String::from_utf8_lossy(&bytes), *arch));
                Some(HelperStatus::Done)
            }
            Err(e) => {
                emit(&json!({ "ok": false, "reason": format!("{file} cannot be read: {e}") }));
                Some(HelperStatus::NetworkOrDisk)
            }
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(
            parse_args(&args(&["check", "--json"])),
            Ok(Command::CheckJson)
        );
        assert_eq!(
            parse_args(&args(&["check", "--print-feed"])),
            Ok(Command::PrintFeed)
        );
        assert_eq!(parse_args(&args(&["stage"])), Ok(Command::Stage));
        assert_eq!(parse_args(&args(&["stage", "--json"])), Ok(Command::Stage));
        assert_eq!(
            parse_args(&args(&[
                "apply",
                "--version",
                "0.7.1",
                "--install-dir",
                "C:\\AH",
                "--gui-pid",
                "42"
            ])),
            Ok(Command::Apply {
                install_dir: "C:\\AH".into(),
                version: "0.7.1".into(),
                gui_pid: 42
            })
        );
        assert_eq!(
            parse_args(&args(&[
                "verdict", "sums", "--file", "s.txt", "--arch", "arm64"
            ])),
            Ok(Command::VerdictSums {
                file: "s.txt".into(),
                arch: Arch::Arm64
            })
        );
        assert_eq!(
            parse_args(&args(&["verdict", "compare", "1.0.0", "v1.0.0"])),
            Ok(Command::VerdictCompare {
                left: "1.0.0".into(),
                right: "v1.0.0".into()
            })
        );
        assert_eq!(
            parse_args(&args(&[
                "verdict",
                "signature",
                "--file",
                "a.msi",
                "--no-eku-check",
                "--organization",
                "O"
            ])),
            Ok(Command::VerdictSignature {
                file: "a.msi".into(),
                organization: Some("O".into()),
                identity_eku: None,
                no_eku_check: true
            })
        );
        assert_eq!(parse_args(&args(&["--help"])), Ok(Command::Help));
    }

    #[test]
    fn refuses_bad_command_lines() {
        for bad in [
            &[][..],
            &["check"],
            &["check", "--json", "--print-feed"],
            &["check", "--json", "--json"],
            &["check", "--jsonx"],
            &["stage", "--force"],
            &["apply", "--install-dir", "C:\\AH", "--version", "0.7.1"],
            &[
                "apply",
                "--install-dir",
                "C:\\AH",
                "--version",
                "latest",
                "--gui-pid",
                "1",
            ],
            &[
                "apply",
                "--install-dir",
                "C:\\AH",
                "--version",
                "v0.7.1",
                "--gui-pid",
                "1",
            ],
            &[
                "apply",
                "--install-dir",
                "C:\\AH",
                "--version",
                "0.7",
                "--gui-pid",
                "1",
            ],
            &[
                "apply",
                "--install-dir",
                "C:\\AH",
                "--version",
                "0.7.1",
                "--gui-pid",
                "0",
            ],
            &[
                "apply",
                "--install-dir",
                "C:\\AH",
                "--version",
                "0.7.1",
                "--gui-pid",
                "-1",
            ],
            &[
                "apply",
                "--install-dir",
                "",
                "--version",
                "0.7.1",
                "--gui-pid",
                "1",
            ],
            &["apply", "--install-dir"],
            &["verdict"],
            &["verdict", "sums", "--file", "x", "--arch", "x86"],
            &["verdict", "compare", "1"],
            &["verdict", "nope"],
            &["install"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
        assert_eq!(
            parse_args(&args(&["frobnicate\u{1b}[31m"])).unwrap_err(),
            "unknown command: frobnicate?[31m"
        );
    }

    #[test]
    fn only_portable_commands_run_off_windows() {
        let portable = [
            Command::Help,
            Command::PrintFeed,
            Command::VerdictCompare {
                left: "1".into(),
                right: "2".into(),
            },
            Command::VerdictSums {
                file: "f".into(),
                arch: Arch::X64,
            },
        ];
        for c in &portable {
            assert!(c.runs_here());
        }
        let windows = [
            Command::CheckJson,
            Command::Stage,
            Command::Apply {
                install_dir: "d".into(),
                version: "1.0.0".into(),
                gui_pid: 1,
            },
            Command::VerdictSignature {
                file: "f".into(),
                organization: None,
                identity_eku: None,
                no_eku_check: false,
            },
        ];
        for c in &windows {
            assert_eq!(c.runs_here(), cfg!(windows), "{c:?}");
        }
    }

    #[test]
    fn sums_verdict_json() {
        let h = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let v = sums_verdict(&format!("{h}  AgentHarbor-0.7.1-x64.msi\n"), Arch::X64);
        assert_eq!(
            v,
            json!({"ok": true, "reason": "", "noUpdate": false, "fileName": "AgentHarbor-0.7.1-x64.msi", "version": "0.7.1", "hash": h})
        );
        let v = sums_verdict(&format!("{h}  AgentHarbor-0.7.1-x64.msi\n"), Arch::Arm64);
        assert_eq!(
            v,
            json!({"ok": false, "reason": "SHA256SUMS: no arm64 MSI is listed", "noUpdate": true})
        );
        let v = sums_verdict("x\n", Arch::X64);
        assert_eq!(
            v,
            json!({"ok": false, "reason": "SHA256SUMS: line 1 is malformed", "noUpdate": false})
        );
    }
}
