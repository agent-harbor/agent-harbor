// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Strict E2E orchestration for production `ah sandbox` cgroups.
//!
//! Unix-only body of the `test_orchestrator` binary; see
//! `test_orchestrator.rs` for the platform dispatch and why the boundary is
//! declared here rather than left implicit. The Linux-only *runtime* refusal
//! in [`run`] is unchanged.

use ah_process_output::ReliableOutput;
use cgroup_enforcement_tests::{
    OwnedProcessGroup, SAFETY_CEILING_EXIT_CODE, TerminationPolicy, TestLog,
    isolate_irrelevant_instrumentation, parse_unified_cgroup_path, process_cgroup_path,
    process_group_exists, read_control, read_keyed_u64, validate_ah_child_path,
};
use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DELEGATED_SCOPE_ENV: &str = "AH_INTERNAL_CGROUP_DELEGATED_SCOPE";
const TRANSPORT_ENV: &str = "AH_CGROUP_E2E_TRANSPORT";
const TRANSPORT_VALUE: &str = "environment with spaces $literal %specifier";
const TRANSPORT_ARGUMENT: &str = "argument with spaces $literal %specifier";
const SETUP_TIMEOUT: Duration = Duration::from_secs(8);
const CASE_TIMEOUT: Duration = Duration::from_secs(15);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

const AH_PIDS_MAX: u64 = 32;
const AH_MEMORY_HIGH: u64 = 192 * 1024 * 1024;
const AH_MEMORY_MAX: u64 = 192 * 1024 * 1024;
const AH_CPU_MAX: &str = "20000 100000";

// Independent systemd safety envelope for abusive cases. These values are
// deliberately looser than AH's child limits and the helpers remain bounded
// even if neither layer works.
const OUTER_PIDS_MAX: u64 = 256;
const OUTER_MEMORY_HIGH: u64 = 384 * 1024 * 1024;
const OUTER_MEMORY_MAX: u64 = 512 * 1024 * 1024;
const OUTER_CPU_MAX: &str = "80000 100000";

static UNIT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
enum Pressure {
    Pids,
    Memory,
    Cpu,
}

impl Pressure {
    fn name(self) -> &'static str {
        match self {
            Self::Pids => "pids",
            Self::Memory => "memory",
            Self::Cpu => "cpu",
        }
    }

    fn helper(self, binaries: &Binaries) -> &Path {
        match self {
            Self::Pids => &binaries.fork_bomb,
            Self::Memory => &binaries.memory_hog,
            Self::Cpu => &binaries.cpu_burner,
        }
    }
}

struct Binaries {
    ah: PathBuf,
    probe: PathBuf,
    fork_bomb: PathBuf,
    memory_hog: PathBuf,
    cpu_burner: PathBuf,
}

#[derive(Debug)]
struct ProbeReport {
    relative_cgroup: PathBuf,
    working_directory: PathBuf,
    marker_present: bool,
    transport_argument: Option<String>,
    transport_environment: Option<String>,
}

/// Entry point invoked by `test_orchestrator.rs`'s `#[cfg(unix)]` arm.
pub(crate) fn run_all_cases() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "cgroup enforcement E2E failed: {error}"
            );
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("cgroup enforcement E2E is Linux-only".to_string());
    }
    let interrupted = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register(signal, Arc::clone(&interrupted))
            .map_err(|error| format!("failed to install signal handler: {error}"))?;
    }
    let binaries = Binaries::discover()?;

    logged_case("production-auto-delegation", |log| {
        run_auto_delegation(&binaries, &interrupted, log)
    })?;
    logged_case("production-signal-cleanup", |log| {
        run_signal_cleanup(&binaries, &interrupted, log)
    })?;
    logged_case("invalid-delegation-fails-closed", |log| {
        run_invalid_delegation(&binaries, &interrupted, log)
    })?;
    logged_case("populated-delegation-is-not-migrated", |log| {
        run_populated_delegation(&binaries, &interrupted, log)
    })?;
    for pressure in [Pressure::Pids, Pressure::Memory, Pressure::Cpu] {
        logged_case(
            &format!("production-{}-enforcement", pressure.name()),
            |log| run_pressure_case(pressure, &binaries, &interrupted, log),
        )?;
    }
    Ok(())
}

