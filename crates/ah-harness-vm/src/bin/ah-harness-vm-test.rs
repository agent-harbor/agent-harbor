// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// reason: this is a CLI binary entrypoint; println!/eprintln! to the
// operator's terminal is the intended output channel, not structured
// logging. See specs/Public/Logging-Guidelines.md.
#![allow(clippy::disallowed_methods)]

//! `ah-harness-vm-test` — entry point invoked by the M36 Justfile
//! target `just test-in-vm`.
//!
//! This binary is intentionally small: it parses CLI args, validates
//! the test-isolation plan, and dispatches to a backend. The backend
//! defaults to the in-memory [`MockLifecycle`] when no live VM
//! infrastructure is available (e.g. when the M34 NixOS guest image
//! hasn't been realised yet on the host) so the M36 Justfile target
//! itself + its smoke tests can run end-to-end on a developer laptop
//! without a live VM.
//!
//! # Why not put this in `crates/ah-cli`?
//!
//! The `ah` CLI is the user-facing surface and brings in the entire AH
//! workspace as a dependency closure. The test-isolation entry point
//! needs to remain consumable by `just test-in-vm` *even when the
//! workspace has a half-broken state* (e.g. while iterating on a
//! refactor that doesn't compile yet for unrelated crates). Keeping
//! the binary scoped to `ah-harness-vm` means `cargo build -p
//! ah-harness-vm --bin ah-harness-vm-test` succeeds regardless of
//! sibling crates' state.

use ah_harness_vm::test_isolation::mock::MockLifecycle;
use ah_harness_vm::test_isolation::{
    HostFsExposure, ResourceCaps, TestIsolationConfig, TestIsolationPlan, run_test_isolation,
};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
ah-harness-vm-test — drive the M35 test-isolation harness

USAGE:
    ah-harness-vm-test test-in-vm [OPTIONS] [CRATE]

OPTIONS:
    --workspace <PATH>   Host AH workspace path (default: current dir)
    --junit <PATH>       Host destination for guest JUnit XML
    --vcpus <N>          Override vCPU cap (must be <= M34 ceiling)
    --ram-mib <N>        Override RAM cap in MiB
    --disk-gib <N>       Override disk cap in GiB
    --backend <NAME>     Backend to use: 'mock' (default) | 'tart' | 'libvirt'
    --dry-run            Validate the plan + print it; do not invoke backend
    --help               Print this help

ARGS:
    [CRATE]              Single-crate selector (e.g. 'agentfs'); omit to run --workspace

SAFETY:
    This binary REFUSES to run if the configured HostFsExposure is SharedWritable.
    See M35's safety contract — the campaign exists specifically to prevent the
    host from being touched by the AH test suite.
";

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        eprintln!("{HELP}");
        return ExitCode::SUCCESS;
    }

    let subcommand = args.first().map(String::as_str).unwrap_or("");
    if subcommand != "test-in-vm" {
        eprintln!("unknown subcommand: {subcommand:?}\n\n{HELP}");
        return ExitCode::from(2);
    }

    let rest = &args[1..];
    let parsed = match parse_test_in_vm_args(rest) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("argument parse error: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };

    // Build the config from parsed args.
    let mut config = TestIsolationConfig::new(parsed.workspace);
    if let Some(junit) = parsed.junit_output {
        config.host_junit_output = junit;
    }
    config.crate_selector = parsed.crate_selector;
    config.caps = ResourceCaps::new(
        parsed.vcpus.unwrap_or(config.caps.vcpus),
        parsed.ram_mib.unwrap_or(config.caps.ram_mib),
        parsed.disk_gib.unwrap_or(config.caps.disk_gib),
    );
    // Force MutagenOnly host-fs exposure at the binary surface — the
    // CLI has no flag to opt into writable host shares. The library
    // exposes the variant so explicit programmatic use (e.g. an
    // operator running a one-off debug session through code, with the
    // safety guard explicitly disabled at the type level) can request
    // it, but the production driver path always picks the safe mode.
    config.host_fs = HostFsExposure::MutagenOnly;

    let plan = match TestIsolationPlan::validate(config) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("test-isolation plan rejected: {e}");
            return ExitCode::from(3);
        }
    };

    if parsed.dry_run {
        println!("DRY RUN — test-isolation plan validated, backend skipped");
        println!("  vm-name: {}", plan.vm_name());
        println!("  workspace: {}", plan.config().host_workspace.display());
        println!(
            "  guest-cmd: {}",
            shell_join(&plan.config().guest_test_command())
        );
        println!(
            "  caps: vcpus={} ram_mib={} disk_gib={}",
            plan.config().caps.vcpus,
            plan.config().caps.ram_mib,
            plan.config().caps.disk_gib,
        );
        return ExitCode::SUCCESS;
    }

    match parsed.backend.as_str() {
        "mock" => {
            let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("failed to build tokio runtime: {e}");
                    return ExitCode::from(4);
                }
            };
            let hooks = MockLifecycle::passing();
            let outcome = match runtime.block_on(run_test_isolation(plan, &hooks)) {
                Ok(o) => o,
                Err(e) => {
                    eprintln!("test-isolation run failed: {e}");
                    return ExitCode::from(5);
                }
            };
            print_outcome(&outcome);
            if let Some(summary) = &outcome.summary {
                if summary.is_pass() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            } else {
                eprintln!("warning: no JUnit summary was captured");
                ExitCode::from(1)
            }
        }
        "tart" | "libvirt" => {
            eprintln!(
                "backend {:?} requires the M34 NixOS guest image. \
                 See nixos-modules/vm-images/nixos-ah-test-guest/README.md for \
                 the operator steps. Falling back to the mock backend would \
                 give a misleading PASS, so this binary refuses to proceed.",
                parsed.backend
            );
            ExitCode::from(6)
        }
        other => {
            eprintln!("unknown backend: {other:?}");
            ExitCode::from(2)
        }
    }
}

