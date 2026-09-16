// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prints this host's Agent Harbor device id (Executor-Enrollment.md §2.4.3).
//!
//! Two uses:
//!
//! * **Diagnostic.** `device_id_probe --state-dir "$XDG_STATE_HOME/agent-harbor"`
//!   prints the id the daemon will self-enroll with, plus the human-facing
//!   device name. The state directory is required rather than guessed here so
//!   this binary cannot disagree with the caller's state-directory policy.
//! * **Cross-process test fixture.** `tests/device_id.rs`'s
//!   `test_device_id_is_stable_across_processes` invokes this binary twice, in
//!   two genuinely independent OS processes, to prove the id survives process
//!   boundaries. Two calls inside one process would prove only that the
//!   function is deterministic; they would not catch an id that is really a
//!   per-process random value memoised in a `OnceLock`.
//!
//! The overrides exist so tests can inject a machine-id fixture, an OS user id,
//! and a temp state directory instead of reading real system locations.
//!
//! ```text
//! device_id_probe [--machine-id-file <path> | --no-machine-id]
//!                 [--os-user-id <id>] [--state-dir <dir>] [--device-name <name>]
//! ```

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use ah_device_id::{
    DEVICE_ID_FALLBACK_FILE, DeviceIdentity, MachineIdSource, os_user_id, resolve_device_name,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "device_id_probe: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut machine_id: Option<MachineIdSource> = None;
    let mut user: Option<String> = None;
    let mut state_dir: Option<PathBuf> = None;
    let mut device_name: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} requires a value"));
        match arg.as_str() {
            "--machine-id-file" => {
                machine_id = Some(MachineIdSource::File(PathBuf::from(value()?)))
            }
            "--no-machine-id" => machine_id = Some(MachineIdSource::Unavailable),
            "--os-user-id" => user = Some(value()?),
            "--state-dir" => state_dir = Some(PathBuf::from(value()?)),
            "--device-name" => device_name = Some(value()?),
            other => return Err(format!("unknown argument {other}")),
        }
    }

    let Some(state_dir) = state_dir else {
        return Err(
            "--state-dir is required (this binary deliberately has no ambient \
                    state-directory policy of its own; the caller owns that)"
                .to_string(),
        );
    };

    // With no overrides this is the real production path, so running the probe
    // bare is a truthful diagnostic rather than a lookalike.
    let identity = match (machine_id, user) {
        (None, None) => DeviceIdentity::for_host(&state_dir).map_err(|err| err.to_string())?,
        (machine_id, user) => {
            let user = match user {
                Some(user) => user,
                None => os_user_id().map_err(|err| err.to_string())?,
            };
            DeviceIdentity::new(
                machine_id.unwrap_or(MachineIdSource::Platform),
                user,
                state_dir.join(DEVICE_ID_FALLBACK_FILE),
            )
        }
    };
    let id = identity.resolve().map_err(|err| err.to_string())?;

    #[allow(clippy::disallowed_methods)]
    {
        println!("device-id={id}");
        println!(
            "device-name={}",
            resolve_device_name(device_name.as_deref())
        );
    }
    Ok(())
}