impl Binaries {
    fn discover() -> Result<Self, String> {
        let current = std::env::current_exe()
            .map_err(|error| format!("failed to resolve orchestrator: {error}"))?;
        let directory = current
            .parent()
            .ok_or_else(|| format!("orchestrator {} has no parent", current.display()))?;
        let binaries = Self {
            ah: directory.join("ah"),
            probe: directory.join("cgroup_probe"),
            fork_bomb: directory.join("fork_bomb"),
            memory_hog: directory.join("memory_hog"),
            cpu_burner: directory.join("cpu_burner"),
        };
        for (name, path) in [
            ("ah", &binaries.ah),
            ("cgroup_probe", &binaries.probe),
            ("fork_bomb", &binaries.fork_bomb),
            ("memory_hog", &binaries.memory_hog),
            ("cpu_burner", &binaries.cpu_burner),
        ] {
            if !path.metadata().is_ok_and(|metadata| metadata.is_file()) {
                return Err(format!(
                    "required {name} binary {} is unavailable",
                    path.display()
                ));
            }
        }
        Ok(binaries)
    }
}

fn logged_case(
    name: &str,
    case: impl FnOnce(&mut TestLog) -> Result<(), String>,
) -> Result<(), String> {
    let mut log = TestLog::create(name)
        .map_err(|error| format!("failed to create unique {name} log: {error}"))?;
    if let Err(error) = case(&mut log) {
        let _ = log.record(format!("failure={error}"));
        return Err(format!("{name}: {}; {error}", log.failure_summary()));
    }
    Ok(())
}

