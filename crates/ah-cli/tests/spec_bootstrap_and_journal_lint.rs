// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah spec bootstrap-index` and `ah lint` over one multi-repo workspace.
//!
//! FM1's higher-layer check (`milestones/2026-10-28-Fleet-and-Campaign-Manager
//! .milestones.org`, `e2e_cli_spec_bootstrap_index_and_ah_lint_journal`): the
//! compiled `ah` generates the Workspace Index and the Manager Journal standing
//! state of a workspace with nested repositories, a rerun is byte-identical,
//! existing standing state survives a refresh, and `ah lint` in the same
//! workspace accepts valid journal entries and milestone files, rejects their
//! invalid twins with the schema diagnostics, and does not judge the generated
//! standing state as an entry. The contract is `specs/Spec-Index-Agent.md`
//! § "Workspace Index" and § "ah spec bootstrap-index".
//!
//! No mocks: the production binary, configuration loader, ah-lib loader and oq
//! engine run over real files in a temporary directory. Inherited `AH_*`
//! variables and the user's home are replaced so no developer configuration
//! leaks in. Every process's output goes to this test's own log file (printed
//! only when the test fails).

#[path = "common/failure_log.rs"]
mod failure_log;

use ah_process_output::ReliableOutput;
use failure_log::FailureLog;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The workspace's specification files, workspace-relative; Part 2 must link
/// each exactly once.
const FIXTURE_SPECS: &[&str] = &[
    "specs/Workspace-Overview.md",
    "ah-lib/specs/Shared Schema (v2).md",
    "product/specs/Architecture.md",
    "product/specs/api/Endpoints.md",
    "product/ah-lib/specs/Loops.md",
    "infra/specs/Runbooks.md",
];

const VALID_ENTRY: &str = "\
* Bootstrap index generated
:PROPERTIES:
:SCOPE: fleet
:REFS: .ah/workspace-index.md, specs/Spec-Index-Agent.md#ah-spec-bootstrap-index
:END:
`ah spec bootstrap-index` generated .ah/workspace-index.md for the fixture;
see specs/Spec-Index-Agent.md#ah-spec-bootstrap-index.
";

const REFS_ERROR: &str = "[ERROR] Line:1: Manager Journal :REFS: must be a non-empty, \
                          comma-separated list of artifact coordinates [manager-journal-entry.refs]";

const VALID_MILESTONES: &str = "\
#+TITLE: Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: Implement M1
  :last_updated: 2026-11-15
  :current_milestone: M1 (in progress)
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Exercise ah lint inside a bootstrapped workspace
  :related_specs: specs/Workspace-Overview.md
  :END:

* Milestones

** M1: First milestone
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [ ] Do the thing

*** Verification
    - test_name: test_the_thing
      description: Proves the thing
      status: pending
";

struct Workspace {
    root: tempfile::TempDir,
    home: tempfile::TempDir,
    log: FailureLog,
}

impl Workspace {
    fn new(log: FailureLog) -> Self {
        Self {
            root: tempfile::tempdir().expect("workspace root"),
            home: tempfile::tempdir().expect("isolated home"),
            log,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write");
        path
    }

    fn git_init(&mut self, relative: &str) {
        let dir = self.path(relative);
        std::fs::create_dir_all(&dir).expect("mkdir repository");
        let output = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&dir)
            .reliable_output()
            .expect("git runs");
        self.log.output(&format!("git init {relative}"), &output);
        assert!(output.status.success(), "git init {relative} failed");
    }

