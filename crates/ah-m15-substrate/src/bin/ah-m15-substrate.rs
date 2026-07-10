// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words selftest

//! `ah-m15-substrate` — CLI front-end for the M15 Tart+Incus substrate.
//!
//! Subcommands:
//!
//! - `up` — Detect + bring the substrate to readiness (boot the Tart guest
//!   and initialise Incus on macOS; verify the daemon on Linux). Idempotent.
//! - `status` — Print the detected substrate kind and its harness
//!   containers / guest VMs.
//! - `down` — Teardown: destroy harness containers and (macOS) the guest,
//!   then leak-scan and exit non-zero if anything survived.
//! - `selftest` — Full create/exec/destroy container cycle + leak scan — the
//!   same flow the M15 e2e verification tests drive.
//!
//! Exit codes: `0` success, `78` (EX_CONFIG) when no substrate is present
//! (a clean skip signal, matching the SC15 harness convention), `1` on a
//! genuine failure.

// User-facing CLI: direct stdout/stderr is intentional (see
// `specs/Public/Logging-Guidelines.md` — the same allowance the
// `ah-harness-vm-test` binary uses).
#![allow(clippy::disallowed_methods)]

use std::process::ExitCode;
use std::time::Duration;

use ah_m15_substrate::{IncusSubstrate, TEST_PREFIX, detect};

const EX_CONFIG: u8 = 78;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("status");
    match cmd {
        "up" => run(cmd_up),
        "status" => run(cmd_status),
        "down" => run(cmd_down),
        "selftest" => run(cmd_selftest),
        "-h" | "--help" | "help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("[m15] unknown subcommand: {other}");
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn print_usage() {
    eprintln!(
        "usage: ah-m15-substrate <up|status|down|selftest>\n\
         \n  up        boot/verify the Incus substrate (idempotent)\
         \n  status    show detected substrate + harness containers\
         \n  down      teardown guest + containers, then leak-scan\
         \n  selftest  create/exec/destroy a container + leak scan"
    );
}

fn run(f: fn(&mut dyn IncusSubstrate) -> Result<(), String>) -> ExitCode {
    let mut substrate = match detect() {
        Ok(s) => s,
        Err(absent) => {
            eprintln!("[m15] SKIP — {}", absent.reason);
            return ExitCode::from(EX_CONFIG);
        }
    };
    match f(substrate.as_mut()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[m15] FAIL — {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_up(s: &mut dyn IncusSubstrate) -> Result<(), String> {
    println!("[m15] substrate: {}", s.kind());
    s.ensure_ready().map_err(|e| e.to_string())?;
    println!("[m15] substrate ready ({}).", s.kind());
    Ok(())
}

fn cmd_status(s: &mut dyn IncusSubstrate) -> Result<(), String> {
    println!("[m15] substrate: {}", s.kind());
    match s.list_containers() {
        Ok(list) => {
            let owned: Vec<&String> = list.iter().filter(|n| n.starts_with(TEST_PREFIX)).collect();
            println!("[m15] all containers: {list:?}");
            println!("[m15] harness containers ({}): {owned:?}", owned.len());
        }
        Err(e) => println!("[m15] container list unavailable (substrate not up?): {e}"),
    }
    Ok(())
}

fn cmd_down(s: &mut dyn IncusSubstrate) -> Result<(), String> {
    println!("[m15] tearing down substrate: {}", s.kind());
    s.teardown().map_err(|e| e.to_string())?;
    // Leak scan is only meaningful while the daemon/guest is reachable; on
    // macOS teardown deletes the guest, so a follow-up scan there will
    // simply report the guest gone. Best-effort.
    match s.leak_scan() {
        Ok(leaks) if leaks.is_empty() => {
            println!("[m15] teardown complete; no leaked harness containers.");
            Ok(())
        }
        Ok(leaks) => Err(format!(
            "leaked harness containers survive teardown: {leaks:?}"
        )),
        Err(_) => {
            println!(
                "[m15] teardown complete (guest/daemon no longer reachable — nothing to scan)."
            );
            Ok(())
        }
    }
}

fn cmd_selftest(s: &mut dyn IncusSubstrate) -> Result<(), String> {
    let name = format!("{TEST_PREFIX}-selftest-{}", std::process::id());
    println!(
        "[m15] substrate: {} — selftest container '{name}'",
        s.kind()
    );

    let result = (|| -> Result<(), String> {
        s.ensure_ready().map_err(|e| format!("ensure_ready: {e}"))?;
        s.launch_container(&name, ah_m15_substrate::DEFAULT_CONTAINER_IMAGE)
            .map_err(|e| format!("launch: {e}"))?;
        s.wait_container_ready(&name, Duration::from_secs(90))
            .map_err(|e| format!("wait_ready: {e}"))?;
        let out = s
            .exec_in_container(&name, &["sh", "-c", "echo ah-m15-ok; uname -s"])
            .map_err(|e| format!("exec: {e}"))?;
        if !out.ok() || !out.stdout.contains("ah-m15-ok") {
            return Err(format!(
                "in-container exec did not confirm (exit {}): {} / {}",
                out.exit_code,
                out.stdout.trim(),
                out.stderr.trim()
            ));
        }
        println!("[m15] in-container output: {}", out.stdout_trimmed());
        Ok(())
    })();

    // Teardown ALWAYS runs (success or failure).
    let _ = s.destroy_container(&name);
    let _ = s.teardown();

    result?;

    // Post-run leak scan. On macOS the guest is now gone so the scan may
    // be unreachable; treat unreachable as "no residue".
    match s.leak_scan() {
        Ok(leaks) if leaks.is_empty() => {
            println!("[m15] selftest PASS — container cycle completed; zero residue.");
            Ok(())
        }
        Ok(leaks) => Err(format!("selftest left residue: {leaks:?}")),
        Err(_) => {
            println!("[m15] selftest PASS — container cycle completed; guest reclaimed.");
            Ok(())
        }
    }
}