fn run_auto_delegation(
    binaries: &Binaries,
    interrupted: &AtomicBool,
    log: &mut TestLog,
) -> Result<(), String> {
    let state = tempfile::Builder::new()
        .prefix("ah-cgroup-auto-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let paths = ProbePaths::new(state.path());
    let baseline = active_ah_scopes()?;
    let mut command = ah_command(binaries);
    command
        .current_dir(state.path())
        .env(TRANSPORT_ENV, TRANSPORT_VALUE)
        .args(["--pids-max", "41"])
        .args(["--memory-high", "320m"])
        .args(["--memory-max", "384m"])
        .args(["--cpu-max", "30000 100000"])
        .arg("--")
        .arg(&binaries.probe)
        .args(paths.probe_arguments())
        .args(["--transport", TRANSPORT_ARGUMENT]);
    configure_logged_command(&mut command, log)?;
    let mut boundary = OwnedProcessGroup::spawn(&mut command)
        .map_err(|error| format!("failed to start production ah: {error}"))?;

    let result = (|| {
        let report = wait_for_report(&mut boundary, &paths.report, interrupted)?;
        let (outer, child) = validate_live_production_path(&report, None, log)?;
        require_limits(
            &child,
            41,
            320 * 1024 * 1024,
            384 * 1024 * 1024,
            "30000 100000",
            log,
        )?;
        let nested_scopes = child
            .components()
            .filter_map(|part| part.as_os_str().to_str())
            .filter(|part| part.starts_with("ah-sandbox-") && part.ends_with(".scope"))
            .count();
        if nested_scopes != 1 {
            return Err(format!(
                "production relaunch created {nested_scopes} AH scopes instead of exactly one"
            ));
        }
        if report.transport_argument.as_deref() != Some(TRANSPORT_ARGUMENT)
            || report.transport_environment.as_deref() != Some(TRANSPORT_VALUE)
            || report.working_directory != state.path()
        {
            return Err(format!(
                "delegation changed process transport: argument={:?}, environment={:?}, working_directory={}",
                report.transport_argument,
                report.transport_environment,
                report.working_directory.display()
            ));
        }
        acknowledge(&paths.ack)?;
        require_success(&mut boundary, interrupted)?;
        let output = fs::read_to_string(log.path())
            .map_err(|error| format!("failed to inspect production stdio log: {error}"))?;
        if !output.contains("AH_CGROUP_E2E_STDOUT") || !output.contains("AH_CGROUP_E2E_STDERR") {
            return Err("delegation did not preserve workload stdout/stderr".to_string());
        }
        log.record(
            "transport_argument=exact\ntransport_environment=exact\nworking_directory=exact\nstdio=exact",
        )
            .map_err(|error| error.to_string())?;
        Ok((outer, child))
    })();
    let cleanup = cleanup_boundary(&mut boundary, &baseline, log);
    let (outer, child) = combine_result_and_cleanup(result, cleanup)?;
    require_removed(&child, "AH child")?;
    require_removed(&outer, "transient delegated scope")?;
    Ok(())
}

fn run_invalid_delegation(
    binaries: &Binaries,
    interrupted: &AtomicBool,
    log: &mut TestLog,
) -> Result<(), String> {
    let state = tempfile::Builder::new()
        .prefix("ah-cgroup-invalid-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let paths = ProbePaths::new(state.path());
    let baseline = active_ah_scopes()?;
    let mut command = ah_command(binaries);
    command
        .current_dir(state.path())
        .env(DELEGATED_SCOPE_ENV, "ah-sandbox-forged.scope")
        .arg("--")
        .arg(&binaries.probe)
        .args(paths.probe_arguments());
    configure_logged_command(&mut command, log)?;
    let mut boundary = OwnedProcessGroup::spawn(&mut command)
        .map_err(|error| format!("failed to start invalid-delegation probe: {error}"))?;
    let result = (|| {
        let status = wait_for_exit(&mut boundary, CASE_TIMEOUT, interrupted)?;
        log.record(format!("invalid_delegation_status={status}"))
            .map_err(|error| error.to_string())?;
        if status.code() != Some(1) {
            return Err(format!(
                "forged delegation returned {status}; expected exact fail-closed exit code 1"
            ));
        }
        if paths.report.exists() {
            return Err("workload ran despite unavailable delegation".to_string());
        }
        Ok(())
    })();
    combine_result_and_cleanup(result, cleanup_boundary(&mut boundary, &baseline, log))
}

fn run_signal_cleanup(
    binaries: &Binaries,
    interrupted: &AtomicBool,
    log: &mut TestLog,
) -> Result<(), String> {
    let state = tempfile::Builder::new()
        .prefix("ah-cgroup-signal-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let paths = ProbePaths::new(state.path());
    let baseline = active_ah_scopes()?;
    let mut command = ah_command(binaries);
    command
        .current_dir(state.path())
        .arg("--")
        .arg(&binaries.probe)
        .args(paths.probe_arguments());
    configure_logged_command(&mut command, log)?;
    let mut boundary = OwnedProcessGroup::spawn(&mut command)
        .map_err(|error| format!("failed to start signal-semantics probe: {error}"))?;

    let result = (|| {
        let report = wait_for_report(&mut boundary, &paths.report, interrupted)?;
        let (outer, child) = validate_live_production_path(&report, None, log)?;
        let outcome = boundary
            .terminate_and_reap(TerminationPolicy {
                // The production supervisor performs a systemd signal, kill,
                // stop, and collection round trip before reproducing SIGTERM.
                term_grace: Duration::from_secs(2),
                ..TerminationPolicy::default()
            })
            .map_err(|error| format!("failed to terminate production boundary: {error}"))?;
        if outcome.leader_status.signal() != Some(SIGTERM) {
            return Err(format!(
                "production relaunch did not preserve SIGTERM status: {:?}",
                outcome.leader_status
            ));
        }
        if process_group_exists(boundary.process_group())
            .map_err(|error| format!("failed to probe signaled process group: {error}"))?
        {
            return Err("signaled production process group survived cleanup".to_string());
        }
        require_scope_baseline(&baseline)?;
        log.record(format!(
            "signal_cleanup={outcome:?}\ntransient_scope_leaks=[]"
        ))
        .map_err(|error| error.to_string())?;
        Ok((outer, child))
    })();
    let cleanup = if result.is_ok() {
        Ok(())
    } else {
        cleanup_boundary(&mut boundary, &baseline, log)
    };
    let (outer, child) = combine_result_and_cleanup(result, cleanup)?;
    require_removed(&child, "signaled AH child")?;
    require_removed(&outer, "signaled transient delegated scope")
}

fn run_populated_delegation(
    binaries: &Binaries,
    interrupted: &AtomicBool,
    log: &mut TestLog,
) -> Result<(), String> {
    let state = tempfile::Builder::new()
        .prefix("ah-cgroup-populated-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let paths = ProbePaths::new(state.path());
    let ready = state.path().join("populator.ready");
    let result_path = state.path().join("ah.status");
    let release = state.path().join("populator.release");
    let baseline = active_ah_scopes()?;
    let unit = unique_unit("populated");
    let mut command = delegated_scope_command(&unit);
    command
        .current_dir(state.path())
        .env(DELEGATED_SCOPE_ENV, &unit)
        .arg(&binaries.probe)
        .arg("--populate-root")
        .args([&ready, &result_path, &release])
        .arg(&binaries.ah)
        .args(common_ah_arguments())
        .arg("--")
        .arg(&binaries.probe)
        .args(paths.probe_arguments());
    configure_logged_command(&mut command, log)?;
    let mut boundary = OwnedProcessGroup::spawn(&mut command)
        .map_err(|error| format!("failed to start populated delegated scope: {error}"))?;

    let result = (|| {
        wait_for_file(&mut boundary, &ready, interrupted, "populator readiness")?;
        wait_for_file(
            &mut boundary,
            &result_path,
            interrupted,
            "AH failure status",
        )?;
        let status = fs::read_to_string(&result_path)
            .map_err(|error| format!("failed to read AH failure status: {error}"))?;
        if status.trim() != "exit=1" {
            return Err(format!(
                "populated delegation returned unexpected status {status:?}"
            ));
        }
        if paths.report.exists() {
            return Err("workload ran from a populated delegated root".to_string());
        }

        let ready_contents = fs::read_to_string(&ready)
            .map_err(|error| format!("failed to read populator readiness: {error}"))?;
        let runner_pid = ready_contents
            .lines()
            .find_map(|line| line.strip_prefix("runner_pid="))
            .ok_or_else(|| "populator readiness omitted runner PID".to_string())?
            .parse::<i32>()
            .map_err(|error| format!("invalid runner PID: {error}"))?;
        let runner_cgroup = process_cgroup_path(runner_pid)?;
        if runner_cgroup.file_name().and_then(OsStr::to_str) != Some(unit.as_str()) {
            return Err(format!(
                "pre-existing runner was migrated out of {unit}: {}",
                runner_cgroup.display()
            ));
        }
        let outer = fs::canonicalize(
            Path::new("/sys/fs/cgroup").join(
                runner_cgroup
                    .strip_prefix("/")
                    .map_err(|error| format!("invalid runner cgroup: {error}"))?,
            ),
        )
        .map_err(|error| format!("failed to resolve populated scope: {error}"))?;
        if outer.join("ah-supervisor").exists() {
            return Err(
                "AH created a supervisor after detecting unrelated root members".to_string(),
            );
        }
        let root_members = read_cgroup_members(&outer)?;
        if root_members != [runner_pid] {
            return Err(format!(
                "populated root changed unrelated membership: expected [{runner_pid}], observed {root_members:?}"
            ));
        }
        log.record(format!(
            "scope={}\nrunner_pid={runner_pid}\nroot_members={root_members:?}\nAH_status={}\nworkload_started=false",
            outer.display(),
            status.trim()
        ))
        .map_err(|error| error.to_string())?;
        acknowledge(&release)?;
        require_success(&mut boundary, interrupted)?;
        Ok(outer)
    })();
    let cleanup = cleanup_boundary(&mut boundary, &baseline, log);
    let outer = combine_result_and_cleanup(result, cleanup)?;
    require_removed(&outer, "populated test scope")
}

fn run_pressure_case(
    pressure: Pressure,
    binaries: &Binaries,
    interrupted: &AtomicBool,
    log: &mut TestLog,
) -> Result<(), String> {
    let state = tempfile::Builder::new()
        .prefix(&format!("ah-cgroup-{}-", pressure.name()))
        .tempdir()
        .map_err(|error| error.to_string())?;
    let paths = ProbePaths::new(state.path());
    let baseline = active_ah_scopes()?;
    let unit = unique_unit(pressure.name());
    let pids_max = AH_PIDS_MAX.to_string();
    let memory_high = AH_MEMORY_HIGH.to_string();
    let memory_max = AH_MEMORY_MAX.to_string();
    let mut command = delegated_scope_command(&unit);
    command
        .env(DELEGATED_SCOPE_ENV, &unit)
        .arg(&binaries.ah)
        .args(common_ah_arguments())
        .args(["--pids-max", &pids_max])
        .args(["--memory-high", &memory_high])
        .args(["--memory-max", &memory_max])
        .args(["--cpu-max", AH_CPU_MAX])
        .arg("--")
        .arg(&binaries.probe)
        .args(paths.probe_arguments())
        .arg(pressure.helper(binaries));
    command.current_dir(state.path());
    configure_logged_command(&mut command, log)?;
    let mut boundary = OwnedProcessGroup::spawn(&mut command)
        .map_err(|error| format!("failed to start {} scope: {error}", pressure.name()))?;

    let result = (|| {
        let report = wait_for_report(&mut boundary, &paths.report, interrupted)?;
        let (outer, child) = validate_live_production_path(&report, Some(&unit), log)?;
        require_outer_limits(&outer, log)?;
        require_limits(
            &child,
            AH_PIDS_MAX,
            AH_MEMORY_HIGH,
            AH_MEMORY_MAX,
            AH_CPU_MAX,
            log,
        )?;
        let cpu_baseline = if matches!(pressure, Pressure::Cpu) {
            Some((
                read_keyed_u64(&child.join("cpu.stat"), "nr_throttled")?,
                read_keyed_u64(&child.join("cpu.stat"), "throttled_usec")?,
            ))
        } else {
            None
        };
        let evidence = wait_for_enforcement(
            pressure,
            &child,
            &paths.status,
            cpu_baseline,
            &mut boundary,
            interrupted,
        )?;
        log.record(format!("AH_child_controller_evidence={evidence}"))
            .map_err(|error| error.to_string())?;
        acknowledge(&paths.ack)?;
        require_success(&mut boundary, interrupted)?;
        Ok((outer, child))
    })();
    let cleanup = cleanup_boundary(&mut boundary, &baseline, log);
    let (outer, child) = combine_result_and_cleanup(result, cleanup)?;
    require_removed(&child, "AH child")?;
    require_removed(&outer, "test delegated scope")?;
    Ok(())
}

struct ProbePaths {
    report: PathBuf,
    status: PathBuf,
    ack: PathBuf,
}

impl ProbePaths {
    fn new(root: &Path) -> Self {
        Self {
            report: root.join("membership.report"),
            status: root.join("helper.status"),
            ack: root.join("evidence.ack"),
        }
    }

    fn probe_arguments(&self) -> [&OsStr; 3] {
        [
            self.report.as_os_str(),
            self.status.as_os_str(),
            self.ack.as_os_str(),
        ]
    }
}

fn ah_command(binaries: &Binaries) -> Command {
    let mut command = Command::new(&binaries.ah);
    command.args(common_ah_arguments());
    command
}

/// The `ah sandbox` arguments every cgroup run shares. Nesting stays at the
/// `local` defaults: `--allow-containers no` and `--allow-vms no` had no
/// effect on a Linux `local` sandbox and are refused there
/// (`sandbox_field_not_enforced`, Sandbox-Spec § Backend admission), and
/// these runs measure cgroup limits, not nesting.
fn common_ah_arguments() -> [&'static str; 9] {
    [
        "sandbox",
        "--fs-snapshots",
        "disable",
        "--allow-network",
        "no",
        "--allow-kvm",
        "no",
        "--seccomp",
        "no",
    ]
}

fn delegated_scope_command(unit: &str) -> Command {
    let mut command = Command::new("systemd-run");
    command
        .args(["--user", "--scope", "--quiet", "--collect"])
        .arg(format!("--unit={}", unit.trim_end_matches(".scope")))
        .arg("--property=Delegate=yes")
        .arg("--property=KillMode=control-group")
        .arg(format!("--property=TasksMax={OUTER_PIDS_MAX}"))
        .arg(format!("--property=MemoryHigh={OUTER_MEMORY_HIGH}"))
        .arg(format!("--property=MemoryMax={OUTER_MEMORY_MAX}"))
        .arg("--property=MemorySwapMax=0")
        .arg("--property=CPUQuota=80%")
        .arg("--property=OOMPolicy=continue")
        .arg("--");
    command
}

fn configure_logged_command(command: &mut Command, log: &mut TestLog) -> Result<(), String> {
    let removed: Vec<_> = isolate_irrelevant_instrumentation(command)
        .into_iter()
        .map(|key| key.to_string_lossy().into_owned())
        .collect();
    log.record(format!("isolated_instrumentation={removed:?}"))
        .map_err(|error| error.to_string())?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            log.clone_file().map_err(|error| error.to_string())?,
        ))
        .stderr(Stdio::from(
            log.clone_file().map_err(|error| error.to_string())?,
        ));
    Ok(())
}

fn wait_for_report(
    boundary: &mut OwnedProcessGroup,
    path: &Path,
    interrupted: &AtomicBool,
) -> Result<ProbeReport, String> {
    let deadline = Instant::now() + SETUP_TIMEOUT;
    loop {
        if path.exists() {
            return parse_report(path);
        }
        if let Some(status) = boundary.try_wait().map_err(|error| error.to_string())? {
            return Err(format!(
                "production command exited before reporting its cgroup: {status}"
            ));
        }
        require_not_interrupted(interrupted)?;
        if Instant::now() >= deadline {
            return Err(format!(
                "production cgroup was not reported within {SETUP_TIMEOUT:?}"
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn wait_for_file(
    boundary: &mut OwnedProcessGroup,
    path: &Path,
    interrupted: &AtomicBool,
    description: &str,
) -> Result<(), String> {
    let deadline = Instant::now() + SETUP_TIMEOUT;
    loop {
        if path.exists() {
            return Ok(());
        }
        if let Some(status) = boundary.try_wait().map_err(|error| error.to_string())? {
            return Err(format!("scope exited before {description}: {status}"));
        }
        require_not_interrupted(interrupted)?;
        if Instant::now() >= deadline {
            return Err(format!(
                "{description} was not available within {SETUP_TIMEOUT:?}"
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn parse_report(path: &Path) -> Result<ProbeReport, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    let mut pid = None;
    let mut cgroup = None;
    let mut working_directory = None;
    let mut marker = None;
    let mut transport_argument = None;
    let mut transport_environment = None;
    for line in raw.lines() {
        if let Some(value) = line.strip_prefix("pid=") {
            pid = Some(value.parse::<i32>().map_err(|error| format!("invalid PID: {error}"))?);
        } else if let Some(value) = line.strip_prefix("cgroup=") {
            cgroup = Some(parse_unified_cgroup_path(&format!("0::{value}"))?);
        } else if let Some(value) = line.strip_prefix("working_directory=") {
            working_directory = Some(PathBuf::from(value));
        } else if let Some(value) = line.strip_prefix("marker_present=") {
            marker = Some(match value {
                "true" => true,
                "false" => false,
                _ => return Err(format!("invalid marker flag {value:?}")),
            });
        } else if let Some(value) = line.strip_prefix("transport_argument=") {
            transport_argument = (value != "<absent>").then(|| value.to_string());
        } else if let Some(value) = line.strip_prefix("transport_environment=") {
            transport_environment = (value != "<absent>").then(|| value.to_string());
        } else {
            return Err(format!("unknown membership report line {line:?}"));
        }
    }
    let _namespace_pid = pid.ok_or_else(|| "membership report omitted PID".to_string())?;
    Ok(ProbeReport {
        relative_cgroup: cgroup.ok_or_else(|| "membership report omitted cgroup".to_string())?,
        working_directory: working_directory
            .ok_or_else(|| "membership report omitted working directory".to_string())?,
        marker_present: marker
            .ok_or_else(|| "membership report omitted marker flag".to_string())?,
        transport_argument,
        transport_environment,
    })
}

fn validate_live_production_path(
    report: &ProbeReport,
    expected_scope: Option<&str>,
    log: &mut TestLog,
) -> Result<(PathBuf, PathBuf), String> {
    if report.marker_present {
        return Err("private delegation marker leaked into the workload".to_string());
    }
    let relative = report
        .relative_cgroup
        .strip_prefix("/")
        .map_err(|error| format!("invalid reported cgroup: {error}"))?;
    let child = fs::canonicalize(Path::new("/sys/fs/cgroup").join(relative))
        .map_err(|error| format!("failed to resolve reported cgroup: {error}"))?;
    let outer = child
        .parent()
        .ok_or_else(|| format!("AH child {} has no parent", child.display()))?
        .to_path_buf();
    validate_ah_child_path(&outer, &child)?;
    let scope_leaf = outer
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| format!("delegated root {} has no UTF-8 scope leaf", outer.display()))?;
    if !scope_leaf.starts_with("ah-sandbox-") {
        return Err(format!("unexpected delegated scope {scope_leaf:?}"));
    }
    if expected_scope.is_some_and(|expected| expected != scope_leaf) {
        return Err(format!(
            "scope mismatch: expected {expected_scope:?}, observed {scope_leaf:?}"
        ));
    }
    let member_pids = read_cgroup_members(&child)?;
    let probe_pid = member_pids
        .iter()
        .copied()
        .find(|pid| {
            fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|comm| comm.trim() == "cgroup_probe")
        })
        .ok_or_else(|| {
            format!(
                "AH child {} has no live cgroup_probe member; members={member_pids:?}",
                child.display()
            )
        })?;
    let live = process_cgroup_path(probe_pid)?;
    if live != report.relative_cgroup {
        return Err(format!(
            "workload PID {probe_pid} moved from {} to {}",
            report.relative_cgroup.display(),
            live.display()
        ));
    }
    let root_members = fs::read_to_string(outer.join("cgroup.procs"))
        .map_err(|error| format!("failed to inspect delegated root: {error}"))?;
    if !root_members.trim().is_empty() {
        return Err(format!(
            "delegated root contains unrelated processes: {:?}",
            root_members.lines().collect::<Vec<_>>()
        ));
    }
    if !outer.join("ah-supervisor").is_dir() {
        return Err("production supervisor cgroup was not created".to_string());
    }
    log.record(format!(
        "workload_pid={}\nouter={}\nAH_child={}\nmarker_present=false",
        probe_pid,
        outer.display(),
        child.display()
    ))
    .map_err(|error| error.to_string())?;
    Ok((outer, child))
}

fn read_cgroup_members(child: &Path) -> Result<Vec<i32>, String> {
    let raw = fs::read_to_string(child.join("cgroup.procs"))
        .map_err(|error| format!("failed to read AH child membership: {error}"))?;
    raw.lines()
        .map(|line| {
            line.parse::<i32>()
                .map_err(|error| format!("invalid cgroup member PID {line:?}: {error}"))
        })
        .collect()
}

fn require_limits(
    child: &Path,
    pids: u64,
    memory_high: u64,
    memory_max: u64,
    cpu: &str,
    log: &mut TestLog,
) -> Result<(), String> {
    let observed = [
        ("pids.max", read_control(&child.join("pids.max"))?),
        ("memory.high", read_control(&child.join("memory.high"))?),
        ("memory.max", read_control(&child.join("memory.max"))?),
        (
            "memory.swap.max",
            read_control(&child.join("memory.swap.max"))?,
        ),
        ("cpu.max", read_control(&child.join("cpu.max"))?),
    ];
    let expected = [
        ("pids.max", pids.to_string()),
        ("memory.high", memory_high.to_string()),
        ("memory.max", memory_max.to_string()),
        ("memory.swap.max", "0".to_string()),
        ("cpu.max", cpu.to_string()),
    ];
    log.record(format!("AH_child_limits={observed:?}"))
        .map_err(|error| error.to_string())?;
    if observed != expected {
        return Err(format!(
            "AH child limits mismatch: expected={expected:?} observed={observed:?}"
        ));
    }
    Ok(())
}

fn require_outer_limits(outer: &Path, log: &mut TestLog) -> Result<(), String> {
    let observed = [
        ("pids.max", read_control(&outer.join("pids.max"))?),
        ("memory.high", read_control(&outer.join("memory.high"))?),
        ("memory.max", read_control(&outer.join("memory.max"))?),
        (
            "memory.swap.max",
            read_control(&outer.join("memory.swap.max"))?,
        ),
        ("cpu.max", read_control(&outer.join("cpu.max"))?),
    ];
    let expected = [
        ("pids.max", OUTER_PIDS_MAX.to_string()),
        ("memory.high", OUTER_MEMORY_HIGH.to_string()),
        ("memory.max", OUTER_MEMORY_MAX.to_string()),
        ("memory.swap.max", "0".to_string()),
        ("cpu.max", OUTER_CPU_MAX.to_string()),
    ];
    log.record(format!("outer_safety_limits={observed:?}"))
        .map_err(|error| error.to_string())?;
    if observed != expected {
        return Err(format!(
            "outer safety limits mismatch: expected={expected:?} observed={observed:?}"
        ));
    }
    Ok(())
}

fn wait_for_enforcement(
    pressure: Pressure,
    child: &Path,
    status_path: &Path,
    cpu_baseline: Option<(u64, u64)>,
    boundary: &mut OwnedProcessGroup,
    interrupted: &AtomicBool,
) -> Result<String, String> {
    let deadline = Instant::now() + CASE_TIMEOUT;
    loop {
        let helper_status = read_helper_status(status_path)?;
        if helper_status == Some(format!("exit={SAFETY_CEILING_EXIT_CODE}")) {
            return Err("pressure helper reached its independent safety ceiling".to_string());
        }
        let evidence = match pressure {
            Pressure::Pids => {
                let denied = read_keyed_u64(&child.join("pids.events"), "max")?;
                (denied > 0 && helper_status.as_deref() == Some("exit=0"))
                    .then(|| format!("pids.events max={denied}; helper={helper_status:?}"))
            }
            Pressure::Memory => {
                let oom_kill = read_keyed_u64(&child.join("memory.events"), "oom_kill")?;
                (oom_kill > 0 && helper_status.as_deref() == Some("signal=9"))
                    .then(|| format!("memory.events oom_kill={oom_kill}; helper={helper_status:?}"))
            }
            Pressure::Cpu => {
                let (baseline_count, baseline_usec) =
                    cpu_baseline.ok_or_else(|| "CPU case omitted baseline counters".to_string())?;
                let count = read_keyed_u64(&child.join("cpu.stat"), "nr_throttled")?;
                let usec = read_keyed_u64(&child.join("cpu.stat"), "throttled_usec")?;
                (count > baseline_count && usec > baseline_usec).then(|| {
                    format!(
                        "cpu.stat nr_throttled={count}>{baseline_count}, throttled_usec={usec}>{baseline_usec}; helper={helper_status:?}"
                    )
                })
            }
        };
        if let Some(evidence) = evidence {
            return Ok(evidence);
        }
        if helper_status.is_some() && matches!(pressure, Pressure::Pids | Pressure::Memory) {
            return Err(format!(
                "pressure helper exited without matching AH child evidence: {helper_status:?}"
            ));
        }
        if let Some(status) = boundary.try_wait().map_err(|error| error.to_string())? {
            return Err(format!(
                "scope exited before enforcement evidence: {status}"
            ));
        }
        require_not_interrupted(interrupted)?;
        if Instant::now() >= deadline {
            return Err(format!(
                "{} enforcement was not observed within {CASE_TIMEOUT:?}",
                pressure.name()
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn read_helper_status(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw.trim().to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("failed to read {}: {error}", path.display())),
    }
}

fn acknowledge(path: &Path) -> Result<(), String> {
    fs::write(path, "verified\n")
        .map_err(|error| format!("failed to acknowledge {}: {error}", path.display()))
}

fn require_success(
    boundary: &mut OwnedProcessGroup,
    interrupted: &AtomicBool,
) -> Result<(), String> {
    let status = wait_for_exit(boundary, CLEANUP_TIMEOUT, interrupted)?;
    if !status.success() {
        return Err(format!(
            "production command returned {status} after evidence acknowledgement"
        ));
    }
    Ok(())
}

fn wait_for_exit(
    boundary: &mut OwnedProcessGroup,
    timeout: Duration,
    interrupted: &AtomicBool,
) -> Result<ExitStatus, String> {
    boundary
        .wait_for_leader(Instant::now() + timeout, || {
            interrupted.load(Ordering::Relaxed)
        })
        .map_err(|error| format!("failed while waiting for production command: {error}"))
}

fn cleanup_boundary(
    boundary: &mut OwnedProcessGroup,
    baseline: &BTreeSet<String>,
    log: &mut TestLog,
) -> Result<(), String> {
    let outcome = boundary
        .terminate_and_reap(TerminationPolicy::default())
        .map_err(|error| format!("failed to clean process boundary: {error}"))?;
    let group_exists = process_group_exists(boundary.process_group())
        .map_err(|error| format!("failed to probe process group: {error}"))?;
    if group_exists {
        return Err("owned process group survived cleanup".to_string());
    }

    require_scope_baseline(baseline)?;
    log.record(format!(
        "process_cleanup={outcome:?}\ntransient_scope_leaks=[]"
    ))
    .map_err(|error| error.to_string())?;
    Ok(())
}

fn require_scope_baseline(baseline: &BTreeSet<String>) -> Result<(), String> {
    let deadline = Instant::now() + CLEANUP_TIMEOUT;
    loop {
        let current = active_ah_scopes()?;
        let leaked: Vec<_> = current.difference(baseline).cloned().collect();
        if leaked.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            // Stop only scopes created after this case began; pre-existing user
            // units are never touched.
            for unit in &leaked {
                let _ = Command::new("systemctl")
                    .args(["--user", "stop", unit])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            return Err(format!(
                "transient AH scopes leaked after cleanup: {leaked:?}"
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn active_ah_scopes() -> Result<BTreeSet<String>, String> {
    let output = Command::new("systemctl")
        .args([
            "--user",
            "list-units",
            "--type=scope",
            "--all",
            "--plain",
            "--no-legend",
            "ah-sandbox-*.scope",
        ])
        .reliable_output()
        .map_err(|error| format!("failed to query transient scopes: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "systemctl list-units failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("systemctl emitted non-UTF-8 output: {error}"))?;
    Ok(stdout
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect())
}

fn require_removed(path: &Path, label: &str) -> Result<(), String> {
    if path.exists() {
        Err(format!(
            "{label} {} survived successful cleanup",
            path.display()
        ))
    } else {
        Ok(())
    }
}

fn combine_result_and_cleanup<T>(
    result: Result<T, String>,
    cleanup: Result<(), String>,
) -> Result<T, String> {
    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(error), Err(cleanup_error)) => Err(format!("{error}; {cleanup_error}")),
    }
}

fn require_not_interrupted(interrupted: &AtomicBool) -> Result<(), String> {
    if interrupted.load(Ordering::Relaxed) {
        Err("termination signal received during cgroup E2E".to_string())
    } else {
        Ok(())
    }
}

fn unique_unit(component: &str) -> String {
    let sequence = UNIT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!(
        "ah-sandbox-e2e-{component}-{}-{sequence}.scope",
        std::process::id()
    )
}