    /// The fixture: the workspace root repository and three nested ones (a
    /// product repository with `specs/` and `ah-lib/specs/`, an infra
    /// repository registered as a submodule-style `.git` file, and a repository
    /// with neither README nor specs), plus content that must not be indexed.
    fn populate(&mut self) {
        self.git_init("");
        self.write(
            "README.md",
            "# Fixture Workspace\n\nThe workspace root repository.\n",
        );
        self.write(
            "specs/Workspace-Overview.md",
            "# Workspace Overview\n\nHow the repositories fit.\n",
        );
        self.write(
            "ah-lib/specs/Shared Schema (v2).md",
            "# Shared Schema\n\nA name with spaces.\n",
        );
        self.git_init("product");
        self.write(
            "product/README.md",
            "# Product\n\nThe product repository.\n",
        );
        self.write(
            "product/specs/Architecture.md",
            "# Architecture\n\nComponents.\n",
        );
        self.write(
            "product/specs/api/Endpoints.md",
            "# Endpoints\n\nREST surface.\n",
        );
        self.write("product/specs/diagram.svg", "<svg/>\n");
        self.write(
            "product/ah-lib/specs/Loops.md",
            "# Loops\n\nWorkflow loops.\n",
        );
        self.write("product/docs/Guide.md", "# Not a spec\n");
        self.write("infra/.git", "gitdir: ../.git/modules/infra\n");
        self.write("infra/README", "Infrastructure source of truth.\n");
        self.write("infra/specs/Runbooks.md", "# Runbooks\n\nOperations.\n");
        self.git_init("empty");
        self.write("node_modules/dep/specs/Dependency.md", "# Dependency\n");
        self.write("product/target/specs/Build-Output.md", "# Build output\n");
    }

    /// Run the real `ah` with `args` from the workspace root.
    fn ah(&mut self, args: &[&str]) -> (Output, String) {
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
            .env("AH_LOG_FILE", home.join("ah.log"))
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .env("ProgramData", home.join("program-data"))
            .env("NO_COLOR", "1")
            .env_remove("TMUX")
            .args(args)
            .reliable_output()
            .expect("ah runs");
        self.log.output(&format!("ah {}", args.join(" ")), &output);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        (output, stdout)
    }

    fn read(&self, relative: &str) -> Vec<u8> {
        std::fs::read(self.path(relative)).unwrap_or_else(|e| panic!("read {relative}: {e}"))
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).expect("hex escape"));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).expect("UTF-8 destination")
}

/// Every Markdown link destination in `text`, decoded.
fn destinations(text: &str) -> Vec<String> {
    text.match_indices("](")
        .map(|(at, _)| {
            let rest = &text[at + 2..];
            percent_decode(&rest[..rest.find(')').expect("closed destination")])
        })
        .collect()
}

