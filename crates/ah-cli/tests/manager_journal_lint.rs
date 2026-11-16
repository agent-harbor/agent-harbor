// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real `ah lint` validates Manager Journal entries.
//!
//! `specs/Manager-Agent.md` `FM-AREQ26` requires journal entries to be
//! "validated by `ah lint`", under `.ah/manager-journal` or the configured
//! `manager-journal-dir`. The domain cells in
//! `crates/ah-domain-types/src/manager_journal.rs` prove the schema; these
//! cells prove the command reaches it: they run the compiled `ah` binary over a
//! temporary workspace and assert its exit status and printed diagnostics —
//! what a pre-commit hook or an agent actually sees. They also cover the two
//! routing decisions only the command makes: discovery honours a custom
//! `manager-journal-dir` from an explicit `--config` file, and an
//! `--ah-lib-overlay` schema changes the verdict with no rebuild.
//!
//! No mocks: the production binary, configuration loader, ah-lib loader and oq
//! engine run over real files. Inherited `AH_*` variables and the user's home
//! are replaced so no developer configuration leaks in.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const VALID_ENTRY: &str = "\
* FM1 lint reaches journal entries
:PROPERTIES:
:SCOPE: repo
:REPOS: agent-harbor
:REFS: agent-harbor@0123abc, specs/Manager-Agent.md#fm-areq26
:END:
`ah lint` validates entries against ah-lib/specs/manager-journal.schema.toml;
see agent-harbor@0123abc and specs/Manager-Agent.md#fm-areq26.
";

/// `VALID_ENTRY` without `:REFS:` and with a 20-line transcript body.
fn invalid_entry() -> String {
    let transcript: String = (1..=20).map(|n| format!("Transcript line {n}.\n")).collect();
    let header = VALID_ENTRY.replace(
        ":REFS: agent-harbor@0123abc, specs/Manager-Agent.md#fm-areq26\n",
        "",
    );
    let (header, _) = header.split_once(":END:\n").expect("fixture has a drawer");
    format!("{header}:END:\n{transcript}")
}

const REFS_ERROR: &str = "[ERROR] Line:1: Manager Journal :REFS: must be a non-empty, \
                          comma-separated list of artifact coordinates [manager-journal-entry.refs]";
const BODY_ERROR: &str = "[ERROR] Line:1: Manager Journal entry body must be 2-6 lines of text \
                          (found 20) [manager-journal-entry.body]";

struct Workspace {
    root: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Workspace {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("workspace root");
        std::fs::create_dir(root.path().join(".git")).expect("mark the repository root");
        Self {
            root,
            home: tempfile::tempdir().expect("isolated home"),
        }
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.root.path().join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write");
        path
    }

    /// Run the real `ah` with `args` from the workspace root.
    fn ah(&self, args: &[&str]) -> (Output, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (key, _) in
            std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("AH_"))
        {
            command.env_remove(key);
        }
        let home = self.home.path();
        let output = command
            .current_dir(self.root.path())
            .env("AH_HOME", home)
            .env("AH_LOG_LEVEL", "error")
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .env("ProgramData", home.join("program-data"))
            .env("NO_COLOR", "1")
            .env_remove("TMUX")
            .args(args)
            .reliable_output()
            .expect("ah runs");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        (output, stdout)
    }
}

