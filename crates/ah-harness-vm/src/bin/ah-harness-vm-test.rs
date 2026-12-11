// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// reason: this is a CLI binary entrypoint; println!/eprintln! to the
// operator's terminal is the intended output channel, not structured
// logging. See specs/Logging-Guidelines.md.
#![allow(clippy::disallowed_methods)]

//! `ah-harness-vm-test` — entry point invoked by the M36 Justfile
//! target `just test-in-vm`.
//!
//! This binary is intentionally small: it parses CLI args, validates
//! the test-isolation plan, and dispatches to a backend. The in-memory
//! [`MockLifecycle`] is available only as an explicit harness smoke
//! test; it must never be the implicit `just test-in-vm` fallback
//! because its passing JUnit XML does not prove the AH suite ran in a
//! guest VM.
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

use ah_harness_vm::test_isolation::local_vm::{
    LocalVmLifecycle, LocalVmLifecycleConfig, default_vm_package_for_host,
};
use ah_harness_vm::test_isolation::mock::MockLifecycle;
use ah_harness_vm::test_isolation::{
    HostFsExposure, ResourceCaps, TestIsolationConfig, TestIsolationPlan,
    run_test_isolation_until_cancelled,
};
use ah_logging::{CliLogLevel, CliLoggingArgs};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
ah-harness-vm-test — drive the M35 test-isolation harness

USAGE:
    ah-harness-vm-test test-in-vm [OPTIONS] [CRATE] [-- NEXTEST_ARGS...]

OPTIONS:
    --workspace <PATH>   Host AH workspace path (default: current dir)
    --junit <PATH>       Host destination for guest JUnit XML
    --vcpus <N>          Override vCPU cap (must be <= M34 ceiling)
    --ram-mib <N>        Override RAM cap in MiB
    --disk-gib <N>       Virtual disk GiB (full suite: measured default/min/max 320)
    --backend <NAME>     Backend to use: 'mock' | 'tart' | 'libvirt'
    --vm-package <NAME>  Nix flake VM package for --backend libvirt
    --guest-closure <STORE_PATH>
                         Copy this Nix store path's closure into the guest before
                         the tests (repeatable); listed to the tests, colon-separated,
                         in AH_TEST_IN_VM_GUEST_CLOSURES
    --collect-artifact <GUEST_PATH>
                         Copy this guest file or directory back after the tests
                         (repeatable; relative to the guest workspace unless absolute)
    --artifacts-dir <PATH>
                         Host directory for collected artifacts (default: artifacts/
                         next to --junit); each run gets a <vm-name>/ subdirectory
    --stage-timeout-mins <N>
                         Per-stage timeout in minutes (default: 30). A cold-cache
                         guest build of a large test target plus a long test can
                         exceed the default, and the harness then reports
                         `ssh command timed out`; raise it for such a run rather
                         than reading the timeout as a test failure
    --safety-nonce <HEX> Per-run nonce for the guest safety marker (default: random);
                         written root-owned to /run/ah-test-in-vm/safety-nonce and
                         exported as AH_TEST_IN_VM_SAFETY_NONCE
    --allow-mock-smoke   Permit --backend mock as a harness smoke test only
    --dry-run            Validate the plan + print it; do not invoke backend
    --log-level <LEVEL>  Log verbosity: error, warn, info, debug or trace (default: info)
    --log-format <FMT>   Log format: plaintext or json (default: plaintext)
    --log-dir <PATH>     Directory for the log file
    --log-file <PATH>    Log into this file instead of stderr
    --help               Print this help

ARGS:
    [CRATE]              Single-crate selector (e.g. 'agentharborfs'); omit to run --workspace
    [NEXTEST_ARGS...]     Structured cargo-nextest argv after `--` (e.g. --features fuse)
                         Package selection and output/profile overrides are rejected

SAFETY:
    This binary REFUSES to run if the configured HostFsExposure is SharedWritable.
    See M35's safety contract — the campaign exists specifically to prevent the
    host from being touched by the AH test suite.
    Writable qcow2 layers live under <workspace>/target/test-in-vm/runtime by
    default. Set AH_TEST_IN_VM_RUNTIME_ROOT to place them on another filesystem;
    the host expected-growth + reserve check runs there before VM preparation.
";