/// The compiled `ah spec bootstrap-index` creates both files, links every
/// fixture spec once, is byte-identical on a rerun, retains edited standing
/// state, and leaves a workspace in which `ah lint` accepts valid journal
/// entries and milestone files and rejects their invalid twins.
///
/// @tag spec
/// @tag manager-journal
/// @tag ah-cli
/// @tag integration
#[test]
fn e2e_cli_spec_bootstrap_index_and_ah_lint_journal() {
    let mut ws = Workspace::new(FailureLog::new(
        "spec_bootstrap_and_journal_lint",
        "e2e_cli_spec_bootstrap_index_and_ah_lint_journal",
    ));
    ws.populate();

    // First run: both files are created.
    let (output, stdout) = ws.ah(&["spec", "bootstrap-index"]);
    assert!(output.status.success(), "bootstrap-index failed: {stdout}");
    assert!(
        stdout.contains("Workspace Index created: ")
            && stdout.contains("(4 repositories, 6 specifications)")
            && stdout.contains("Standing state created: "),
        "{stdout}"
    );
    let index_bytes = ws.read(".ah/workspace-index.md");
    let standing_bytes = ws.read(".ah/manager-journal/standing-state.org");
    let index = String::from_utf8(index_bytes.clone()).expect("UTF-8 index");
    ws.log.note(&format!("generated index:\n{index}"));

    // Both parts, in order, each exactly once.
    assert!(
        index.starts_with("# Part 1 — Workspace & Project Overview\n"),
        "{index}"
    );
    assert_eq!(
        index.matches("\n# Part 2 — Specification Index\n").count(),
        1,
        "{index}"
    );
    let (part1, part2) = index.split_once("# Part 2 — Specification Index").expect("Part 2");

    // Vacuity guard: every fixture spec is linked exactly once in Part 2 and
    // every link resolves from the index's directory.
    let linked = destinations(part2);
    assert_eq!(linked.len(), FIXTURE_SPECS.len(), "{part2}");
    for spec in FIXTURE_SPECS {
        let destination = format!("../{spec}");
        assert_eq!(
            linked.iter().filter(|d| **d == destination).count(),
            1,
            "{spec} must be linked once:\n{part2}"
        );
    }
    for destination in destinations(&index) {
        assert!(
            ws.path(".ah").join(&destination).is_file(),
            "{destination} does not resolve"
        );
    }
    for repository in ["## `.`", "## `product`", "## `infra`", "## `empty`"] {
        assert!(
            part1.contains(&format!("{repository}\n")),
            "{repository} missing:\n{part1}"
        );
    }
    assert!(
        part1.contains("## `empty`\n\n- README: none\n- Specifications: none\n"),
        "{part1}"
    );
    for unowned in [
        "Dependency.md",
        "Build-Output.md",
        "Guide.md",
        "diagram.svg",
    ] {
        assert!(!index.contains(unowned), "{unowned} must not be indexed");
    }
    assert!(
        !index.contains(&*ws.root.path().to_string_lossy()),
        "the index must not contain a host path"
    );
    let standing = String::from_utf8(standing_bytes.clone()).expect("UTF-8 standing state");
    assert!(
        standing.starts_with(
            "* Standing State\n:PROPERTIES:\n:SCOPE: fleet\n:REFS: .ah/workspace-index.md\n:END:\n"
        ),
        "{standing}"
    );

    // Second run: byte-identical output, standing state retained.
    let (output, stdout) = ws.ah(&["spec", "bootstrap-index"]);
    assert!(output.status.success(), "rerun failed: {stdout}");
    assert!(
        stdout.contains("Workspace Index refreshed: ")
            && stdout.contains("Standing state retained: "),
        "{stdout}"
    );
    assert_eq!(ws.read(".ah/workspace-index.md"), index_bytes);
    assert_eq!(
        ws.read(".ah/manager-journal/standing-state.org"),
        standing_bytes
    );

    // `ah lint` in the bootstrapped workspace: the standing state is not an
    // entry, and a valid entry and milestone file pass.
    let valid_entry = ".ah/manager-journal/2026/11/2026-11-15T10-00-00Z-bootstrap.org";
    ws.write(valid_entry, VALID_ENTRY);
    let valid_milestones = "milestones/fixture.milestones.org";
    ws.write(valid_milestones, VALID_MILESTONES);
    let (output, stdout) = ws.ah(&["lint", valid_entry, valid_milestones]);
    assert!(output.status.success(), "valid files rejected: {stdout}");
    assert!(
        stdout.contains("2 file(s) checked, no issues found"),
        "{stdout}"
    );
    let (output, stdout) = ws.ah(&["lint"]);
    assert!(
        output.status.success(),
        "bare lint rejected the workspace: {stdout}"
    );
    assert!(
        stdout.contains("2 file(s) checked, no issues found"),
        "{stdout}"
    );

    // Invalid twins: the entry without :REFS:, the milestone file without
    // its title.
    let invalid_entry = ".ah/manager-journal/2026/11/2026-11-15T11-00-00Z-invalid.org";
    ws.write(
        invalid_entry,
        &VALID_ENTRY.replace(
            ":REFS: .ah/workspace-index.md, specs/Spec-Index-Agent.md#ah-spec-bootstrap-index\n",
            "",
        ),
    );
    let (output, stdout) = ws.ah(&["lint", invalid_entry]);
    assert!(
        !output.status.success(),
        "the invalid entry passed: {stdout}"
    );
    assert!(stdout.contains(REFS_ERROR), "{stdout}");
    let invalid_milestones = "milestones/untitled.milestones.org";
    ws.write(
        invalid_milestones,
        &VALID_MILESTONES.replace("#+TITLE: Fixture Milestones\n", ""),
    );
    let (output, stdout) = ws.ah(&["lint", invalid_milestones]);
    assert!(
        !output.status.success(),
        "the untitled milestone file passed: {stdout}"
    );
    assert!(
        stdout.contains("Missing #+TITLE [title.missing]"),
        "{stdout}"
    );

    // A refresh after a spec is added and the standing state is edited by
    // hand: the index gains the spec; the standing state keeps its bytes.
    let edited_standing = format!("{standing}Operator note kept verbatim.\n");
    ws.write(".ah/manager-journal/standing-state.org", &edited_standing);
    ws.write(
        "empty/specs/Late.md",
        "# Late\n\nAdded after the first run.\n",
    );
    let (output, stdout) = ws.ah(&["spec", "bootstrap-index"]);
    assert!(output.status.success(), "refresh failed: {stdout}");
    assert!(
        stdout.contains("Workspace Index refreshed: ")
            && stdout.contains("(4 repositories, 7 specifications)")
            && stdout.contains("Standing state retained: "),
        "{stdout}"
    );
    assert_eq!(
        ws.read(".ah/manager-journal/standing-state.org"),
        edited_standing.as_bytes()
    );
    let refreshed = String::from_utf8(ws.read(".ah/workspace-index.md")).expect("UTF-8");
    assert!(
        refreshed.contains("[`empty/specs/Late.md`](../empty/specs/Late.md)"),
        "{refreshed}"
    );
    // The journal entries written in between are untouched.
    assert_eq!(ws.read(valid_entry), VALID_ENTRY.as_bytes());
}

