// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
};

use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-ide-no-retarget-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create no-retarget test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write no-retarget test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("ide-e2e harness manifest should live three levels below repo root")
        .to_path_buf()
}

fn read(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative))
        .unwrap_or_else(|err| panic!("failed to read {relative}: {err}"))
}

fn assert_absent(root: &Path, relative: &str, forbidden: &[&str]) {
    let text = read(root, relative);
    for needle in forbidden {
        assert!(
            !text.contains(needle),
            "{relative} still contains retired editor retarget token {needle:?}"
        );
    }
}

#[test]
fn verify_no_editor_sandbox_retarget_calls() {
    let mut log = TestLog::new("static");
    let root = repo_root();
    log.record(format!("repo {}", root.display()));

    assert_absent(
        &root,
        "ide-plugins/vscode/src/extension.ts",
        &["GracefulRefreshVM", "test.liveRetarget"],
    );
    assert_absent(
        &root,
        "ide-plugins/vscode/src/webview-host.ts",
        &[
            "sandboxRetarget",
            "live-retarget-focus-called",
            "sandbox-retarget-call",
        ],
    );
    assert_absent(
        &root,
        "ide-plugins/emacs/agent-harbor-workspace.el",
        &["agent-harbor-rest-sandbox-retarget"],
    );
    assert_absent(
        &root,
        "ide-plugins/emacs/agent-harbor-rest.el",
        &["agent-harbor-rest-sandbox-retarget"],
    );
    assert_absent(
        &root,
        "ide-plugins/nvim/lua/agent-harbor/workspace.lua",
        &["rest.sandbox_retarget"],
    );
    assert_absent(
        &root,
        "ide-plugins/nvim/lua/agent-harbor/rest.lua",
        &["sandbox_retarget"],
    );
    assert!(
        !root
            .join("ide-plugins/vscode/test/wdio/specs/workspace/live-retarget.e2e.ts")
            .exists(),
        "retired VS Code live-retarget WDIO success-path spec should not exist"
    );

    let package_json = read(&root, "ide-plugins/vscode/package.json");
    assert!(
        !package_json.contains("test:wdio:live-retarget"),
        "VS Code package.json should not expose a live-retarget WDIO script"
    );
    let wdio_conf = read(&root, "ide-plugins/vscode/test/wdio/wdio.conf.ts");
    assert!(
        !wdio_conf.contains("workspace/live-retarget.e2e.ts"),
        "WDIO workspace mode selection should not activate live-retarget specs"
    );
}
