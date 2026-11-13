// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tart SIP-off guest orchestration (milestone **M2** of the SIP-Off VM
//! Automation initiative,
//! `milestones/macOS-SIP-Off-VM-Automation.milestones.org`).
//!
//! This module turns a **pre-baked SIP-off base image** into a ready-to-use
//! ephemeral guest and reports its readiness through the M1 doctor
//! ([`crate::guest_readiness`]). The per-run flow is:
//!
//! 1. `tart clone <base> <ephemeral>` — a copy-on-write clone. The base image
//!    is **never** mutated in place.
//! 2. `tart run <ephemeral> --no-graphics` — boot the clone (background).
//! 3. Wait for the guest agent (`tart exec <ephemeral> /usr/bin/true`).
//! 4. Apply the in-guest config via `tart exec`:
//!    - `sudo nvram boot-args="amfi_get_out_of_my_way=0x1"`
//!    - `systemextensionsctl developer on`
//! 5. Probe the security posture via `tart exec`
//!    (`csrutil status`, `nvram boot-args`, `systemextensionsctl developer`)
//!    and feed the parsed outputs into [`es_client_ready`] for a single
//!    readiness verdict.
//! 6. Clean up (`tart stop` + `tart delete`) unless asked to keep the guest.
//!
//! The applied config (steps 4) only *takes effect* once the base is already
//! SIP-off (that bake is milestone M4); M2 merely performs and reports it.
//!
//! # Testability
//!
//! Every command execution goes through the [`CommandRunner`] seam. Production
//! uses [`SystemCommandRunner`] (shells out to `tart`); tests inject a mock that
//! returns canned outputs and records the exact argv. This lets the command
//! **assembly** (the exact `tart …` argv for every step) and the readiness
//! **aggregation** (mock probe outputs → verdict) be unit-tested with no real
//! `tart` and no VM. The pure assembly functions ([`clone_argv`],
//! [`set_boot_args_argv`], …) and [`aggregate_readiness`] build on any platform.

#![allow(clippy::disallowed_methods)] // orchestration logs progress; the CLI prints reports

use ah_process_output::ReliableOutput;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

use crate::error::{ProvisionError, Result};
use crate::guest_readiness::{
    AmfiState, DevMode, EsReadiness, Packaging, es_client_ready, parse_boot_args,
    parse_developer_mode, parse_sip_status,
};

/// The `tart` executable name (resolved on `$PATH`).
pub const TART: &str = "tart";

/// The AMFI-disabling boot-arg applied in-guest by [`SipOffOrchestrator`].
///
/// This is the canonical AMFI kill-switch from the strategy research; the M1
/// doctor recognizes it (and the two `amfi_allow_*` variants) as satisfying the
/// AMFI prerequisite for a `.systemextension` ES client.
pub const DEFAULT_AMFI_BOOT_ARGS: &str = "amfi_get_out_of_my_way=0x1";

// ---------------------------------------------------------------------------
// Command execution seam
// ---------------------------------------------------------------------------

/// The captured result of running a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Standard output, as a lossy UTF-8 string.
    pub stdout: String,
    /// Standard error, as a lossy UTF-8 string.
    pub stderr: String,
    /// The process exit code (`-1` when the process was killed by a signal / had
    /// no code).
    pub exit_code: i32,
}

impl CommandOutput {
    /// Construct a successful (`exit_code == 0`) output with the given stdout.
    pub fn success(stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: String::new(),
            exit_code: 0,
        }
    }

    /// Construct a failed output with the given exit code and stderr.
    pub fn failure(exit_code: i32, stderr: impl Into<String>) -> Self {
        Self {
            stdout: String::new(),
            stderr: stderr.into(),
            exit_code,
        }
    }

    /// Whether the command exited with status zero.
    pub fn is_success(&self) -> bool {
        self.exit_code == 0
    }

    /// The stdout if the command succeeded, otherwise the stderr.
    ///
    /// Several security-posture commands (notably `nvram boot-args` when the
    /// variable is unset) report their meaningful result on stderr with a
    /// non-zero exit code; the M1 parsers accept those stderr forms, so the
    /// doctor probes feed this combined view to them.
    pub fn effective_output(&self) -> &str {
        if self.is_success() && !self.stdout.trim().is_empty() {
            &self.stdout
        } else if !self.stderr.trim().is_empty() {
            &self.stderr
        } else {
            &self.stdout
        }
    }
}

/// The injectable command-execution seam.
///
/// Production shells out to `tart` via [`SystemCommandRunner`]; tests inject a
/// mock that records argv and returns canned outputs. The first element of
/// `argv` is the program; the remainder are its arguments.
pub trait CommandRunner {
    /// Run a command to completion and capture its output.
    fn run(&self, argv: &[String]) -> Result<CommandOutput>;