#[derive(Debug)]
struct ParsedArgs {
    workspace: PathBuf,
    junit_output: Option<PathBuf>,
    crate_selector: Option<String>,
    vcpus: Option<u32>,
    ram_mib: Option<u32>,
    disk_gib: Option<u32>,
    backend: String,
    dry_run: bool,
}

fn parse_test_in_vm_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut workspace: Option<PathBuf> = None;
    let mut junit: Option<PathBuf> = None;
    let mut vcpus: Option<u32> = None;
    let mut ram_mib: Option<u32> = None;
    let mut disk_gib: Option<u32> = None;
    let mut backend = "mock".to_string();
    let mut dry_run = false;
    let mut crate_selector: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--workspace" => {
                i += 1;
                workspace = Some(PathBuf::from(
                    args.get(i).ok_or("--workspace needs a value")?,
                ));
            }
            "--junit" => {
                i += 1;
                junit = Some(PathBuf::from(args.get(i).ok_or("--junit needs a value")?));
            }
            "--vcpus" => {
                i += 1;
                vcpus = Some(
                    args.get(i)
                        .ok_or("--vcpus needs a value")?
                        .parse()
                        .map_err(|e| format!("--vcpus not an integer: {e}"))?,
                );
            }
            "--ram-mib" => {
                i += 1;
                ram_mib = Some(
                    args.get(i)
                        .ok_or("--ram-mib needs a value")?
                        .parse()
                        .map_err(|e| format!("--ram-mib not an integer: {e}"))?,
                );
            }
            "--disk-gib" => {
                i += 1;
                disk_gib = Some(
                    args.get(i)
                        .ok_or("--disk-gib needs a value")?
                        .parse()
                        .map_err(|e| format!("--disk-gib not an integer: {e}"))?,
                );
            }
            "--backend" => {
                i += 1;
                backend = args.get(i).ok_or("--backend needs a value")?.clone();
            }
            "--dry-run" => {
                dry_run = true;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown flag: {other}"));
            }
            other => {
                if crate_selector.is_some() {
                    return Err(format!("unexpected positional arg: {other}"));
                }
                crate_selector = Some(other.to_string());
            }
        }
        i += 1;
    }

    let workspace = workspace
        .or_else(|| std::env::current_dir().ok())
        .ok_or("could not determine workspace path")?;

    Ok(ParsedArgs {
        workspace,
        junit_output: junit,
        crate_selector,
        vcpus,
        ram_mib,
        disk_gib,
        backend,
        dry_run,
    })
}

fn print_outcome(outcome: &ah_harness_vm::test_isolation::TestIsolationOutcome) {
    eprintln!("--- test-isolation lifecycle ---");
    for (stage, dur) in &outcome.stages {
        eprintln!("  {:>22}  {:.3}s", stage.label(), dur.as_secs_f64());
    }
    if let Some(path) = &outcome.host_junit_path {
        eprintln!("junit-xml: {}", path.display());
    }
    if let Some(summary) = &outcome.summary {
        println!(
            "test result: total={} passed={} failed={} skipped={}",
            summary.total, summary.passed, summary.failed, summary.skipped
        );
    } else {
        println!("test result: (no summary captured)");
    }
}

fn shell_join(parts: &[String]) -> String {
    parts
        .iter()
        .map(|p| {
            if p.contains(' ') || p.contains('\'') {
                format!("'{}'", p.replace('\'', "'\\''"))
            } else {
                p.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
