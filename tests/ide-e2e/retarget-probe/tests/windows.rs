// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ide_e2e_retarget_probe::{
    ProbeMode, ProbeObservation, RetargetProbeReport, build_windows_blocked_report,
};
use std::{fs, io::Write, path::PathBuf};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match self.previous.as_deref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ah-retarget-probe-{name}-{}.log", Uuid::new_v4()));
        let file = fs::File::create(&path).unwrap_or_else(|err| {
            panic!("create test log {}: {err}", path.display());
        });
        Self { path, file }
    }

    fn record_report(&mut self, report: &RetargetProbeReport) {
        writeln!(
            self.file,
            "{}",
            serde_json::to_string_pretty(report).expect("serialize report")
        )
        .expect("write report");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

fn report(name: &str) -> RetargetProbeReport {
    let temp = tempfile::tempdir().expect("tempdir");
    let report = build_windows_blocked_report(&temp.path().join(name)).expect("build report");
    let mut log = TestLog::new(name);
    log.record_report(&report);
    report
}

fn assert_truthful_blocked(report: &RetargetProbeReport) {
    assert_eq!(report.mode, ProbeMode::Blocked);
    assert!(
        report.preflight.checks.iter().any(|check| !check.passed),
        "blocked report must contain at least one failed preflight check"
    );
    let reason = report.blocked_reason();
    if cfg!(windows) {
        assert!(
            reason.contains("daemon-driven device-map retarget was not requested")
                || reason.contains("no daemon-driven Windows retarget driver wired in"),
            "Windows report must not claim retarget without a real daemon driver: {reason}"
        );
    } else {
        assert!(
            report.platform != "windows"
                && reason.contains("NtSetInformationProcess(ProcessDeviceMap) is Windows-only"),
            "non-Windows report must include concrete unsupported-host evidence: {reason}"
        );
    }
}

fn assert_blocked_observation<'a>(
    report: &'a RetargetProbeReport,
    category: &str,
    name: &str,
) -> &'a ProbeObservation {
    let observation = [
        report.fd_matrix.as_slice(),
        report.watcher_matrix.as_slice(),
        report.mmap_page_cache.as_slice(),
        report.mid_flight_syscalls.as_slice(),
    ]
    .into_iter()
    .flatten()
    .find(|entry| entry.category == category && entry.name == name)
    .unwrap_or_else(|| panic!("missing {category}/{name}"));
    let reason = report.blocked_reason();
    assert!(
        !observation.before.is_empty(),
        "{category}/{name} must record baseline evidence"
    );
    assert!(
        observation.during.contains("blocked:"),
        "{category}/{name} must record blocked retarget detail"
    );
    assert!(
        reason.split("; ").any(|part| observation
            .during
            .contains(part.split_once(": ").map_or(part, |(_, detail)| detail))),
        "{category}/{name} blocked detail must match preflight reason: {}",
        observation.during
    );
    assert!(
        !observation.expected_when_retargeted.is_empty(),
        "{category}/{name} must document the expected real Windows assertion"
    );
    observation
}

#[test]
fn e2e_retarget_probe_windows() {
    let report = report("e2e-retarget-probe-windows");
    assert_truthful_blocked(&report);
    for (category, name) in [
        ("handle-matrix", "read-handle"),
        ("handle-matrix", "write-handle"),
        ("handle-matrix", "read-write-handle"),
        ("handle-matrix", "overlapped-handle"),
        ("watcher-matrix", "readdirchangesw-workspace-root"),
        ("file-mapping", "createfilemapping-readonly"),
        ("mid-flight-syscalls", "createfilew-loop"),
        ("mid-flight-syscalls", "flushfilebuffers-during-swap"),
    ] {
        assert_blocked_observation(&report, category, name);
    }
    assert!(
        report.error_codes.iter().any(|code| code.operation == "platform-windows") || cfg!(windows),
        "non-Windows report must include the unsupported-host preflight failure"
    );
    assert!(
        report
            .error_codes
            .iter()
            .any(|code| code.operation == "real-windows-daemon-retarget-driver"),
        "report must include the real-driver gate failure"
    );
}