fn main() -> ExitCode {
    // Through ah_logging, so that every record passes its credential-scrubbing
    // writer (specs/Logging-Guidelines.md § "Implementation Requirements").
    // The command line is read by hand, so the `--log-*` flags are split off
    // first, from before or after `test-in-vm`: the Just recipes append the
    // caller's arguments after it.
    let (logging, argv) = match CliLoggingArgs::split_from(std::env::args()) {
        Ok(split) => split,
        Err(err) => err.exit(),
    };
    let _logging_guard =
        match logging.init_with_default_level("ah-harness-vm-test", false, CliLogLevel::Info) {
            Ok(guard) => guard,
            Err(err) => {
                eprintln!("cannot initialise logging: {err:#}");
                return ExitCode::FAILURE;
            }
        };

    let args: Vec<String> = argv.into_iter().skip(1).collect();

    let harness_args_end = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    if args.is_empty() || args[..harness_args_end].iter().any(|arg| arg == "--help" || arg == "-h")
    {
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
    tracing::debug!(
        workspace = %parsed.workspace.display(),
        junit = ?parsed.junit_output,
        crate_selector = ?parsed.crate_selector,
        backend = ?parsed.backend,
        nextest_args = ?parsed.nextest_args,
        "test-in-vm arguments"
    );

    // Build the config from parsed args.
    let mut config = TestIsolationConfig::new(parsed.workspace);
    if let Some(junit) = parsed.junit_output {
        config.host_junit_output = junit;
    }
    config.crate_selector = parsed.crate_selector;
    config.nextest_args = parsed.nextest_args;
    config.caps = ResourceCaps::new(
        parsed.vcpus.unwrap_or(config.caps.vcpus),
        parsed.ram_mib.unwrap_or(config.caps.ram_mib),
        parsed.disk_gib.unwrap_or(config.caps.disk_gib),
    );
    if let Some(nonce) = parsed.safety_nonce {
        config.safety_nonce = nonce;
    }
    if let Some(minutes) = parsed.stage_timeout_mins {
        config.default_timeout = std::time::Duration::from_secs(u64::from(minutes) * 60);
    }
    config.guest_closures = parsed.guest_closures;
    config.guest_artifacts = parsed.guest_artifacts;
    config.host_artifacts_dir = parsed.artifacts_dir;
    // Force the legacy-named MutagenOnly isolated-copy mode at the binary
    // surface. The CLI has no flag to opt into writable host shares. The library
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
        println!(
            "  stage-timeout: {}s",
            plan.config().default_timeout.as_secs()
        );
        // Only a prefix: enough to correlate with the guest log.
        println!("  safety-nonce: {}...", &plan.config().safety_nonce[..8]);
        for closure in &plan.config().guest_closures {
            println!("  guest-closure: {}", closure.display());
        }
        for artifact in &plan.config().guest_artifacts {
            println!(
                "  collect-artifact: {} -> {}",
                plan.config().guest_artifact_path(artifact).display(),
                plan.config().artifacts_dir().join(plan.vm_name()).display()
            );
        }
        return ExitCode::SUCCESS;
    }

    match parsed.backend.as_deref() {
        None => {
            eprintln!(
                "no test-in-vm backend configured.\n\
                 `just test-in-vm` must run the AH suite in a real guest VM; \
                 the mock backend is only a harness smoke test and is not \
                 full-suite verification.\n\
                 Remediation: set AH_TEST_IN_VM_BACKEND=tart or \
                 AH_TEST_IN_VM_BACKEND=libvirt once that backend is wired on \
                 this host. For a smoke test only, run `just test-in-vm-smoke` \
                 or pass --backend mock --allow-mock-smoke."
            );
            ExitCode::from(6)
        }
        Some("mock") => {
            if !parsed.allow_mock_smoke && !env_flag_enabled("AH_TEST_IN_VM_ALLOW_MOCK") {
                eprintln!(
                    "refusing to run the mock backend without an explicit \
                     smoke-test opt-in.\n\
                     Mock mode exercises the harness orchestrator only; it \
                     does not run the AH suite and its passing JUnit XML must \
                     not be counted as full-suite verification.\n\
                     Remediation: run `just test-in-vm-smoke`, set \
                     AH_TEST_IN_VM_ALLOW_MOCK=1, or pass --allow-mock-smoke \
                     with --backend mock."
                );
                return ExitCode::from(7);
            }
            eprintln!(
                "MOCK SMOKE ONLY: exercising the test-isolation harness; \
                 this is not AH full-suite verification."
            );
            let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("failed to build tokio runtime: {e}");
                    return ExitCode::from(4);
                }
            };
            let hooks = MockLifecycle::passing();
            let outcome = match runtime.block_on(run_test_isolation_until_cancelled(
                plan,
                &hooks,
                ctrl_c_signal(),
            )) {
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
        Some("libvirt") => {
            let vm_package =
                match parsed.vm_package.or_else(|| std::env::var("AH_TEST_IN_VM_PACKAGE").ok()) {
                    Some(package) => package,
                    None => match default_vm_package_for_host() {
                        Ok(package) => package.to_string(),
                        Err(e) => {
                            eprintln!("{e}");
                            return ExitCode::from(6);
                        }
                    },
                };
            eprintln!(
                "using local QEMU VM backend (requested as libvirt) with package {vm_package:?}; \
                 override with AH_TEST_IN_VM_PACKAGE or --vm-package. \
                 See nix/vm-recipes/ah-test-guest/README.md for operator notes."
            );
            let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("failed to build tokio runtime: {e}");
                    return ExitCode::from(4);
                }
            };
            let hooks = LocalVmLifecycle::new(LocalVmLifecycleConfig::with_package(vm_package));
            let outcome = match runtime.block_on(run_test_isolation_until_cancelled(
                plan,
                &hooks,
                ctrl_c_signal(),
            )) {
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
        Some("tart") => {
            eprintln!(
                "backend {:?} is not wired in this binary yet. \
                 On Linux, use AH_TEST_IN_VM_BACKEND=libvirt for the local \
                 QEMU VM recipe path. See nix/vm-recipes/ah-test-guest/README.md \
                 for the operator steps. Falling back to the mock backend would \
                 give a misleading PASS, so this binary refuses to proceed.",
                parsed.backend.as_deref().unwrap_or("<unset>")
            );
            ExitCode::from(6)
        }
        Some(other) => {
            eprintln!("unknown backend: {other:?}");
            ExitCode::from(2)
        }
    }
}