    /// Spawn a long-running background command (used for `tart run`, which
    /// blocks while the guest is up). Implementations must return promptly; the
    /// guest is later brought down via `tart stop` during cleanup.
    fn spawn(&self, argv: &[String]) -> Result<()>;
}

// ---------------------------------------------------------------------------
// Pure command assembly
// ---------------------------------------------------------------------------

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_string()).collect()
}

/// `tart clone <base> <ephemeral>` — a copy-on-write clone of the base image.
pub fn clone_argv(base: &str, ephemeral: &str) -> Vec<String> {
    argv(&[TART, "clone", base, ephemeral])
}

/// `tart run <ephemeral> --no-graphics` — boot the ephemeral clone headless.
pub fn boot_argv(ephemeral: &str) -> Vec<String> {
    argv(&[TART, "run", ephemeral, "--no-graphics"])
}

/// `tart exec <ephemeral> /usr/bin/true` — the guest-agent readiness probe.
pub fn guest_ready_argv(ephemeral: &str) -> Vec<String> {
    argv(&[TART, "exec", ephemeral, "/usr/bin/true"])
}

/// `tart exec <ephemeral> sudo nvram boot-args=<value>` — set the AMFI boot-arg.
pub fn set_boot_args_argv(ephemeral: &str, boot_args: &str) -> Vec<String> {
    argv(&[
        TART,
        "exec",
        ephemeral,
        "sudo",
        "nvram",
        &format!("boot-args={boot_args}"),
    ])
}

/// `tart exec <ephemeral> systemextensionsctl developer on` — enable dev mode.
pub fn enable_developer_mode_argv(ephemeral: &str) -> Vec<String> {
    argv(&[
        TART,
        "exec",
        ephemeral,
        "systemextensionsctl",
        "developer",
        "on",
    ])
}

/// `tart exec <ephemeral> csrutil status` — the SIP doctor probe.
pub fn probe_sip_argv(ephemeral: &str) -> Vec<String> {
    argv(&[TART, "exec", ephemeral, "csrutil", "status"])
}

/// `tart exec <ephemeral> nvram boot-args` — the AMFI doctor probe.
pub fn probe_boot_args_argv(ephemeral: &str) -> Vec<String> {
    argv(&[TART, "exec", ephemeral, "nvram", "boot-args"])
}

/// `tart exec <ephemeral> systemextensionsctl developer` — the dev-mode probe.
pub fn probe_developer_mode_argv(ephemeral: &str) -> Vec<String> {
    argv(&[TART, "exec", ephemeral, "systemextensionsctl", "developer"])
}

/// `tart stop <ephemeral>` — bring the guest down.
pub fn stop_argv(ephemeral: &str) -> Vec<String> {
    argv(&[TART, "stop", ephemeral])
}

/// `tart delete <ephemeral>` — remove the ephemeral clone.
pub fn delete_argv(ephemeral: &str) -> Vec<String> {
    argv(&[TART, "delete", ephemeral])
}

// ---------------------------------------------------------------------------
// Readiness report
// ---------------------------------------------------------------------------

/// The SIP portion of a [`ReadinessReport`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SipReport {
    /// Whether SIP is effectively disabled (the value `csrutil status` implies).
    pub disabled: bool,
    /// Whether `csrutil status` parsed at all (`false` for unrecognized output).
    pub parsed: bool,
    /// The raw `csrutil status` output, trimmed.
    pub raw: String,
}

/// The AMFI portion of a [`ReadinessReport`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AmfiReport {
    /// Whether at least one AMFI-disabling boot-arg is present and non-zero.
    pub disabling_flag_present: bool,
    /// `amfi_get_out_of_my_way`.
    pub get_out_of_my_way: bool,
    /// `amfi_allow_any_signature`.
    pub allow_any_signature: bool,
    /// `amfi_allow_unsigned_code`.
    pub allow_unsigned_code: bool,
    /// The raw `boot-args` value, or `null` when the variable is unset.
    pub raw_boot_args: Option<String>,
}

/// A record of one executed step's command and result, for machine consumption
/// and debugging.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    /// A short, stable identifier for the step (e.g. `"clone"`, `"probe-sip"`).
    pub step: String,
    /// The exact argv that was (or would be) run.
    pub command: Vec<String>,
    /// The process exit code.
    pub exit_code: i32,
    /// The trimmed stdout.
    pub stdout: String,
    /// The trimmed stderr.
    pub stderr: String,
}

