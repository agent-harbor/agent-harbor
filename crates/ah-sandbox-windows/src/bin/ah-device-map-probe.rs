// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test/diagnostic probe for **per-process DOS device-map coverage across a
//! process tree**.
//!
//! A device map installed with `NtSetInformationProcess(ProcessDeviceMap)`
//! covers exactly one process and is not inherited by its children (see
//! `ah_win_device_map`'s module docs). Sandboxed workloads are process
//! *trees* — a shell that runs compilers, linkers and git — so the property
//! that actually matters is whether a grandchild, and a
//! great-great-grandchild, resolve the redirected drive letter.
//!
//! This binary measures that. Each level:
//!
//! 1. optionally binds the private device map to ITSELF, doing exactly what
//!    the AgentHarborFS interpose shim's DLL entry point does — read
//!    [`ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY`], then
//!    [`ah_win_device_map::bind_current_process_to_device_map`];
//! 2. tries to read the probe path through the redirected drive letter;
//! 3. appends one machine-readable line to the shared log;
//! 4. re-executes itself for the next level, if any.
//!
//! Exit code is 0 only when this level *and every level below it* read the
//! probe path successfully, so a caller can assert whole-tree coverage from
//! the exit code alone and read the log for which level broke.
//!
//! It is a `[[bin]]`, not a test helper module, because it has to be a
//! separate *process* image: the property under test is precisely what
//! crosses a process boundary.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows_main::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    // Device maps are a Windows object-manager concept. The probe exists so
    // Windows tests can spawn it; on other platforms it is a no-op that
    // reports "not applicable" rather than failing a cross-platform build.
    std::process::ExitCode::from(99)
}

#[cfg(windows)]
mod windows_main {
    use std::io::Write as _;
    use std::process::ExitCode;

    /// Exit code for "this level could not read the probe path".
    const EXIT_THIS_LEVEL_BLIND: u8 = 10;
    /// Exit code for "a level below this one could not read it".
    const EXIT_DESCENDANT_BLIND: u8 = 11;
    /// Exit code for a usage/plumbing error in the probe itself, kept
    /// distinct so a broken probe is never mistaken for a coverage finding.
    const EXIT_PROBE_ERROR: u8 = 90;

    struct Options {
        /// Total number of process levels to run, including this one.
        levels: u32,
        /// This process's level, 0 for the process the launcher started.
        level: u32,
        /// Path to read, normally `<redirected drive>\<sentinel>`.
        read: String,
        /// Shared append-only log every level writes one line to.
        log: String,
        /// Bind the device map to this process before reading. This is the
        /// switch that models the interpose shim's presence or absence.
        rebind: bool,
    }

    fn parse() -> Result<Options, String> {
        let mut levels = 1u32;
        let mut level = 0u32;
        let mut read = None;
        let mut log = None;
        let mut rebind = false;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--levels" => {
                    levels = args
                        .next()
                        .ok_or("--levels needs a value")?
                        .parse()
                        .map_err(|e| format!("--levels: {e}"))?
                }
                "--level" => {
                    level = args
                        .next()
                        .ok_or("--level needs a value")?
                        .parse()
                        .map_err(|e| format!("--level: {e}"))?
                }
                "--read" => read = Some(args.next().ok_or("--read needs a value")?),
                "--log" => log = Some(args.next().ok_or("--log needs a value")?),
                "--rebind" => rebind = true,
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(Options {
            levels,
            level,
            read: read.ok_or("--read is required")?,
            log: log.ok_or("--log is required")?,
            rebind,
        })
    }

    fn append(log: &str, line: &str) {
        // Best-effort: the log is a diagnostic, and a level that cannot write
        // it must still report its coverage verdict through the exit code.
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(f, "{line}");
        }
    }

    pub fn run() -> ExitCode {
        let opts = match parse() {
            Ok(o) => o,
            Err(err) => {
                let _ = writeln!(std::io::stdout(), "probe usage error: {err}");
                return ExitCode::from(EXIT_PROBE_ERROR);
            }
        };

        // Step 1 — exactly what the interpose shim's ctor does.
        let bind = if opts.rebind {
            match std::env::var(ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY) {
                Ok(dir) if !dir.trim().is_empty() => {
                    match ah_win_device_map::bind_current_process_to_device_map(&dir) {
                        Ok(()) => format!("bound({dir})"),
                        Err(err) => format!("bind-failed({dir}: {err})"),
                    }
                }
                _ => format!("no-{}", ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY),
            }
        } else {
            "rebind-disabled".to_string()
        };

        // Step 2 — the observable: can this process see the redirected drive?
        let (visible, detail) = match std::fs::read(&opts.read) {
            Ok(bytes) => (true, format!("{} bytes", bytes.len())),
            Err(err) => (false, err.to_string()),
        };

        append(
            &opts.log,
            &format!(
                "level={} pid={} bind={bind} visible={visible} detail={detail}",
                opts.level,
                std::process::id()
            ),
        );

        if !visible {
            return ExitCode::from(EXIT_THIS_LEVEL_BLIND);
        }

        // Step 3 — recurse into the next process level.
        let next = opts.level + 1;
        if next >= opts.levels {
            return ExitCode::SUCCESS;
        }
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(err) => {
                append(
                    &opts.log,
                    &format!("level={} current_exe failed: {err}", opts.level),
                );
                return ExitCode::from(EXIT_PROBE_ERROR);
            }
        };
        let mut child = std::process::Command::new(exe);
        child
            .arg("--levels")
            .arg(opts.levels.to_string())
            .arg("--level")
            .arg(next.to_string())
            .arg("--read")
            .arg(&opts.read)
            .arg("--log")
            .arg(&opts.log);
        if opts.rebind {
            child.arg("--rebind");
        }
        match child.status() {
            // Propagate the descendant's verdict verbatim when it is a
            // coverage verdict, so the caller learns the DEEPEST failure
            // rather than just "something below me failed".
            Ok(status) => match status.code() {
                Some(0) => ExitCode::SUCCESS,
                Some(code) if code == i32::from(EXIT_THIS_LEVEL_BLIND) => {
                    ExitCode::from(EXIT_DESCENDANT_BLIND)
                }
                Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(EXIT_PROBE_ERROR)),
                None => ExitCode::from(EXIT_PROBE_ERROR),
            },
            Err(err) => {
                append(
                    &opts.log,
                    &format!("level={} spawn of level {next} failed: {err}", opts.level),
                );
                ExitCode::from(EXIT_PROBE_ERROR)
            }
        }
    }
}