/// Rejection twins through the compiled CLI: an invalid `--workspace` and an
/// index output symlink fail with a nonzero status naming the path, and the
/// existing index keeps its bytes.
///
/// @tag spec
/// @tag ah-cli
/// @tag integration
#[test]
fn e2e_cli_spec_bootstrap_index_rejects_invalid_workspace_and_symlink_output() {
    let mut ws = Workspace::new(FailureLog::new(
        "spec_bootstrap_and_journal_lint",
        "e2e_cli_spec_bootstrap_index_rejects_invalid_workspace_and_symlink_output",
    ));
    ws.populate();
    let (output, stdout) = ws.ah(&["spec", "bootstrap-index"]);
    assert!(output.status.success(), "control run failed: {stdout}");
    let index = ws.read(".ah/workspace-index.md");

    let missing = ws.path("no-such-workspace");
    let missing_arg = missing.to_string_lossy().into_owned();
    let (output, _) = ws.ah(&["spec", "bootstrap-index", "--workspace", &missing_arg]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "a missing workspace was accepted");
    assert!(
        stderr.contains("invalid workspace") && stderr.contains(&missing_arg),
        "{stderr}"
    );
    assert!(!missing.exists());

    #[cfg(unix)]
    {
        let link = ws.path("index-link.md");
        std::os::unix::fs::symlink(Path::new("README.md"), &link).expect("symlink");
        let readme = ws.read("README.md");
        let (output, _) = ws.ah(&["spec", "bootstrap-index", "--output", "index-link.md"]);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!output.status.success(), "a symlink output was accepted");
        assert!(
            stderr.contains("it is a symlink") && stderr.contains("index-link.md"),
            "{stderr}"
        );
        assert_eq!(ws.read("README.md"), readme);
        assert!(std::fs::symlink_metadata(&link).expect("link").file_type().is_symlink());
    }
    assert_eq!(ws.read(".ah/workspace-index.md"), index);
}