async fn ctrl_c_signal() {
    if let Err(e) = tokio::signal::ctrl_c().await {
        eprintln!("failed to install Ctrl-C handler; cancelling test-in-vm run: {e}");
    }
}

#[derive(Debug)]
struct ParsedArgs {
    workspace: PathBuf,
    junit_output: Option<PathBuf>,
    crate_selector: Option<String>,
    nextest_args: Vec<String>,
    vcpus: Option<u32>,
    ram_mib: Option<u32>,
    disk_gib: Option<u32>,
    backend: Option<String>,
    vm_package: Option<String>,
    safety_nonce: Option<String>,
    /// Per-stage timeout in minutes, overriding
    /// [`TestIsolationConfig::default_timeout`]'s 30.
    stage_timeout_mins: Option<u32>,
    guest_closures: Vec<PathBuf>,
    guest_artifacts: Vec<PathBuf>,
    artifacts_dir: Option<PathBuf>,
    allow_mock_smoke: bool,
    dry_run: bool,
}

fn parse_test_in_vm_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut workspace: Option<PathBuf> = None;
    let mut junit: Option<PathBuf> = None;
    let mut vcpus: Option<u32> = None;
    let mut ram_mib: Option<u32> = None;
    let mut disk_gib: Option<u32> = None;
    let mut backend: Option<String> = None;
    let mut vm_package: Option<String> = None;
    let mut safety_nonce: Option<String> = None;
    let mut stage_timeout_mins: Option<u32> = None;
    let mut guest_closures = Vec::new();
    let mut guest_artifacts = Vec::new();
    let mut artifacts_dir: Option<PathBuf> = None;
    let mut allow_mock_smoke = false;
    let mut dry_run = false;
    let mut crate_selector: Option<String> = None;
    let mut nextest_args = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                nextest_args.extend(args[i + 1..].iter().cloned());
                if nextest_args.is_empty() {
                    return Err(
                        "`--` must be followed by at least one nextest argument".to_string()
                    );
                }
                break;
            }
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
                backend = Some(args.get(i).ok_or("--backend needs a value")?.clone());
            }
            "--vm-package" => {
                i += 1;
                vm_package = Some(args.get(i).ok_or("--vm-package needs a value")?.clone());
            }
            "--safety-nonce" => {
                i += 1;
                safety_nonce = Some(args.get(i).ok_or("--safety-nonce needs a value")?.clone());
            }
            "--stage-timeout-mins" => {
                i += 1;
                let minutes: u32 = args
                    .get(i)
                    .ok_or("--stage-timeout-mins needs a value")?
                    .parse()
                    .map_err(|e| format!("--stage-timeout-mins not an integer: {e}"))?;
                if minutes == 0 {
                    return Err("--stage-timeout-mins must be at least 1".to_string());
                }
                stage_timeout_mins = Some(minutes);
            }
            "--guest-closure" => {
                i += 1;
                guest_closures.push(PathBuf::from(
                    args.get(i).ok_or("--guest-closure needs a value")?,
                ));
            }
            "--collect-artifact" => {
                i += 1;
                guest_artifacts.push(PathBuf::from(
                    args.get(i).ok_or("--collect-artifact needs a value")?,
                ));
            }
            "--artifacts-dir" => {
                i += 1;
                artifacts_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--artifacts-dir needs a value")?,
                ));
            }
            "--allow-mock-smoke" => {
                allow_mock_smoke = true;
            }
            "--dry-run" => {
                dry_run = true;
            }
            other if other.starts_with("--") => {
                return Err(format!(
                    "unknown harness flag: {other}; pass cargo-nextest arguments after `--`"
                ));
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown harness flag: {other}; pass cargo-nextest arguments after `--`"
                ));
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
        nextest_args,
        vcpus,
        ram_mib,
        disk_gib,
        backend,
        vm_package,
        safety_nonce,
        stage_timeout_mins,
        guest_closures,
        guest_artifacts,
        artifacts_dir,
        allow_mock_smoke,
        dry_run,
    })
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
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
        .map(|part| format!("'{}'", part.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ")
}
