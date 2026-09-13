// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{fs, path::PathBuf};

// The live-retarget probe exercises Linux-only primitives (inotify/fanotify,
// mount-namespace unshare, /proc/self/status caps) and `build_blocked_report`
// only emits a `linux` platform report on Linux; gate these tests accordingly.
#[cfg(target_os = "linux")]
mod linux_only {
    use ide_e2e_retarget_probe::{ProbeMode, RetargetProbeReport, build_blocked_report};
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
            let path = std::env::temp_dir()
                .join(format!("ah-retarget-probe-{name}-{}.log", Uuid::new_v4()));
            let file = fs::File::create(&path).expect("create test log");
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
        let report = build_blocked_report(&temp.path().join(name)).expect("build report");
        let mut log = TestLog::new(name);
        log.record_report(&report);
        report
    }

    fn assert_truthful_blocked(report: &RetargetProbeReport) {
        assert_eq!(report.platform, "linux");
        assert_eq!(report.mode, ProbeMode::Blocked);
        assert!(
            report.preflight.checks.iter().any(|check| !check.passed),
            "blocked report must contain at least one failed preflight check"
        );
        let reason = report.blocked_reason();
        assert!(
            reason.contains("CapEff=0x0000000000000000")
                || reason.contains("Operation not permitted")
                || reason.contains("daemon-driven retarget was not requested"),
            "blocked report must include concrete evidence, got {reason}"
        );
    }

    #[test]
    fn e2e_retarget_probe_linux() {
        let report = report("e2e-retarget-probe-linux");
        assert_truthful_blocked(&report);
        for (category, name) in [
            ("fd-matrix", "read-only-fd-differs-between-branches"),
            ("fd-matrix", "read-write-fd-differs-between-branches"),
            ("fd-matrix", "append-fd-differs-between-branches"),
            ("fd-matrix", "directory-fd"),
            ("watcher-matrix", "inotify-workspace-root"),
            ("watcher-matrix", "fanotify-mount-mark"),
            ("mmap-page-cache", "private-mmap-page-cache"),
            ("mid-flight-syscalls", "open-loop"),
        ] {
            assert!(
                report.has_observation(category, name),
                "missing {category}/{name}"
            );
        }
        assert!(!report.error_codes.is_empty());
        assert!(
            report
                .fd_matrix
                .iter()
                .any(|entry| entry.before.contains("opened read-only fd")),
            "probe must open real local state before reporting blocked"
        );
        assert!(
            report.watcher_matrix.iter().any(|entry| entry.before.contains("inotify")),
            "probe must attempt real watcher setup before reporting blocked"
        );
        assert!(
            report.mmap_page_cache.iter().any(|entry| entry.before.contains("mmap")),
            "probe must attempt real mmap/page-cache setup before reporting blocked"
        );
    }

    #[test]
    fn e2e_retarget_probe_linux_new_opens_see_new_branch() {
        let report = report("new-opens-see-new-branch");
        assert_truthful_blocked(&report);
        assert!(report.has_observation("fd-matrix", "new-only-file-open"));
        assert!(report.has_observation("mid-flight-syscalls", "open-loop"));
    }

    #[test]
    fn e2e_retarget_probe_linux_existing_fds_stuck_on_old() {
        let report = report("existing-fds-stuck-on-old");
        assert_truthful_blocked(&report);
        for name in [
            "read-only-fd-differs-between-branches",
            "read-write-fd-differs-between-branches",
            "append-fd-differs-between-branches",
            "old-only-file-fd",
            "directory-fd",
        ] {
            assert!(
                report.has_observation("fd-matrix", name),
                "missing fd matrix entry {name}"
            );
        }
    }

    #[test]
    fn e2e_retarget_probe_linux_inotify_invalidation() {
        let report = report("inotify-invalidation");
        assert_truthful_blocked(&report);
        for name in [
            "inotify-workspace-root",
            "inotify-subdirectory",
            "inotify-single-file",
            "fanotify-mount-mark",
        ] {
            assert!(
                report.has_observation("watcher-matrix", name),
                "missing watcher matrix entry {name}"
            );
        }
    }

    #[test]
    fn e2e_retarget_probe_linux_during_swap_race() {
        let report = report("during-swap-race");
        assert_truthful_blocked(&report);
        for name in [
            "open-loop",
            "stat-loop",
            "readdir-loop",
            "1000-retarget-stress",
        ] {
            assert!(
                report.has_observation("mid-flight-syscalls", name),
                "missing mid-flight syscall entry {name}"
            );
        }
    }

    #[test]
    fn e2e_retarget_probe_linux_latency() {
        let report = report("latency");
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
    fn e2e_retarget_probe_linux_refuses_fake_retargeted_report() {
        let _guard = EnvVarGuard::set("AH_RUN_REAL_LINUX_RETARGET_PROBE", "1");
        let report = report("refuses-fake-retargeted-report");
        assert_truthful_blocked(&report);
        assert!(
            report.blocked_reason().contains("no daemon-driven retarget driver wired in"),
            "probe must not claim retargeted mode without a real daemon driver"
        );
        assert_eq!(report.timing.attempted_retargets, 0);
    }
}

#[test]
fn verify_retarget_behavior_linux_doc() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("ide-e2e")
        .parent()
        .expect("tests")
        .parent()
        .expect("repo root")
        .to_path_buf();
    let doc = root.join("specs/Public/AgentHarborFS/Retarget-Behavior-Linux.md");
    let doc_text =
        fs::read_to_string(&doc).unwrap_or_else(|err| panic!("read {}: {err}", doc.display()));
    assert!(doc_text.contains("M34 status: blocked"));
    assert!(doc_text.contains("CAP_SYS_ADMIN"));
    assert!(doc_text.contains("unshare --mount true"));
    assert!(doc_text.contains("FD matrix"));
    assert!(doc_text.contains("Watcher matrix"));
    assert!(doc_text.contains("CI and Packaging Requirements"));

    for prd in [
        "specs/Public/Editor-Support/VS-Code-Extension-PRD.md",
        "specs/Public/Editor-Support/Emacs-Extension-PRD.md",
        "specs/Public/Editor-Support/Vim-Extension-PRD.md",
    ] {
        let text =
            fs::read_to_string(root.join(prd)).unwrap_or_else(|err| panic!("read {prd}: {err}"));
        assert!(
            text.contains("../AgentHarborFS/Retarget-Behavior-Linux.md"),
            "{prd} must cite the Linux characterization report"
        );
    }
}