/// The single machine-consumable readiness report for a SIP-off guest.
///
/// Mirrors the `doctor --json` convention (camelCase, serde-serializable) used
/// by `ah desktop doctor`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessReport {
    /// The base image that was cloned.
    pub base_image: String,
    /// The ephemeral clone name that was operated on.
    pub ephemeral_name: String,
    /// The ES-client packaging the readiness verdict was computed for.
    pub packaging: String,
    /// `"ready"` when every prerequisite is met, otherwise `"missing"`.
    pub verdict: String,
    /// Human-readable descriptions of each unmet prerequisite (empty when
    /// ready), in the M1 stable order (SIP, AMFI, developer mode).
    pub missing: Vec<String>,
    /// The parsed SIP posture.
    pub sip: SipReport,
    /// The parsed AMFI posture.
    pub amfi: AmfiReport,
    /// `"on"`, `"off"`, or `"indeterminate"` (the last covers the SIP-on refusal
    /// where the tool cannot report developer mode).
    pub developer_mode: String,
    /// Per-step command/output records (present when a live run produced them).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepRecord>,
}

impl ReadinessReport {
    /// Whether the verdict is `Ready`.
    pub fn is_ready(&self) -> bool {
        self.verdict == "ready"
    }
}

/// The stable string for a [`Packaging`] in reports.
pub fn packaging_str(packaging: Packaging) -> &'static str {
    match packaging {
        Packaging::Daemon => "daemon",
        Packaging::SystemExtension => "systemExtension",
    }
}

fn developer_mode_str(devmode: Option<DevMode>) -> &'static str {
    match devmode {
        Some(DevMode::On) => "on",
        Some(DevMode::Off) => "off",
        None => "indeterminate",
    }
}

