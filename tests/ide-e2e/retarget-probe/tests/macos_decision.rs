// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: fs::File,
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

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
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

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or_else(|| panic!("retarget probe manifest has no parent"))
        .parent()
        .unwrap_or_else(|| panic!("ide-e2e directory has no parent"))
        .parent()
        .unwrap_or_else(|| panic!("tests directory has no parent"))
        .to_path_buf()
}

fn read_doc(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative)).unwrap_or_else(|err| panic!("read {relative}: {err}"))
}

fn assert_contains_all(relative: &str, text: &str, needles: &[&str]) {
    for needle in needles {
        assert!(text.contains(needle), "{relative} must contain `{needle}`");
    }
}

fn assert_no_live_macos_retarget_claims(relative: &str, text: &str) {
    let lower = text.to_lowercase();
    for forbidden in [
        "macos chroot-sub-path mount swap",
        "macos approach therefore swaps the mount",
        "single-window live retarget (opt-in, all three oses)",
        "all three oses can deliver the same ux",
        "ux is identical on every os once shipped",
        "at the os-mount layer (linux + macos)",
        "fskit-xpc path where no signal fires",
        "macos daemon `sandbox-retarget`",
        "macos calls `sandbox-retarget`",
        "macos task-focus command calls daemon live retarget",
    ] {
        assert!(
            !lower.contains(forbidden),
            "{relative} still contains forbidden macOS live-retarget claim `{forbidden}`"
        );
    }
}

#[test]
fn verify_macos_model_b_decision_recorded() {
    let mut log = TestLog::new("verify-macos-model-b-decision-recorded");
    let root = repo_root();
    log.record(format!("repo root: {}", root.display()));

    let overview = read_doc(&root, "specs/Public/Editor-Support/Editor-Support.md");
    let macos_row = overview
        .lines()
        .find(|line| line.starts_with("| macOS"))
        .expect("Editor-Support.md must have a macOS platform-table row");
    assert!(
        macos_row.contains("Not supported") && macos_row.contains("Model A (window-per-task)"),
        "Editor-Support.md macOS row must say Model B is not supported and Model A only: {macos_row}"
    );
    assert_contains_all(
        "specs/Public/Editor-Support/Editor-Support.md",
        &overview,
        &[
            "Live retarget of a _user-launched_ editor requires a per-process FS-view mechanism that macOS does not expose",
            "This [M36 decision record](Editor-Support.milestones.org) drops the chroot-wrapper sandbox launcher",
            "macOS has no equivalent, hence Model A only",
            "Linux and Windows have per-process retarget primitives for Model B; macOS does not",
        ],
    );

    let editor_prds = [
        (
            "specs/Public/Editor-Support/VS-Code-Extension-PRD.md",
            "macOS task-focus command does not call daemon live retarget",
        ),
        (
            "specs/Public/Editor-Support/Emacs-Extension-PRD.md",
            "The sandboxed-Emacs power-user mode is therefore Linux/Windows-only",
        ),
        (
            "specs/Public/Editor-Support/Vim-Extension-PRD.md",
            "The sandboxed-Neovim power-user mode is therefore Linux/Windows-only",
        ),
    ];
    for (relative, platform_guard) in editor_prds {
        let text = read_doc(&root, relative);
        assert_contains_all(
            relative,
            &text,
            &[
                "macOS does not support Model B",
                "live in-window retarget",
                "M36 decision record",
                "](Editor-Support.milestones.org)",
                platform_guard,
            ],
        );
        assert_no_live_macos_retarget_claims(relative, &text);
        log.record(format!("checked {relative}"));
    }

    let cross_machine = read_doc(
        &root,
        "specs/Public/AgentHarborFS/Cross-Machine-Branch-Sharing.md",
    );
    assert_contains_all(
        "specs/Public/AgentHarborFS/Cross-Machine-Branch-Sharing.md",
        &cross_machine,
        &[
            "does not add a macOS FSKit current-branch volume teardown or live-retarget path",
            "M36 decision record",
            "macOS opens imported or focused branches via Model A (window-per-task)",
        ],
    );
    for unresolved in [
        "macOS-FSKit-volume-teardown open question",
        "macOS FSKit volume teardown open question",
        "[status:open] macOS",
        "current-branch open question",
    ] {
        assert!(
            !cross_machine.contains(unresolved),
            "Cross-Machine-Branch-Sharing.md still contains unresolved macOS FSKit/current-branch question `{unresolved}`"
        );
    }
    assert_no_live_macos_retarget_claims(
        "specs/Public/AgentHarborFS/Cross-Machine-Branch-Sharing.md",
        &cross_machine,
    );

    for relative in [
        "specs/Public/Editor-Support/Editor-Support.md",
        "specs/Public/Editor-Support/VS-Code-Extension-PRD.md",
        "specs/Public/Editor-Support/Emacs-Extension-PRD.md",
        "specs/Public/Editor-Support/Vim-Extension-PRD.md",
        "specs/Public/AgentHarborFS/Cross-Machine-Branch-Sharing.md",
    ] {
        let text = read_doc(&root, relative);
        assert_no_live_macos_retarget_claims(relative, &text);
    }

    assert!(
        !root.join("specs/Public/AgentHarborFS/Retarget-Behavior-macOS.md").exists(),
        "M36 is a decision record; Retarget-Behavior-macOS.md must not be built"
    );
    log.record("macOS Model B decision record verified");
}