fn describe(output: &Output, stdout: &str) -> String {
    format!(
        "status {:?}\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A valid entry passes and its rejection twin fails with the schema's
/// diagnostics, both when named explicitly and when discovered by a bare
/// `ah lint` under the default `.ah/manager-journal`; the root
/// `standing-state.org` header is not judged as an entry.
///
/// @tag manager-journal
/// @tag ah-cli
/// @tag integration
#[test]
fn test_ah_lint_validates_manager_journal_entries() {
    let workspace = Workspace::new();
    let valid = ".ah/manager-journal/2026/11/2026-11-13T09-30-00Z-valid.org";
    let invalid = ".ah/manager-journal/2026/11/2026-11-13T10-00-00Z-invalid.org";
    workspace.write(valid, VALID_ENTRY);
    // Not an entry: a free-form header that would fail every entry rule.
    workspace.write(
        ".ah/manager-journal/standing-state.org",
        "#+TITLE: Standing state\n",
    );

    let (output, stdout) = workspace.ah(&["lint", valid]);
    assert!(output.status.success(), "{}", describe(&output, &stdout));
    assert!(
        stdout.contains("1 file(s) checked, no issues found"),
        "{stdout}"
    );

    // Discovery control arm: only the valid entry exists, so bare lint passes.
    let (output, stdout) = workspace.ah(&["lint"]);
    assert!(output.status.success(), "{}", describe(&output, &stdout));
    assert!(
        stdout.contains("1 file(s) checked, no issues found"),
        "{stdout}"
    );

    workspace.write(invalid, &invalid_entry());
    let (output, stdout) = workspace.ah(&["lint", invalid]);
    assert!(!output.status.success(), "{}", describe(&output, &stdout));
    assert!(
        stdout.contains(REFS_ERROR),
        "{}",
        describe(&output, &stdout)
    );
    assert!(
        stdout.contains(BODY_ERROR),
        "{}",
        describe(&output, &stdout)
    );
    assert!(
        stdout.contains("2 error(s), 0 warning(s) in 1 file(s)"),
        "{stdout}"
    );

    let (output, stdout) = workspace.ah(&["lint"]);
    assert!(!output.status.success(), "{}", describe(&output, &stdout));
    assert!(
        stdout.contains("2 error(s), 0 warning(s) in 2 file(s)"),
        "{stdout}"
    );
}

/// A custom `manager-journal-dir` is where discovery looks: the invalid entry
/// is found there, while the same file under the unconfigured default
/// directory is not an entry at all. An `--ah-lib-overlay` schema then adds a
/// rule that rejects the otherwise valid entry, without rebuilding `ah`.
///
/// @tag manager-journal
/// @tag ah-cli
/// @tag integration
#[test]
fn test_ah_lint_journal_honours_configured_dir_and_overlay() {
    let workspace = Workspace::new();
    let config = workspace.write(
        "lint-config.toml",
        "[manager_agent.context]\nmanager-journal-dir = \"coordination/journal\"\n",
    );
    let config = config.to_str().expect("utf-8 path");
    workspace.write(
        "coordination/journal/2026/11/2026-11-13T10-00-00Z-bad.org",
        &invalid_entry(),
    );
    workspace.write(
        ".ah/manager-journal/2026/11/2026-11-13T10-00-00Z-bad.org",
        &invalid_entry(),
    );

    let (output, stdout) = workspace.ah(&["--config", config, "lint"]);
    assert!(!output.status.success(), "{}", describe(&output, &stdout));
    assert!(
        stdout.contains("coordination/journal/2026/11/2026-11-13T10-00-00Z-bad.org"),
        "{stdout}"
    );
    assert!(!stdout.contains(".ah/manager-journal"), "{stdout}");
    assert!(
        stdout.contains("2 error(s), 0 warning(s) in 1 file(s)"),
        "{stdout}"
    );

    // Overlay: the shipped schema plus one rule requiring a <repo>@<sha> ref.
    let shipped = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib/specs/manager-journal.schema.toml"),
    )
    .expect("shipped schema");
    let overlay_rule = "\n[[rules]]\nid = \"overlay.refs-name-a-commit\"\nselect = \".children[]\"\n\
                        assert = '.properties.refs | test(\"@[0-9a-f]{7,40}\")'\n\
                        message = \"Overlay: :REFS: must name a <repo>@<sha> coordinate\"\n\
                        line = \".property_lines.refs\"\n";
    workspace.write(
        "overlay/specs/manager-journal.schema.toml",
        &(shipped + overlay_rule),
    );
    let entry = "coordination/journal/2026/11/2026-11-13T11-00-00Z-no-commit.org";
    workspace.write(
        entry,
        &VALID_ENTRY
            .replace("agent-harbor@0123abc, ", "")
            .replace("agent-harbor@0123abc and ", ""),
    );

    let (output, stdout) = workspace.ah(&["--config", config, "lint", entry]);
    assert!(
        output.status.success(),
        "control arm: {}",
        describe(&output, &stdout)
    );

    let (output, stdout) = workspace.ah(&[
        "--config",
        config,
        "--ah-lib-overlay",
        "overlay",
        "lint",
        entry,
    ]);
    assert!(!output.status.success(), "{}", describe(&output, &stdout));
    assert!(
        stdout.contains(
            "[ERROR] Line:5: Overlay: :REFS: must name a <repo>@<sha> coordinate \
             [overlay.refs-name-a-commit]"
        ),
        "{}",
        describe(&output, &stdout)
    );

    // A malformed overlay is a configuration error, not a verdict on the file.
    workspace.write("broken/specs/manager-journal.schema.toml", "version = [");
    let (output, stdout) = workspace.ah(&[
        "--config",
        config,
        "--ah-lib-overlay",
        "broken",
        "lint",
        entry,
    ]);
    assert!(!output.status.success(), "{}", describe(&output, &stdout));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid ah-lib specs/manager-journal.schema.toml"),
        "{}",
        describe(&output, &stdout)
    );
}