/// Aggregate the three raw security-posture command outputs into a single
/// [`ReadinessReport`] via the M1 doctor.
///
/// This is the pure aggregation core: it parses `csrutil status` /
/// `nvram boot-args` / `systemextensionsctl developer` with the M1 parsers,
/// runs [`es_client_ready`], and packages the verdict. It never shells out and
/// builds on any platform, so the readiness decision is unit-testable from
/// fixtures with no `tart`.
pub fn aggregate_readiness(
    base_image: &str,
    ephemeral_name: &str,
    packaging: Packaging,
    sip_output: &str,
    boot_args_output: &str,
    developer_mode_output: &str,
) -> ReadinessReport {
    let sip_state = parse_sip_status(sip_output);
    let amfi: AmfiState = parse_boot_args(boot_args_output);
    let devmode = parse_developer_mode(developer_mode_output);

    // `es_client_ready` needs a concrete SipState; unrecognized SIP output is
    // treated as "not disabled" (Enabled) so it is reported as missing rather
    // than silently passing.
    let sip_for_decision = sip_state.clone().unwrap_or(crate::guest_readiness::SipState::Enabled);
    let verdict = es_client_ready(&sip_for_decision, &amfi, devmode, packaging);

    let (verdict_str, missing) = match verdict {
        EsReadiness::Ready => ("ready".to_string(), Vec::new()),
        EsReadiness::Missing(prereqs) => (
            "missing".to_string(),
            prereqs.iter().map(|p| p.to_string()).collect(),
        ),
    };

    let sip_disabled = sip_state.as_ref().map(|s| s.is_disabled()).unwrap_or(false);

    ReadinessReport {
        base_image: base_image.to_string(),
        ephemeral_name: ephemeral_name.to_string(),
        packaging: packaging_str(packaging).to_string(),
        verdict: verdict_str,
        missing,
        sip: SipReport {
            disabled: sip_disabled,
            parsed: sip_state.is_some(),
            raw: sip_output.trim().to_string(),
        },
        amfi: AmfiReport {
            disabling_flag_present: amfi.has_amfi_disabling_flag(),
            get_out_of_my_way: amfi.get_out_of_my_way,
            allow_any_signature: amfi.allow_any_signature,
            allow_unsigned_code: amfi.allow_unsigned_code,
            raw_boot_args: amfi.raw_boot_args.clone(),
        },
        developer_mode: developer_mode_str(devmode).to_string(),
        steps: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

/// Configuration for one SIP-off guest orchestration run.
#[derive(Debug, Clone)]
pub struct OrchestratorConfig {
    /// The pre-baked base image to clone (never mutated).
    pub base_image: String,
    /// The ephemeral clone name. Must differ from `base_image`.
    pub ephemeral_name: String,
    /// The ES-client packaging the readiness verdict is computed for.
    pub packaging: Packaging,
    /// The AMFI boot-arg to set in-guest.
    pub amfi_boot_args: String,
    /// Whether to `tart stop` + `tart delete` the ephemeral clone after probing.
    pub cleanup: bool,
    /// How many times to poll the guest-agent readiness probe before giving up.
    pub boot_ready_attempts: u32,
    /// Delay between readiness-probe attempts.
    pub boot_ready_delay: Duration,
}

impl OrchestratorConfig {
    /// Build a config for `base_image` and `packaging`, auto-generating a
    /// distinct ephemeral name (`<base>-sipoff-<short-uuid>`) and sensible
    /// live-run defaults.
    pub fn new(base_image: impl Into<String>, packaging: Packaging) -> Self {
        let base_image = base_image.into();
        let ephemeral_name = default_ephemeral_name(&base_image);
        Self {
            base_image,
            ephemeral_name,
            packaging,
            amfi_boot_args: DEFAULT_AMFI_BOOT_ARGS.to_string(),
            cleanup: true,
            boot_ready_attempts: 90,
            boot_ready_delay: Duration::from_secs(2),
        }
    }

    /// Override the ephemeral clone name.
    pub fn with_ephemeral_name(mut self, name: impl Into<String>) -> Self {
        self.ephemeral_name = name.into();
        self
    }

    /// Set whether to clean up the ephemeral clone after probing.
    pub fn with_cleanup(mut self, cleanup: bool) -> Self {
        self.cleanup = cleanup;
        self
    }
}

/// Generate a distinct ephemeral clone name for `base`.
///
/// The name is `<base>-sipoff-<8 hex chars>`; the random suffix guarantees a
/// distinct name per run so concurrent orchestrations never collide.
pub fn default_ephemeral_name(base: &str) -> String {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("{base}-sipoff-{}", &suffix[..8])
}

/// Orchestrates the clone → boot → apply → doctor flow for one SIP-off guest.
pub struct SipOffOrchestrator<R: CommandRunner> {
    runner: R,
    config: OrchestratorConfig,
}

impl<R: CommandRunner> SipOffOrchestrator<R> {
    /// Create an orchestrator over `runner` with `config`.
    pub fn new(runner: R, config: OrchestratorConfig) -> Self {
        Self { runner, config }
    }

    /// Validate the config's safety invariants.
    ///
    /// The critical invariant is that the ephemeral name differs from the base
    /// image, so the orchestration can never operate on (and thus never mutate)
    /// the base in place.
    fn guard(&self) -> Result<()> {
        if self.config.ephemeral_name.trim().is_empty() {
            return Err(ProvisionError::invalid_config(
                "ephemeral clone name must not be empty",
            ));
        }
        if self.config.base_image.trim().is_empty() {
            return Err(ProvisionError::invalid_config(
                "base image must not be empty",
            ));
        }
        if self.config.ephemeral_name == self.config.base_image {
            return Err(ProvisionError::invalid_config(format!(
                "refusing to operate on the base image in place: ephemeral name '{}' must differ from base '{}'",
                self.config.ephemeral_name, self.config.base_image
            )));
        }
        Ok(())
    }

    fn run_recorded(
        &self,
        step: &str,
        command: Vec<String>,
    ) -> Result<(CommandOutput, StepRecord)> {
        let output = self.runner.run(&command)?;
        let record = StepRecord {
            step: step.to_string(),
            command,
            exit_code: output.exit_code,
            stdout: output.stdout.trim().to_string(),
            stderr: output.stderr.trim().to_string(),
        };
        Ok((output, record))
    }

    /// Run the full flow and return the readiness report.
    ///
    /// On any failure after the clone, a best-effort cleanup (`tart stop` +
    /// `tart delete`) is still attempted when `cleanup` is enabled, so a failed
    /// run does not leak an ephemeral clone.
    pub fn run(&self) -> Result<ReadinessReport> {
        self.guard()?;
        let eph = self.config.ephemeral_name.clone();

        let mut steps: Vec<StepRecord> = Vec::new();

        // 1. Clone (CoW). Base image is never touched beyond a read.
        let (clone_out, clone_rec) =
            self.run_recorded("clone", clone_argv(&self.config.base_image, &eph))?;
        steps.push(clone_rec);
        if !clone_out.is_success() {
            return Err(ProvisionError::step_failed(
                "sipoff-clone",
                format!(
                    "tart clone {} {} failed (exit {}): {}",
                    self.config.base_image,
                    eph,
                    clone_out.exit_code,
                    clone_out.stderr.trim()
                ),
            ));
        }

        // From here on the clone exists; ensure cleanup on the way out.
        let result = self.run_after_clone(&eph, &mut steps);

        if self.config.cleanup {
            self.cleanup(&eph, &mut steps);
        }

        result.map(|mut report| {
            report.steps = steps;
            report
        })
    }

    /// The clone → boot → apply → probe portion, factored out so a failure can
    /// unwind into the cleanup path in [`Self::run`].
    fn run_after_clone(&self, eph: &str, steps: &mut Vec<StepRecord>) -> Result<ReadinessReport> {
        // 2. Boot the clone headless in the background.
        self.runner.spawn(&boot_argv(eph))?;
        steps.push(StepRecord {
            step: "boot".to_string(),
            command: boot_argv(eph),
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        });

        // 3. Wait for the guest agent to respond.
        self.wait_for_guest(eph, steps)?;

        // 4. Apply in-guest config (best-effort: these only take effect on a
        //    SIP-off base, and the doctor probes below report the real state).
        let (_set_out, set_rec) = self.run_recorded(
            "set-boot-args",
            set_boot_args_argv(eph, &self.config.amfi_boot_args),
        )?;
        steps.push(set_rec);
        let (_dev_out, dev_rec) =
            self.run_recorded("enable-developer-mode", enable_developer_mode_argv(eph))?;
        steps.push(dev_rec);

        // 5. Doctor probes.
        let (sip_out, sip_rec) = self.run_recorded("probe-sip", probe_sip_argv(eph))?;
        steps.push(sip_rec);
        let (boot_args_out, boot_args_rec) =
            self.run_recorded("probe-boot-args", probe_boot_args_argv(eph))?;
        steps.push(boot_args_rec);
        let (devmode_out, devmode_rec) =
            self.run_recorded("probe-developer-mode", probe_developer_mode_argv(eph))?;
        steps.push(devmode_rec);

        // 6. Aggregate into a single verdict.
        Ok(aggregate_readiness(
            &self.config.base_image,
            eph,
            self.config.packaging,
            sip_out.effective_output(),
            boot_args_out.effective_output(),
            devmode_out.effective_output(),
        ))
    }

    fn wait_for_guest(&self, eph: &str, steps: &mut Vec<StepRecord>) -> Result<()> {
        let attempts = self.config.boot_ready_attempts.max(1);
        let mut last: Option<CommandOutput> = None;
        for attempt in 0..attempts {
            if attempt > 0 {
                std::thread::sleep(self.config.boot_ready_delay);
            }
            let out = self.runner.run(&guest_ready_argv(eph))?;
            if out.is_success() {
                steps.push(StepRecord {
                    step: "wait-ready".to_string(),
                    command: guest_ready_argv(eph),
                    exit_code: out.exit_code,
                    stdout: out.stdout.trim().to_string(),
                    stderr: out.stderr.trim().to_string(),
                });
                return Ok(());
            }
            last = Some(out);
        }
        let detail = last
            .map(|o| format!("exit {}: {}", o.exit_code, o.stderr.trim()))
            .unwrap_or_else(|| "no attempts".to_string());
        Err(ProvisionError::step_failed(
            "sipoff-wait-ready",
            format!("guest agent on '{eph}' never responded after {attempts} attempts ({detail})"),
        ))
    }

    fn cleanup(&self, eph: &str, steps: &mut Vec<StepRecord>) {
        // Best-effort: log but never fail the run over cleanup.
        match self.run_recorded("stop", stop_argv(eph)) {
            Ok((_, rec)) => steps.push(rec),
            Err(e) => tracing::warn!("sipoff cleanup: tart stop {eph} failed: {e}"),
        }
        match self.run_recorded("delete", delete_argv(eph)) {
            Ok((_, rec)) => steps.push(rec),
            Err(e) => tracing::warn!("sipoff cleanup: tart delete {eph} failed: {e}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Production runner
// ---------------------------------------------------------------------------

/// The production [`CommandRunner`]: shells out to real executables via
/// [`std::process::Command`].
///
/// Background processes spawned via [`CommandRunner::spawn`] are tracked so they
/// are terminated when the runner is dropped, guarding against a leaked
/// `tart run` process if orchestration panics before cleanup.
#[derive(Default)]
pub struct SystemCommandRunner {
    children: Mutex<Vec<std::process::Child>>,
}

impl SystemCommandRunner {
    /// Create a new system command runner.
    pub fn new() -> Self {
        Self::default()
    }
}

impl CommandRunner for SystemCommandRunner {
    fn run(&self, argv: &[String]) -> Result<CommandOutput> {
        let (program, args) = argv.split_first().ok_or_else(|| {
            ProvisionError::invalid_config("command argv must have at least a program")
        })?;
        let output = std::process::Command::new(program).args(args).reliable_output()?;
        Ok(CommandOutput {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            exit_code: output.status.code().unwrap_or(-1),
        })
    }

    fn spawn(&self, argv: &[String]) -> Result<()> {
        let (program, args) = argv.split_first().ok_or_else(|| {
            ProvisionError::invalid_config("command argv must have at least a program")
        })?;
        let child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        self.children.lock().expect("children mutex poisoned").push(child);
        Ok(())
    }
}

impl Drop for SystemCommandRunner {
    fn drop(&mut self) {
        if let Ok(mut children) = self.children.lock() {
            for child in children.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // -------------------------------------------------------------------
    // Fixture provenance
    // -------------------------------------------------------------------
    // Reuses the M1 doctor's captured/constructed formats:
    //   * SIP_DISABLED / SIP_ENABLED — `csrutil status`
    //   * BOOT_ARGS_AMFI / BOOT_ARGS_UNSET — `nvram boot-args`
    //   * DEVMODE_ON / DEVMODE_OFF — `systemextensionsctl developer`
    const SIP_DISABLED: &str = "System Integrity Protection status: disabled.\n";
    const SIP_ENABLED: &str = "System Integrity Protection status: enabled.\n";
    const BOOT_ARGS_AMFI: &str = "boot-args\tamfi_get_out_of_my_way=0x1\n";
    const BOOT_ARGS_UNSET: &str =
        "nvram: Error getting variable - 'boot-args': (iokit/common) data was not found\n";
    const DEVMODE_ON: &str = "Developer mode is on\n";
    const DEVMODE_OFF: &str = "Developer mode is off\n";

    // ===================================================================
    // Command assembly — exact argv for every step
    // ===================================================================

    #[test]
    fn clone_argv_is_exact() {
        assert_eq!(
            clone_argv("ah-macos-sip-off", "ephemeral-1"),
            vec!["tart", "clone", "ah-macos-sip-off", "ephemeral-1"]
        );
    }

    #[test]
    fn boot_argv_is_headless() {
        assert_eq!(
            boot_argv("ephemeral-1"),
            vec!["tart", "run", "ephemeral-1", "--no-graphics"]
        );
    }

    #[test]
    fn guest_ready_argv_uses_true_probe() {
        assert_eq!(
            guest_ready_argv("ephemeral-1"),
            vec!["tart", "exec", "ephemeral-1", "/usr/bin/true"]
        );
    }

    #[test]
    fn set_boot_args_argv_is_exact_amfi_command() {
        // The canonical AMFI kill-switch, assembled as sudo nvram boot-args=...
        assert_eq!(
            set_boot_args_argv("ephemeral-1", DEFAULT_AMFI_BOOT_ARGS),
            vec![
                "tart",
                "exec",
                "ephemeral-1",
                "sudo",
                "nvram",
                "boot-args=amfi_get_out_of_my_way=0x1",
            ]
        );
    }

    #[test]
    fn enable_developer_mode_argv_is_exact() {
        assert_eq!(
            enable_developer_mode_argv("ephemeral-1"),
            vec![
                "tart",
                "exec",
                "ephemeral-1",
                "systemextensionsctl",
                "developer",
                "on",
            ]
        );
    }

    #[test]
    fn probe_argv_are_exact() {
        assert_eq!(
            probe_sip_argv("e"),
            vec!["tart", "exec", "e", "csrutil", "status"]
        );
        assert_eq!(
            probe_boot_args_argv("e"),
            vec!["tart", "exec", "e", "nvram", "boot-args"]
        );
        // The dev-mode probe queries (no trailing on/off), distinct from the
        // set command which appends "on".
        assert_eq!(
            probe_developer_mode_argv("e"),
            vec!["tart", "exec", "e", "systemextensionsctl", "developer"]
        );
    }

    #[test]
    fn cleanup_argv_are_exact() {
        assert_eq!(stop_argv("e"), vec!["tart", "stop", "e"]);
        assert_eq!(delete_argv("e"), vec!["tart", "delete", "e"]);
    }

    // ===================================================================
    // Readiness aggregation — mocked probe outputs → verdict
    // ===================================================================

    #[test]
    fn aggregate_daemon_ready_when_sip_disabled() {
        let report = aggregate_readiness(
            "base",
            "eph",
            Packaging::Daemon,
            SIP_DISABLED,
            BOOT_ARGS_UNSET,
            DEVMODE_OFF,
        );
        assert_eq!(report.verdict, "ready");
        assert!(report.is_ready());
        assert!(report.missing.is_empty());
        assert!(report.sip.disabled);
        assert_eq!(report.packaging, "daemon");
    }

    #[test]
    fn aggregate_daemon_missing_sip_when_enabled() {
        let report = aggregate_readiness(
            "base",
            "eph",
            Packaging::Daemon,
            SIP_ENABLED,
            BOOT_ARGS_AMFI,
            DEVMODE_ON,
        );
        assert_eq!(report.verdict, "missing");
        assert_eq!(report.missing.len(), 1);
        assert!(report.missing[0].contains("csrutil disable"));
        assert!(!report.sip.disabled);
    }

    #[test]
    fn aggregate_sysext_ready_when_all_satisfied() {
        let report = aggregate_readiness(
            "base",
            "eph",
            Packaging::SystemExtension,
            SIP_DISABLED,
            BOOT_ARGS_AMFI,
            DEVMODE_ON,
        );
        assert_eq!(report.verdict, "ready");
        assert_eq!(report.packaging, "systemExtension");
        assert!(report.amfi.disabling_flag_present);
        assert!(report.amfi.get_out_of_my_way);
        assert_eq!(report.developer_mode, "on");
    }

    #[test]
    fn aggregate_sysext_missing_all_when_nothing_satisfied() {
        let report = aggregate_readiness(
            "base",
            "eph",
            Packaging::SystemExtension,
            SIP_ENABLED,
            BOOT_ARGS_UNSET,
            // SIP-on refusal → developer mode indeterminate.
            "At this time, this tool cannot be used if System Integrity Protection is enabled.\n",
        );
        assert_eq!(report.verdict, "missing");
        assert_eq!(report.missing.len(), 3);
        assert_eq!(report.developer_mode, "indeterminate");
        assert!(report.missing[0].contains("csrutil disable"));
        assert!(report.missing[1].contains("amfi_get_out_of_my_way"));
        assert!(report.missing[2].contains("developer mode on"));
    }

    #[test]
    fn aggregate_treats_unparsed_sip_as_not_disabled() {
        let report = aggregate_readiness(
            "base",
            "eph",
            Packaging::Daemon,
            "totally unrelated text\n",
            BOOT_ARGS_UNSET,
            DEVMODE_OFF,
        );
        assert!(!report.sip.parsed);
        assert!(!report.sip.disabled);
        assert_eq!(report.verdict, "missing");
    }

    #[test]
    fn report_serializes_camel_case_json() {
        let report = aggregate_readiness(
            "base",
            "eph",
            Packaging::SystemExtension,
            SIP_DISABLED,
            BOOT_ARGS_AMFI,
            DEVMODE_ON,
        );
        let json = serde_json::to_string(&report).expect("serialize");
        assert!(json.contains("\"baseImage\":\"base\""));
        assert!(json.contains("\"ephemeralName\":\"eph\""));
        assert!(json.contains("\"verdict\":\"ready\""));
        assert!(json.contains("\"developerMode\":\"on\""));
        assert!(json.contains("\"disablingFlagPresent\":true"));
    }

    // ===================================================================
    // End-to-end orchestration against a recording mock (no real tart)
    // ===================================================================

    /// A mock runner that records every argv and returns canned outputs keyed
    /// by the security-posture command it recognizes.
    struct MockTart {
        recorded: RefCell<Vec<Vec<String>>>,
        spawned: RefCell<Vec<Vec<String>>>,
        sip: String,
        boot_args: String,
        devmode: String,
        clone_ok: bool,
    }

    impl MockTart {
        fn ready() -> Self {
            Self {
                recorded: RefCell::new(Vec::new()),
                spawned: RefCell::new(Vec::new()),
                sip: SIP_DISABLED.to_string(),
                boot_args: BOOT_ARGS_AMFI.to_string(),
                devmode: DEVMODE_ON.to_string(),
                clone_ok: true,
            }
        }
    }

    impl CommandRunner for MockTart {
        fn run(&self, argv: &[String]) -> Result<CommandOutput> {
            self.recorded.borrow_mut().push(argv.to_vec());
            let a: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
            let out = match a.as_slice() {
                ["tart", "clone", ..] => {
                    if self.clone_ok {
                        CommandOutput::success("")
                    } else {
                        CommandOutput::failure(1, "clone: source not found")
                    }
                }
                ["tart", "exec", _, "/usr/bin/true"] => CommandOutput::success(""),
                ["tart", "exec", _, "sudo", "nvram", ..] => CommandOutput::success(""),
                ["tart", "exec", _, "systemextensionsctl", "developer", "on"] => {
                    CommandOutput::success("Developer mode is now on")
                }
                ["tart", "exec", _, "csrutil", "status"] => {
                    CommandOutput::success(self.sip.clone())
                }
                ["tart", "exec", _, "nvram", "boot-args"] => {
                    // nvram-unset reports on stderr / non-zero, else stdout.
                    if self.boot_args.contains("data was not found") {
                        CommandOutput::failure(1, self.boot_args.clone())
                    } else {
                        CommandOutput::success(self.boot_args.clone())
                    }
                }
                ["tart", "exec", _, "systemextensionsctl", "developer"] => {
                    CommandOutput::success(self.devmode.clone())
                }
                ["tart", "stop", ..] | ["tart", "delete", ..] => CommandOutput::success(""),
                _ => CommandOutput::success(""),
            };
            Ok(out)
        }

        fn spawn(&self, argv: &[String]) -> Result<()> {
            self.spawned.borrow_mut().push(argv.to_vec());
            Ok(())
        }
    }

    fn fast_config(base: &str, eph: &str, packaging: Packaging) -> OrchestratorConfig {
        OrchestratorConfig {
            boot_ready_attempts: 1,
            boot_ready_delay: Duration::from_millis(0),
            ..OrchestratorConfig::new(base, packaging).with_ephemeral_name(eph)
        }
    }

    #[test]
    fn run_records_exact_command_sequence_and_reaches_ready() {
        let mock = MockTart::ready();
        let orch = SipOffOrchestrator::new(
            mock,
            fast_config("ah-macos-sip-off", "eph-xyz", Packaging::SystemExtension),
        );
        let report = orch.run().expect("orchestration succeeds");

        assert_eq!(report.verdict, "ready");
        assert!(report.is_ready());

        // Assert the exact recorded argv sequence (run + the single spawned boot
        // recorded in report.steps).
        let steps: Vec<&str> = report.steps.iter().map(|s| s.step.as_str()).collect();
        assert_eq!(
            steps,
            vec![
                "clone",
                "boot",
                "wait-ready",
                "set-boot-args",
                "enable-developer-mode",
                "probe-sip",
                "probe-boot-args",
                "probe-developer-mode",
                "stop",
                "delete",
            ]
        );

        // Exact argv of the load-bearing config + probe commands.
        let by_step = |name: &str| {
            report
                .steps
                .iter()
                .find(|s| s.step == name)
                .unwrap_or_else(|| panic!("missing step {name}"))
                .command
                .clone()
        };
        assert_eq!(
            by_step("clone"),
            vec!["tart", "clone", "ah-macos-sip-off", "eph-xyz"]
        );
        assert_eq!(
            by_step("boot"),
            vec!["tart", "run", "eph-xyz", "--no-graphics"]
        );
        assert_eq!(
            by_step("set-boot-args"),
            vec![
                "tart",
                "exec",
                "eph-xyz",
                "sudo",
                "nvram",
                "boot-args=amfi_get_out_of_my_way=0x1"
            ]
        );
        assert_eq!(
            by_step("enable-developer-mode"),
            vec![
                "tart",
                "exec",
                "eph-xyz",
                "systemextensionsctl",
                "developer",
                "on"
            ]
        );
        assert_eq!(
            by_step("probe-sip"),
            vec!["tart", "exec", "eph-xyz", "csrutil", "status"]
        );
        assert_eq!(by_step("delete"), vec!["tart", "delete", "eph-xyz"]);
    }

    #[test]
    fn run_sip_enabled_base_reports_missing_not_error() {
        let mut mock = MockTart::ready();
        mock.sip = SIP_ENABLED.to_string();
        mock.boot_args = BOOT_ARGS_UNSET.to_string();
        mock.devmode = DEVMODE_OFF.to_string();
        let orch =
            SipOffOrchestrator::new(mock, fast_config("base", "eph", Packaging::SystemExtension));
        let report = orch.run().expect("orchestration completes (state reported, not errored)");
        assert_eq!(report.verdict, "missing");
        assert!(report.missing.iter().any(|m| m.contains("csrutil disable")));
    }

    #[test]
    fn run_boot_args_unset_daemon_is_ready_on_sip_off_base() {
        // A Daemon needs only SIP off; nvram-unset (stderr) must not derail it.
        let mut mock = MockTart::ready();
        mock.boot_args = BOOT_ARGS_UNSET.to_string();
        let orch = SipOffOrchestrator::new(mock, fast_config("base", "eph", Packaging::Daemon));
        let report = orch.run().expect("orchestration succeeds");
        assert_eq!(report.verdict, "ready");
        assert_eq!(report.amfi.raw_boot_args, None);
    }

    #[test]
    fn run_cleanup_disabled_skips_stop_and_delete() {
        let mock = MockTart::ready();
        let config = OrchestratorConfig {
            cleanup: false,
            ..fast_config("base", "eph", Packaging::Daemon)
        };
        let orch = SipOffOrchestrator::new(mock, config);
        let report = orch.run().expect("orchestration succeeds");
        assert!(report.steps.iter().all(|s| s.step != "stop" && s.step != "delete"));
    }

    #[test]
    fn run_refuses_to_operate_on_base_in_place() {
        let mock = MockTart::ready();
        let config = fast_config("same-name", "same-name", Packaging::Daemon);
        let orch = SipOffOrchestrator::new(mock, config);
        let err = orch.run().expect_err("must refuse base == ephemeral");
        assert!(err.to_string().contains("must differ from base"));
    }

    #[test]
    fn run_clone_failure_is_surfaced_and_no_probes_run() {
        let mut mock = MockTart::ready();
        mock.clone_ok = false;
        let orch = SipOffOrchestrator::new(mock, fast_config("base", "eph", Packaging::Daemon));
        let err = orch.run().expect_err("clone failure must surface");
        assert!(err.to_string().contains("tart clone"));
    }

    #[test]
    fn default_ephemeral_name_is_distinct_and_prefixed() {
        let a = default_ephemeral_name("ah-macos-sip-off");
        let b = default_ephemeral_name("ah-macos-sip-off");
        assert!(a.starts_with("ah-macos-sip-off-sipoff-"));
        assert_ne!(a, b, "ephemeral names must be distinct per run");
    }
}