#[test]
fn e2e_retarget_probe_windows_new_opens_see_new_branch() {
    let report = report("windows-new-opens-see-new-branch");
    assert_truthful_blocked(&report);
    assert_blocked_observation(&report, "handle-matrix", "new-only-file-open");
    assert_blocked_observation(&report, "mid-flight-syscalls", "createfilew-loop");
}

#[test]
fn e2e_retarget_probe_windows_existing_handles_pinned() {
    let report = report("windows-existing-handles-pinned");
    assert_truthful_blocked(&report);
    for name in [
        "read-handle",
        "write-handle",
        "read-write-handle",
        "overlapped-handle",
        "old-only-file-handle",
    ] {
        assert_blocked_observation(&report, "handle-matrix", name);
    }
}

#[test]
fn e2e_retarget_probe_windows_readdirchangesw_invalidation() {
    let report = report("windows-readdirchangesw-invalidation");
    assert_truthful_blocked(&report);
    for name in [
        "readdirchangesw-workspace-root",
        "readdirchangesw-subdirectory",
        "readdirchangesw-single-file-parent",
    ] {
        assert_blocked_observation(&report, "watcher-matrix", name);
    }
}

#[test]
fn e2e_retarget_probe_windows_during_swap_race() {
    let report = report("windows-during-swap-race");
    assert_truthful_blocked(&report);
    for name in [
        "createfilew-loop",
        "ntquerydirectoryfile-loop",
        "flushfilebuffers-during-swap",
        "1000-retarget-stress",
    ] {
        assert_blocked_observation(&report, "mid-flight-syscalls", name);
    }
}

#[test]
fn e2e_retarget_probe_windows_latency() {
    let report = report("windows-latency");
    assert_truthful_blocked(&report);
    assert_eq!(report.timing.attempted_retargets, 0);
    assert!(report.timing.median_us.is_none());
    assert!(report.timing.p99_us.is_none());
    assert!(
        report
            .timing
            .measured_operations
            .iter()
            .any(|op| op.operation == "baseline-read-old-branch")
    );
}

#[test]
fn e2e_retarget_probe_windows_refuses_fake_retargeted_report() {
    let _guard = EnvVarGuard::set("AH_RUN_REAL_WINDOWS_RETARGET_PROBE", "1");
    let report = report("windows-refuses-fake-retargeted-report");
    assert_truthful_blocked(&report);
    assert!(
        report
            .blocked_reason()
            .contains("no daemon-driven Windows retarget driver wired in"),
        "probe must not claim retargeted mode without a real daemon driver"
    );
    assert_eq!(report.timing.attempted_retargets, 0);
}

#[test]
fn verify_retarget_behavior_windows_doc() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or_else(|| panic!("retarget probe manifest has no parent"))
        .parent()
        .unwrap_or_else(|| panic!("ide-e2e directory has no parent"))
        .parent()
        .unwrap_or_else(|| panic!("tests directory has no parent"))
        .to_path_buf();
    let doc = root.join("specs/Public/AgentHarborFS/Retarget-Behavior-Windows.md");
    let doc_text =
        fs::read_to_string(&doc).unwrap_or_else(|err| panic!("read {}: {err}", doc.display()));
    assert!(doc_text.contains("M35 status: blocked"));
    assert!(doc_text.contains("NtSetInformationProcess(ProcessDeviceMap)"));
    assert!(doc_text.contains("HANDLE matrix"));
    assert!(doc_text.contains("ReadDirectoryChangesW"));
    assert!(doc_text.contains("CI and Packaging Requirements"));
    assert!(doc_text.contains("No Windows device-map retarget was exercised"));

    for prd in [
        "specs/Public/Editor-Support/VS-Code-Extension-PRD.md",
        "specs/Public/Editor-Support/Emacs-Extension-PRD.md",
        "specs/Public/Editor-Support/Vim-Extension-PRD.md",
    ] {
        let text =
            fs::read_to_string(root.join(prd)).unwrap_or_else(|err| panic!("read {prd}: {err}"));
        assert!(
            text.contains("../AgentHarborFS/Retarget-Behavior-Windows.md"),
            "{prd} must cite the Windows characterization report"
        );
    }
}
