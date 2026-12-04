// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP3**: standard practice content
//! (`milestones/2026-10-06-Enabled-Practices.milestones.org`;
//! `specs/Enabled-Practices.md` § "The Standard Practice Set").
//!
//! EP3 moved the spec-driven guidance out of the ah-lib base and role prompts
//! into the default-enabled `spec-driven-development` practice, and added the
//! opt-in `feature-branches`, `agents-branch-workflow` and `reprobuild`
//! practices. The cells here check what a session's agent receives:
//!
//! - **The guidance is preserved.** The oracle is the base and role prompts as
//!   they were before the extraction, `git show <commit>:ah-lib/<path>` at a
//!   fixed commit, stored under
//!   `tests/fixtures/enabled-practices-ep3/pre-extraction/` with each file's git
//!   blob id in its `SOURCE.toml`. Every cell recomputes those ids from the
//!   stored bytes, so the oracle is exactly what git holds at that commit
//!   (`git rev-parse <commit>:ah-lib/<path>` reproduces each id) and needs no
//!   repository history, which a shallow CI checkout lacks. No guidance text is
//!   typed into this file: the cells compare every line the old prompts carried
//!   against the prompt the agent receives now.
//! - **The branching rules agree with the policy.** The `agents-branch-workflow`
//!   fragment is hand-written; it is checked against the pinned snapshot of the
//!   Metacraft branching policy in `fixtures/metacraft-branching-policy/`,
//!   whose `SOURCE.toml` records the source commit and a SHA-256 per file
//!   (`just refresh-branching-policy-snapshot` writes both).
//!
//! # Stand-ins
//!
//! One, in the launch cells: the `claude` executable is a shell script pinned
//! through the production `AH_CLAUDE_BINARY` seam (as in
//! `agent_launch_developer_caches.rs`). It answers the version probe, records
//! the text the launcher passes on `--append-system-prompt` (the `lite` tier)
//! or `--system-prompt` (the `full` tier), and exits. Running the real Claude
//! Code needs credentials and a provider, and what this milestone governs ends
//! at the system text Agent Harbor hands the agent. Everything before that is
//! real: the `ah claude --role` launcher over a temporary `AH_HOME`, its
//! configuration files, the built-in Extensions' default-enablement layer, the
//! launch's enablement resolution, prompt assembly over the embedded ah-lib,
//! and delivery on the agent's system-prompt channel. Per-scope enablement is
//! written by the real `ah extensions disable` command.
//!
//! The branching-policy cell assembles the built-in practice through the
//! assembly API (`ah_prompt_assembly::assemble`, as EP2's golden cell does),
//! once per repository class; it needs no launch.
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/enabled-practices-ep3/` and prints the path only on
//! failure.

// The launch cells are Unix-only (the stand-in agent is a shell script), so on
// Windows only the branching-policy cell is built and the launch helpers are
// unused there.
#![cfg_attr(not(unix), allow(dead_code))]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use ah_process_output::ReliableOutput;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_extensions::builtin::BuiltinCatalog;
use ah_lib_loader::AhLib;
use ah_prompt_assembly::role::BUILT_IN_ROLES;
use ah_prompt_assembly::{AssemblyExtension, AssemblyRequest, assemble};
use ah_workflows::prompt_program::PromptProgramRuntime;
use failure_log::FailureLog;
use serde_json::json;
use sha2::Digest as _;

const SUITE: &str = "enabled-practices-ep3";

/// The practice EP3 extracted the guidance into.
const SPEC_DRIVEN: &str = "spec-driven-development";

/// The delivery tiers, and the `prompts.system-prompt-mode` that selects each
/// for Claude Code (which has both channels).
const TIERS: [&str; 2] = ["lite", "full"];

// ---------------------------------------------------------------------------
// The pre-extraction oracle
// ---------------------------------------------------------------------------

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The repository's `ah-lib/`, the source the `ah` binary embeds.
fn ah_lib_source() -> PathBuf {
    manifest_dir().join("../../ah-lib")
}

/// The git object id of a blob with `bytes` as content: SHA-1 over
/// `blob <length>\0<bytes>` (<https://git-scm.com/book/en/v2/Git-Internals-Git-Objects>).
fn git_blob_id(bytes: &[u8]) -> String {
    use sha1::Digest as _;
    let mut hasher = sha1::Sha1::new();
    hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
    hasher.update(bytes);
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The ah-lib base and role prompts at the commit before the extraction, by
/// ah-lib-relative path, each verified against its recorded git blob id.
struct PreExtraction {
    commit: String,
    files: BTreeMap<String, String>,
}

impl PreExtraction {
    fn load(log: &mut FailureLog) -> Self {
        let dir = manifest_dir().join("tests/fixtures/enabled-practices-ep3/pre-extraction");
        let source: toml::Table = fs::read_to_string(dir.join("SOURCE.toml"))
            .expect("read the pre-extraction SOURCE.toml")
            .parse()
            .expect("parse the pre-extraction SOURCE.toml");
        let commit = source["commit"].as_str().expect("commit").to_string();
        assert!(
            commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit()),
            "the oracle names a full commit id: {commit}"
        );
        let mut files = BTreeMap::new();
        for entry in source["files"].as_array().expect("[[files]]") {
            let path = entry["path"].as_str().expect("path");
            let blob = entry["blob"].as_str().expect("blob");
            let bytes = fs::read(dir.join(format!("{path}.golden")))
                .unwrap_or_else(|error| panic!("read the oracle copy of {path}: {error}"));
            assert_eq!(
                git_blob_id(&bytes),
                blob,
                "the oracle copy of ah-lib/{path} is not the blob {commit} holds"
            );
            files.insert(
                path.to_string(),
                String::from_utf8(bytes).expect("UTF-8 prompt"),
            );
        }
        // The oracle covers every prompt a built-in role is assembled from.
        let mut expected: BTreeSet<String> =
            TIERS.iter().map(|tier| format!("AH-{tier}-system-prompt.md")).collect();
        for role in BUILT_IN_ROLES {
            for tier in TIERS {
                expected.insert(format!("roles/{role}/{tier}-prompt.md"));
            }
        }
        assert_eq!(
            files.keys().cloned().collect::<BTreeSet<_>>(),
            expected,
            "the oracle holds exactly the base prompts and every built-in role prompt"
        );
        log.note(&format!(
            "oracle: {} files at {commit}, every blob id verified",
            files.len()
        ));
        Self { commit, files }
    }

    /// The two prompts a `role` session at `tier` was assembled from.
    fn sources(&self, role: &str, tier: &str) -> [(String, &str); 2] {
        let base = format!("AH-{tier}-system-prompt.md");
        let role_path = format!("roles/{role}/{tier}-prompt.md");
        [
            (base.clone(), self.files[&base].as_str()),
            (role_path.clone(), self.files[&role_path].as_str()),
        ]
    }
}

/// Lines the extraction rewrote rather than moved: each mixed spec-driven
/// guidance into another instruction, which stayed. The guidance part moved
/// into the practice; the rest stayed in the prompt as a shorter line. These
/// five are the only old lines the cells do not look for verbatim.
/// `(file, a substring that identifies the old line, the guidance span, the
/// line the current prompt carries in its place)`; the cells check that the
/// anchor matches exactly one old line, that the span is part of it and that
/// the kept line is a line of the current ah-lib file, so neither is invented
/// here. A delivered prompt must carry both the span and the kept line.
const SPLIT_LINES: &[(&str, &str, &str, &str)] = &[
    (
        "AH-full-system-prompt.md",
        "Note the greppable milestone ID",
        "greppable milestone ID (e.g. `AUTH-M1`)",
        "Read the `.milestones.org` file. Note the milestone ID, deliverables, and verification criteria.",
    ),
    (
        "AH-lite-system-prompt.md",
        "`ah spec new <brief>` / `ah spec refine`:",
        "Draft or harden specifications before writing code",
        "`ah spec new <brief>` / `ah spec refine`: Draft or harden specifications.",
    ),
    (
        "AH-lite-system-prompt.md",
        "`ah plan new <brief>` / `ah plan refine <file>`:",
        "execution plans with greppable milestone IDs",
        "`ah plan new <brief>` / `ah plan refine <file>`: Generate or update `.milestones.org` execution plans.",
    ),
    (
        "roles/implementation/full-prompt.md",
        "**Locate & Ground**",
        "the governing `specs/`",
        "**Locate & Ground**: Read `Repository-Layout.md` and `Glossary.md`.",
    ),
    (
        "roles/planning/full-prompt.md",
        "Enforce greppable milestone IDs",
        "Enforce greppable milestone IDs (`SUBSYSTEM-M#`)",
        "Enforce complexity classifications (`:complexity: small|medium|large`) and deliverable checklists `[ ]`.",
    ),
];

/// One old prompt line, as the cells compare it.
enum Guidance {
    /// A whole line, normalized ([`normalize`]).
    Line(String),
    /// The guidance part of a rewritten line ([`SPLIT_LINES`]).
    Span(&'static str),
}

/// A prompt line without what a move may change: indentation, its heading
/// marks and its list marker or number (a moved line is renumbered, and a
/// line of a numbered list may become a bullet). `None` for a blank line and
/// for an include marker, which assembly expands in place.
fn normalize(line: &str) -> Option<String> {
    let mut text = line.trim();
    if text.is_empty() || text.starts_with("<!-- ah-lib:include") {
        return None;
    }
    text = text.trim_start_matches('#').trim_start();
    if let Some(rest) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
        text = rest;
    } else {
        let digits = text.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 {
            if let Some(rest) = text[digits..].strip_prefix(". ") {
                text = rest;
            }
        }
    }
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn normalized_lines(text: &str) -> BTreeSet<String> {
    text.lines().filter_map(normalize).collect()
}

/// Every line of the old prompts a `role` session at `tier` received, as
/// [`Guidance`], with the file it came from. A rewritten line contributes its
/// guidance span and the line kept in its place.
fn old_guidance(oracle: &PreExtraction, role: &str, tier: &str) -> Vec<(String, Guidance)> {
    let mut lines = Vec::new();
    for (path, text) in oracle.sources(role, tier) {
        for raw in text.lines() {
            let split = SPLIT_LINES
                .iter()
                .find(|(file, anchor, ..)| *file == path && raw.contains(anchor));
            match split {
                Some((_, _, span, kept)) => {
                    assert!(
                        raw.contains(span),
                        "{path}: the split span '{span}' is not part of the old line '{raw}'"
                    );
                    lines.push((path.clone(), Guidance::Span(span)));
                    lines.push((
                        path.clone(),
                        Guidance::Line(normalize(kept).expect("a kept line has text")),
                    ));
                }
                None => {
                    if let Some(line) = normalize(raw) {
                        lines.push((path.clone(), Guidance::Line(line)));
                    }
                }
            }
        }
    }
    lines
}

/// Every split anchor matches exactly one line of its oracle file, and every
/// kept line is a line of the current ah-lib file.
fn assert_split_anchors(oracle: &PreExtraction) {
    for (file, anchor, _, kept) in SPLIT_LINES {
        let matches = oracle.files[*file].lines().filter(|line| line.contains(anchor)).count();
        assert_eq!(
            matches, 1,
            "the split anchor '{anchor}' matches {matches} lines of {file}"
        );
        let current = fs::read_to_string(ah_lib_source().join(file))
            .unwrap_or_else(|error| panic!("read ah-lib/{file}: {error}"));
        assert!(
            normalized_lines(&current).contains(&normalize(kept).expect("a kept line has text")),
            "ah-lib/{file} does not carry the kept line '{kept}'"
        );
    }
}

/// The lines of `path` the extraction took out: old lines (normalized) that
/// the current ah-lib file no longer has, plus the file's split spans.
fn moved_guidance(oracle: &PreExtraction, path: &str) -> Vec<Guidance> {
    let current = fs::read_to_string(ah_lib_source().join(path))
        .unwrap_or_else(|error| panic!("read ah-lib/{path}: {error}"));
    let current = normalized_lines(&current);
    let mut moved = Vec::new();
    for raw in oracle.files[path].lines() {
        if let Some((_, _, span, _)) = SPLIT_LINES
            .iter()
            .find(|(file, anchor, ..)| *file == path && raw.contains(anchor))
        {
            moved.push(Guidance::Span(span));
        } else if let Some(line) = normalize(raw) {
            if !current.contains(&line) {
                moved.push(Guidance::Line(line));
            }
        }
    }
    moved
}

/// The old lines of `path` that the `spec-driven-development` practice now
/// carries (they are in one of its fragment files), plus the file's split
/// spans: the spec-first guidance, whether or not a copy of it was also left
/// behind in the current ah-lib file.
fn practice_guidance(oracle: &PreExtraction, path: &str) -> Vec<Guidance> {
    let prompts = ah_lib_source().join(format!("extensions/{SPEC_DRIVEN}/prompts"));
    let mut fragment_lines = BTreeSet::new();
    for entry in fs::read_dir(&prompts).expect("read the practice's fragments") {
        let text = fs::read_to_string(entry.expect("entry").path()).expect("read a fragment");
        fragment_lines.extend(normalized_lines(&text));
    }
    let mut guidance = Vec::new();
    for raw in oracle.files[path].lines() {
        if let Some((_, _, span, _)) = SPLIT_LINES
            .iter()
            .find(|(file, anchor, ..)| *file == path && raw.contains(anchor))
        {
            guidance.push(Guidance::Span(span));
        } else if let Some(line) = normalize(raw) {
            if fragment_lines.contains(&line) {
                guidance.push(Guidance::Line(line));
            }
        }
    }
    guidance
}

fn guidance_in(guidance: &Guidance, text: &str, lines: &BTreeSet<String>) -> bool {
    match guidance {
        Guidance::Line(line) => lines.contains(line),
        Guidance::Span(span) => text.contains(span),
    }
}

fn describe(guidance: &Guidance) -> &str {
    match guidance {
        Guidance::Line(line) => line,
        Guidance::Span(span) => span,
    }
}

// ---------------------------------------------------------------------------
// Launching through the real CLI
// ---------------------------------------------------------------------------

/// An isolated `AH_HOME`, a developer home, a git repository and the stand-in
/// `claude` that records the system text it is given.
#[cfg(unix)]
struct Launcher {
    _root: tempfile::TempDir,
    ah_home: PathBuf,
    developer_home: PathBuf,
    repo: PathBuf,
    agent: PathBuf,
    observed: PathBuf,
}

/// The system text a launch delivered and the channel it used.
#[cfg(unix)]
struct Delivered {
    text: String,
    /// `append` (`--append-system-prompt`) or `replace` (`--system-prompt`).
    channel: String,
}

#[cfg(unix)]
impl Launcher {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().canonicalize().expect("canonical tempdir");
        let ah_home = base.join("ah-home");
        let developer_home = base.join("developer-home");
        let repo = base.join("repo");
        let observed = base.join("observed");
        for dir in [&ah_home, &developer_home, &observed] {
            fs::create_dir_all(dir).expect("create fixture directory");
        }
        init_git_repo(&repo);
        let agent = base.join("fake-claude");
        let out = observed.display();
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo '2.1.0 (Claude Code)'; exit 0; fi\n\
                 channel=none\n\
                 previous=\n\
                 for argument in \"$@\"; do\n\
                 \x20 case \"$previous\" in\n\
                 \x20   --append-system-prompt) printf '%s' \"$argument\" > \"{out}/system.txt\"; channel=append ;;\n\
                 \x20   --system-prompt) printf '%s' \"$argument\" > \"{out}/system.txt\"; channel=replace ;;\n\
                 \x20 esac\n\
                 \x20 previous=\"$argument\"\n\
                 done\n\
                 printf '%s' \"$channel\" > \"{out}/channel.txt\"\n\
                 exit 0\n"
            ),
        )
        .expect("write the stand-in claude");
        let launcher = Self {
            _root: root,
            ah_home,
            developer_home,
            repo,
            agent,
            observed,
        };
        launcher.write_user("");
        launcher
    }

    fn user_config(&self) -> PathBuf {
        self.ah_home.join("config.toml")
    }

    fn write_user(&self, contents: &str) {
        fs::write(self.user_config(), contents).expect("write the user configuration");
    }

    /// A command for the `ah` binary with this fixture's homes and nothing of
    /// the runner's own session, server or repository context.
    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        for key in [
            "AH_API_BASE_URL",
            "AH_REMOTE_SERVER",
            "AH_REST_BASE_URL",
            "AH_DAEMON_DB_PATH",
            "AH_LIB_DIR",
            "AH_SESSION_ID",
            "AH_BRANCH_ID",
            "AH_BRANCH_PATH",
            "AH_BRANCH_EXEC_PATH",
            "AH_BRANCH_EXEC_INODE",
            "AH_BRANCH_PROVIDER",
            "AH_BRANCH_TASK_ID",
            "AH_SNAPSHOT_PROVIDER",
            "IN_AGENT_SHELL",
            "_AH_TEST_HOME",
        ] {
            command.env_remove(key);
        }
        let git: Vec<_> = std::env::vars_os()
            .map(|(key, _)| key)
            .filter(|key| key.to_string_lossy().to_ascii_uppercase().starts_with("GIT_"))
            .collect();
        for key in git {
            command.env_remove(key);
        }
        command
            .current_dir(&self.repo)
            .env("HOME", &self.developer_home)
            .env("AH_HOME", &self.ah_home)
            .env("AH_CACHE_HOME", self.ah_home.join("cache"))
            .env("AH_LOG_LEVEL", "error");
        command
    }

    /// `ah extensions <args…>` against this fixture's user scope.
    fn extensions(&self, log: &mut FailureLog, args: &[&str]) {
        let output = self
            .command()
            .arg("extensions")
            .args(args)
            .reliable_output()
            .expect("run ah extensions");
        log.output(&format!("ah extensions {}", args.join(" ")), &output);
        assert!(
            output.status.success(),
            "ah extensions {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Launch `ah claude --role <role>` at `tier` over the current user
    /// configuration (with `prompts.system-prompt-mode` set for the tier) and
    /// answer what the agent received, or the launch's stderr when it was
    /// refused.
    fn launch(&self, log: &mut FailureLog, role: &str, tier: &str) -> Result<Delivered, String> {
        let config = fs::read_to_string(self.user_config()).expect("read the user configuration");
        let tiered = format!(
            "{}\n[prompts]\nsystem-prompt-mode = \"{tier}\"\n",
            strip_prompts(&config)
        );
        fs::write(self.user_config(), &tiered).expect("write the tier");
        for file in ["system.txt", "channel.txt"] {
            let _ = fs::remove_file(self.observed.join(file));
        }
        let output = self
            .command()
            .args([
                "claude",
                "--role",
                role,
                "--no-record",
                "--non-interactive",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--cwd",
            ])
            .arg(&self.repo)
            .arg("EP3 fixture task")
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_CLAUDE_BINARY", &self.agent)
            .reliable_output()
            .expect("run ah claude");
        fs::write(self.user_config(), &config).expect("restore the user configuration");
        log.output(&format!("ah claude --role {role} ({tier})"), &output);
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if !output.status.success() {
            return Err(stderr);
        }
        let channel = fs::read_to_string(self.observed.join("channel.txt"))
            .map_err(|error| format!("the agent never ran ({error}): {stderr}"))?;
        let text = fs::read_to_string(self.observed.join("system.txt"))
            .map_err(|error| format!("no system text reached the agent ({error}): {stderr}"))?;
        log.note(&format!(
            "{role}/{tier}: {channel}, {} bytes of system text",
            text.len()
        ));
        Ok(Delivered { text, channel })
    }

    /// [`Self::launch`] that must succeed, on the tier's own channel.
    fn delivered(&self, log: &mut FailureLog, role: &str, tier: &str) -> String {
        let delivered = self
            .launch(log, role, tier)
            .unwrap_or_else(|stderr| panic!("{role}/{tier}: the launch failed: {stderr}"));
        assert_eq!(
            delivered.channel,
            if tier == "full" { "replace" } else { "append" },
            "{role}/{tier}: the tier's system-prompt channel"
        );
        delivered.text
    }
}

/// `config` without a `[prompts]` table the fixture added for a tier.
fn strip_prompts(config: &str) -> String {
    match config.find("\n[prompts]\n") {
        Some(at) => config[..at].to_string(),
        None => config.to_string(),
    }
}

fn init_git_repo(path: &Path) {
    fs::create_dir_all(path).expect("create repo");
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(path)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .reliable_output()
            .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    fs::write(path.join("README.md"), "scratch\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
}

// ---------------------------------------------------------------------------
// The branching-policy snapshot
// ---------------------------------------------------------------------------

/// The committed snapshot of the Metacraft branching policy.
fn snapshot_dir() -> PathBuf {
    manifest_dir().join("../../fixtures/metacraft-branching-policy")
}

/// The two documents the snapshot pins.
const SNAPSHOT_FILES: [&str; 2] = ["branching-policy.md", "how-to-promote-agents-to-dev.md"];

/// How the policy's mainline table names each `repository-class` of the
/// practice. A row the practice does not model, or a class with no row, is a
/// disagreement.
const POLICY_CLASS_LABELS: [(&str, &str); 4] = [
    ("Product repositories", "product"),
    ("Specification repositories", "specification"),
    ("Infrastructure repositories", "infrastructure"),
    ("Product-adapted third-party forks", "third-party-fork"),
];

/// The SHA-256 provenance check: `SOURCE.toml` names the repository, the
/// `latest` branch and a full commit, and the hash recorded for each pinned
/// file matches the committed file. Answers each problem found.
fn snapshot_source_problems(dir: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let source: toml::Table = match fs::read_to_string(dir.join("SOURCE.toml"))
        .map_err(|error| error.to_string())
        .and_then(|text| text.parse().map_err(|error: toml::de::Error| error.to_string()))
    {
        Ok(table) => table,
        Err(error) => return vec![format!("SOURCE.toml is unreadable: {error}")],
    };
    let field = |key: &str| source.get(key).and_then(toml::Value::as_str).unwrap_or_default();
    if !field("repository").starts_with("https://") {
        problems.push(format!(
            "SOURCE.toml repository '{}' is not a URL",
            field("repository")
        ));
    }
    if field("branch") != "latest" {
        problems.push(format!(
            "SOURCE.toml branch is '{}', not latest",
            field("branch")
        ));
    }
    let commit = field("commit");
    if commit.len() != 40 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        problems.push(format!("SOURCE.toml commit '{commit}' is not a full id"));
    }
    let mut recorded = BTreeSet::new();
    for entry in source.get("files").and_then(toml::Value::as_array).into_iter().flatten() {
        let path = entry.get("path").and_then(toml::Value::as_str).unwrap_or_default();
        let sha = entry.get("sha256").and_then(toml::Value::as_str).unwrap_or_default();
        recorded.insert(path.to_string());
        match fs::read(dir.join(path)) {
            Ok(bytes) => {
                let actual = hex(&sha2::Sha256::digest(&bytes));
                if actual != sha {
                    problems.push(format!(
                        "{path}: SOURCE.toml records sha256 {sha}, the file is {actual}"
                    ));
                }
            }
            Err(error) => problems.push(format!("{path}: {error}")),
        }
    }
    let expected: BTreeSet<String> = SNAPSHOT_FILES.iter().map(|f| (*f).to_string()).collect();
    if recorded != expected {
        problems.push(format!("SOURCE.toml pins {recorded:?}, not {expected:?}"));
    }
    problems
}

/// The cells of a Markdown table row, trimmed; `None` for a non-row line and
/// for a header separator.
fn table_cells(line: &str) -> Option<Vec<String>> {
    let line = line.trim();
    if !line.starts_with('|') || !line.ends_with('|') {
        return None;
    }
    let cells: Vec<String> =
        line.trim_matches('|').split('|').map(|cell| cell.trim().to_string()).collect();
    if cells.iter().all(|cell| cell.chars().all(|c| matches!(c, '-' | ':' | ' '))) {
        return None;
    }
    Some(cells)
}

/// The two-column table rows of the `## <heading>` section of `document`,
/// header row excluded.
fn section_table(document: &str, heading: &str) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut inside = false;
    let mut header_seen = false;
    for line in document.lines() {
        if line.starts_with("## ") {
            inside = line.trim() == format!("## {heading}");
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(cells) = table_cells(line) {
            if !header_seen {
                header_seen = true;
                continue;
            }
            if cells.len() >= 2 {
                rows.push((cells[0].clone(), cells[1].clone()));
            }
        }
    }
    rows
}

/// A branch a policy table gives a class: one named branch (`` `dev` ``), or
/// a description (the forks' "the product-named branch").
#[derive(Debug, PartialEq)]
enum PolicyBranch {
    Named(String),
    Described(String),
}

fn policy_branch(cell: &str) -> PolicyBranch {
    let cell = cell.trim();
    if cell.len() > 2
        && cell.starts_with('`')
        && cell.ends_with('`')
        && !cell[1..cell.len() - 1].contains('`')
    {
        return PolicyBranch::Named(cell[1..cell.len() - 1].to_string());
    }
    // Drop an example: "the product-named branch (e.g. `codetracer`)".
    let described = cell.split(" (e.g.").next().unwrap_or(cell).trim();
    PolicyBranch::Described(described.to_string())
}

fn branch_matches(cell: &str, expected: &PolicyBranch) -> bool {
    match expected {
        PolicyBranch::Named(name) => cell.trim() == format!("`{name}`"),
        PolicyBranch::Described(text) => cell.contains(text.as_str()),
    }
}

/// What the policy says that the practice must state, from the snapshot.
struct PolicyFacts {
    /// Mainline per practice class.
    mainlines: BTreeMap<String, PolicyBranch>,
    /// Agent landing branch per practice class.
    landing: BTreeMap<String, PolicyBranch>,
}

/// Read the snapshot's facts; disagreements in the snapshot itself (a class
/// the practice does not model, a rule the policy no longer states) are
/// pushed onto `problems`.
fn policy_facts(dir: &Path, problems: &mut Vec<String>) -> PolicyFacts {
    let policy = fs::read_to_string(dir.join("branching-policy.md")).unwrap_or_default();
    let promotion =
        fs::read_to_string(dir.join("how-to-promote-agents-to-dev.md")).unwrap_or_default();
    let class_of = |label: &str| {
        POLICY_CLASS_LABELS
            .iter()
            .find(|(policy_label, _)| *policy_label == label)
            .map(|(_, class)| (*class).to_string())
    };

    let mut mainlines = BTreeMap::new();
    for (label, cell) in section_table(&policy, "Mainline Branch") {
        match class_of(&label) {
            Some(class) => {
                mainlines.insert(class, policy_branch(&cell));
            }
            None => problems.push(format!(
                "the policy's mainline table names the class '{label}', which the practice's \
                 repository-class does not model"
            )),
        }
    }
    for (_, class) in POLICY_CLASS_LABELS {
        if !mainlines.contains_key(class) {
            problems.push(format!(
                "the policy's mainline table has no row for '{class}'"
            ));
        }
    }

    // "Product repositories" → `agents`; "All other classes" → the mainline.
    let mut landing = BTreeMap::new();
    for (label, cell) in section_table(&policy, "Agent Landing Branch") {
        let branch = policy_branch(&cell);
        if label == "All other classes" {
            for (_, class) in POLICY_CLASS_LABELS {
                landing.entry(class.to_string()).or_insert_with(|| {
                    PolicyBranch::Described(match &branch {
                        PolicyBranch::Named(name) => format!("`{name}`"),
                        PolicyBranch::Described(text) => text.clone(),
                    })
                });
            }
        } else {
            match class_of(&label) {
                Some(class) => {
                    landing.insert(class, branch);
                }
                None => problems.push(format!(
                    "the policy's agent landing table names '{label}', which the practice does \
                     not model"
                )),
            }
        }
    }
    if landing.len() != POLICY_CLASS_LABELS.len() {
        problems.push(format!(
            "the policy's agent landing table covers {:?}, not every class",
            landing.keys().collect::<Vec<_>>()
        ));
    }

    if !promotion.contains("`agents-to-dev-<YYYY-MM-DD>`") {
        problems.push(
            "the promotion procedure no longer names the `agents-to-dev-<YYYY-MM-DD>` branch"
                .to_string(),
        );
    }
    for rule in ["**Merge commit only**", "`gh pr merge <N> --merge`"] {
        if !policy.contains(rule) {
            problems.push(format!(
                "the branching policy no longer states the merge-commit-only rule ({rule})"
            ));
        }
    }
    PolicyFacts { mainlines, landing }
}

/// Every disagreement between the snapshot in `dir` and the
/// `agents-branch-workflow` fragment rendered for each repository class.
fn policy_disagreements(dir: &Path, rendered: &BTreeMap<String, String>) -> Vec<String> {
    let mut problems = Vec::new();
    let facts = policy_facts(dir, &mut problems);
    for (class, text) in rendered {
        if !text.contains(&format!("This repository's class is `{class}`.")) {
            problems.push(format!(
                "{class}: the fragment does not state the repository's class"
            ));
        }
        let row = text
            .lines()
            .filter_map(table_cells)
            .find(|cells| cells.first().is_some_and(|cell| *cell == format!("`{class}`")));
        match (row, facts.mainlines.get(class), facts.landing.get(class)) {
            (Some(cells), Some(mainline), Some(landing)) if cells.len() >= 3 => {
                if !branch_matches(&cells[1], mainline) {
                    problems.push(format!(
                        "{class}: the fragment's mainline is {}, the policy's is {mainline:?}",
                        cells[1]
                    ));
                }
                if !branch_matches(&cells[2], landing) {
                    problems.push(format!(
                        "{class}: the fragment's agent landing branch is {}, the policy's is \
                         {landing:?}",
                        cells[2]
                    ));
                }
            }
            (None, ..) => problems.push(format!("{class}: the fragment has no row for the class")),
            _ => {}
        }
        if !text.contains("`agents-to-dev-<YYYY-MM-DD>`") {
            problems.push(format!(
                "{class}: the fragment does not name the `agents-to-dev-<YYYY-MM-DD>` promotion"
            ));
        }
        if !text.contains("merge commit only") || !text.contains("`gh pr merge <N> --merge`") {
            problems.push(format!(
                "{class}: the fragment does not state the merge-commit-only rule"
            ));
        }
    }
    problems
}

/// The built-in Extension `name`, materialized under `cache` and loaded for
/// assembly with `options`.
fn load_builtin(
    ah_lib: &AhLib,
    cache: &Path,
    name: &str,
    options: &[(&str, &str)],
) -> AssemblyExtension {
    let catalog = BuiltinCatalog::discover(ah_lib).with_cache_root(cache.to_path_buf());
    assert!(
        catalog.problems().is_empty(),
        "built-in problems: {:?}",
        catalog.problems()
    );
    let dir = catalog
        .materialized_dir(name)
        .expect("materialize the built-in")
        .unwrap_or_else(|| panic!("ah-lib ships the built-in {name}"));
    AssemblyExtension::load(
        &dir,
        options.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect(),
        "built-in",
    )
    .expect("load the built-in")
}

/// The `agents-branch-workflow` fragment as assembled for an `implementation`
/// session of `class`: the system text from the fragment's heading to the
/// role prompt.
fn rendered_branching_fragment(ah_lib: &AhLib, cache: &Path, class: &str) -> String {
    let practice = load_builtin(
        ah_lib,
        cache,
        "agents-branch-workflow",
        &[("repository-class", class)],
    );
    let config = json!({ "prompts": { "system-prompt-mode": "lite" } });
    let runtime = PromptProgramRuntime::of_current_process();
    let snapshot = assemble(&AssemblyRequest {
        role: Some("implementation"),
        agent: AgentSoftware::Claude,
        config: &config,
        extensions: std::slice::from_ref(&practice),
        task_extensions: Vec::new(),
        per_task_options: &BTreeMap::new(),
        role_selections: &BTreeMap::new(),
        config_origin: &|_| None,
        ah_lib,
        runtime: &runtime,
        virtual_files: None,
    })
    .unwrap_or_else(|error| panic!("{class}: assembly failed: {error:#}"));
    let text = snapshot.system_text;
    let start = text
        .find("## Branching: The Agents Branch Workflow")
        .unwrap_or_else(|| panic!("{class}: the fragment is in the system text"));
    let role_heading = ah_lib
        .role_prompt("implementation", "lite")
        .expect("the implementation role prompt")
        .lines()
        .next()
        .expect("a heading")
        .to_string();
    let end = text.find(&role_heading).expect("the role prompt follows");
    assert!(
        start < end,
        "{class}: a base fragment precedes the role prompt"
    );
    text[start..end].to_string()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create the copy");
    for entry in fs::read_dir(from).expect("read the snapshot") {
        let entry = entry.expect("entry");
        fs::copy(entry.path(), to.join(entry.file_name())).expect("copy a snapshot file");
    }
}

// ---------------------------------------------------------------------------
// Verification entries
// ---------------------------------------------------------------------------

/// With default enablement (an empty user configuration: the built-in layer
/// enables `spec-driven-development`), every built-in role's prompt, at both
/// tiers, carries every line the pre-extraction base and role prompts gave it.
/// Lines that stayed are found as they were; lines the extraction moved are
/// found in the practice's fragments; a rewritten line's guidance span is
/// found in the practice.
///
/// Anti-vacuity: every role and tier has moved guidance (the extraction
/// happened, so the cell is not comparing the old prompt with itself), and the
/// delivered text names the practice.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[cfg(unix)]
#[test]
fn e2e_practices_default_guidance_preserved() {
    let mut log = FailureLog::new(SUITE, "e2e_practices_default_guidance_preserved");
    let oracle = PreExtraction::load(&mut log);
    assert_split_anchors(&oracle);
    let launcher = Launcher::new();
    let mut missing = Vec::new();
    let mut checked = 0usize;
    for role in BUILT_IN_ROLES {
        for tier in TIERS {
            let text = launcher.delivered(&mut log, role, tier);
            let lines = normalized_lines(&text);
            let moved: usize = oracle
                .sources(role, tier)
                .iter()
                .map(|(path, _)| moved_guidance(&oracle, path).len())
                .sum();
            assert!(
                moved > 0,
                "{role}/{tier}: no guidance moved out of its prompts, so the cell would compare \
                 the old prompt with itself"
            );
            assert!(
                text.contains(&format!("the `{SPEC_DRIVEN}` practice")),
                "{role}/{tier}: the default-enabled practice contributes"
            );
            for (path, guidance) in old_guidance(&oracle, role, tier) {
                checked += 1;
                if !guidance_in(&guidance, &text, &lines) {
                    missing.push(format!("{role}/{tier} ({path}): {}", describe(&guidance)));
                }
            }
            log.note(&format!("{role}/{tier}: {moved} moved lines"));
        }
    }
    log.note(&format!(
        "checked {checked} old lines against {} launches (oracle commit {})",
        BUILT_IN_ROLES.len() * TIERS.len(),
        oracle.commit
    ));
    assert!(checked > 0, "the oracle has lines");
    assert!(
        missing.is_empty(),
        "guidance the pre-extraction prompts carried is missing from the assembled prompt:\n{}",
        missing.join("\n")
    );
}

/// For each `repository-class`, the rendered `agents-branch-workflow`
/// fragment states the mainline and the agent landing branch the snapshot's
/// tables give that class, the `agents-to-dev-<YYYY-MM-DD>` promotion name
/// and the merge-commit-only rule. A copy of the snapshot with one mainline
/// changed makes the check fail; the hashes in `SOURCE.toml` match the
/// committed files, and a copy with one byte changed fails that check.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[test]
fn e2e_practices_branching_policy_agreement() {
    let mut log = FailureLog::new(SUITE, "e2e_practices_branching_policy_agreement");
    let snapshot = snapshot_dir();
    let problems = snapshot_source_problems(&snapshot);
    assert!(
        problems.is_empty(),
        "the snapshot's provenance does not verify:\n{}",
        problems.join("\n")
    );

    let ah_lib = AhLib::embedded();
    let temp = tempfile::tempdir().expect("tempdir");
    let cache = temp.path().join("builtin-cache");
    let classes = load_builtin(
        &ah_lib,
        &cache,
        "agents-branch-workflow",
        &[("repository-class", "product")],
    )
    .manifest
    .option("repository-class")
    .expect("the practice declares repository-class")
    .enum_values
    .clone();
    assert_eq!(
        classes.iter().cloned().collect::<BTreeSet<_>>(),
        POLICY_CLASS_LABELS
            .iter()
            .map(|(_, class)| (*class).to_string())
            .collect::<BTreeSet<String>>(),
        "the practice's classes are the ones the policy defines"
    );
    let rendered: BTreeMap<String, String> = classes
        .iter()
        .map(|class| {
            (
                class.clone(),
                rendered_branching_fragment(&ah_lib, &cache, class),
            )
        })
        .collect();
    for (class, text) in &rendered {
        log.note(&format!("--- rendered for {class} ---\n{text}"));
    }
    let problems = policy_disagreements(&snapshot, &rendered);
    assert!(
        problems.is_empty(),
        "the agents-branch-workflow fragment disagrees with the pinned policy:\n{}",
        problems.join("\n")
    );

    // Negative: the snapshot with the product mainline changed.
    let changed = temp.path().join("changed-mainline");
    copy_dir(&snapshot, &changed);
    let policy_path = changed.join("branching-policy.md");
    let policy = fs::read_to_string(&policy_path).expect("read the copy");
    let row = "| Product repositories | `dev` |";
    assert_eq!(
        policy.matches(row).count(),
        1,
        "the snapshot's mainline table has one product row"
    );
    fs::write(
        &policy_path,
        policy.replace(row, "| Product repositories | `main` |"),
    )
    .expect("change the copy");
    let problems = policy_disagreements(&changed, &rendered);
    log.note(&format!("changed mainline: {problems:?}"));
    assert!(
        problems
            .iter()
            .any(|problem| problem.starts_with("product:") && problem.contains("main")),
        "a changed product mainline makes the agreement check fail: {problems:?}"
    );
    // …and the changed copy no longer matches its recorded hash.
    let problems = snapshot_source_problems(&changed);
    log.note(&format!("changed copy provenance: {problems:?}"));
    assert!(
        problems
            .iter()
            .any(|problem| problem.starts_with("branching-policy.md: SOURCE.toml records sha256")),
        "the SOURCE.toml hash check catches a changed file: {problems:?}"
    );
}

/// With `spec-driven-development` disabled at user scope (written by
/// `ah extensions disable`), every built-in role's prompt, at both tiers,
/// lacks every pre-extraction line the practice now carries (and every line
/// the extraction took out of the prompts), names no spec-driven concept, and
/// still carries every milestone closure-gate line of the pre-extraction base
/// prompt. The prompt is then exactly the base and role prompts: the same text
/// the assembly API gives with no Extension at all.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[cfg(unix)]
#[test]
fn e2e_practices_spec_driven_disabled_keeps_protocol_rules() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_practices_spec_driven_disabled_keeps_protocol_rules",
    );
    let oracle = PreExtraction::load(&mut log);
    assert_split_anchors(&oracle);
    let launcher = Launcher::new();
    launcher.extensions(&mut log, &["disable", SPEC_DRIVEN, "--scope", "user"]);
    let written: toml::Table = fs::read_to_string(launcher.user_config())
        .expect("read the user configuration")
        .parse()
        .expect("parse the user configuration");
    assert_eq!(
        written["extensions"][SPEC_DRIVEN]["enabled"].as_bool(),
        Some(false),
        "ah extensions disable wrote the user-scope key: {written:?}"
    );

    let ah_lib = AhLib::embedded();
    let runtime = PromptProgramRuntime::of_current_process();
    for role in BUILT_IN_ROLES {
        for tier in TIERS {
            let text = launcher.delivered(&mut log, role, tier);
            let lines = normalized_lines(&text);
            let mut moved = Vec::new();
            for (path, _) in oracle.sources(role, tier) {
                moved.extend(moved_guidance(&oracle, &path));
                moved.extend(practice_guidance(&oracle, &path));
            }
            assert!(!moved.is_empty(), "{role}/{tier}: guidance moved");
            let leaked: Vec<&str> = moved
                .iter()
                .filter(|guidance| guidance_in(guidance, &text, &lines))
                .map(describe)
                .collect();
            assert!(
                leaked.is_empty(),
                "{role}/{tier}: spec-first guidance reached a session with the practice disabled: \
                 {leaked:?}"
            );
            for marker in [
                "spec-driven",
                "greppable",
                "target reality",
                "specification first",
            ] {
                assert!(
                    !text.to_lowercase().contains(marker),
                    "{role}/{tier}: '{marker}' is still in the prompt with the practice disabled"
                );
            }

            // The closure gate, from the pre-extraction base prompt.
            let base = &oracle.files[&format!("AH-{tier}-system-prompt.md")];
            let gate: Vec<String> = base
                .lines()
                .filter(|line| line.contains("ah milestone complete") || line.contains(":status:"))
                .filter_map(normalize)
                .collect();
            assert!(
                !gate.is_empty(),
                "{tier}: the old base prompt states the gate"
            );
            for line in &gate {
                assert!(
                    lines.contains(line),
                    "{role}/{tier}: the closure-gate rule '{line}' is missing"
                );
            }

            // Nothing else contributes: the text is the base and role prompts.
            let bare = assemble(&AssemblyRequest {
                role: Some(role),
                agent: AgentSoftware::Claude,
                config: &json!({ "prompts": { "system-prompt-mode": tier } }),
                extensions: &[],
                task_extensions: Vec::new(),
                per_task_options: &BTreeMap::new(),
                role_selections: &BTreeMap::new(),
                config_origin: &|_| None,
                ah_lib: &ah_lib,
                runtime: &runtime,
                virtual_files: None,
            })
            .expect("assemble with no Extension");
            assert_eq!(
                text, bare.system_text,
                "{role}/{tier}: with the practice disabled the prompt is the base and role prompts"
            );
        }
    }
}

/// The branching and build practices appear only when selected, in any
/// combination of one branching model and the build tool, and change nothing
/// else in the prompt; a user who selects neither gets exactly the default
/// prompt. The two branching models are exclusive, so selecting both is
/// refused before launch, naming both. The practices' fragments are limited to
/// the roles that land and verify work: a `research` session is unchanged by
/// every selection.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[cfg(unix)]
#[test]
fn e2e_practices_branching_and_build_independent() {
    let mut log = FailureLog::new(SUITE, "e2e_practices_branching_and_build_independent");
    let launcher = Launcher::new();
    // A practice's fragment as it is assembled: the file with its options
    // interpolated, trimmed (the assembly joins parts by one blank line).
    let fragment = |practice: &str, file: &str| {
        fs::read_to_string(ah_lib_source().join(format!("extensions/{practice}/prompts/{file}")))
            .expect("read the fragment")
            .replace("${options.repository-class}", "product")
            .trim()
            .to_string()
    };
    let practices = [
        (
            "feature-branches",
            fragment("feature-branches", "branching-rules.md"),
            "",
        ),
        (
            "agents-branch-workflow",
            fragment("agents-branch-workflow", "branching-rules.md"),
            "\n[extensions.agents-branch-workflow.options]\nrepository-class = \"product\"\n",
        ),
        ("reprobuild", fragment("reprobuild", "build-rules.md"), ""),
    ];
    let config_for = |selected: &[&str]| {
        let mut config = String::new();
        for (name, _, options) in &practices {
            if selected.contains(name) {
                config.push_str(&format!("[extensions.{name}]\nenabled = true\n{options}\n"));
            }
        }
        config
    };

    for tier in TIERS {
        launcher.write_user("");
        let baseline = launcher.delivered(&mut log, "implementation", tier);
        // Selecting neither, explicitly, is the default.
        launcher.write_user(
            "[extensions.feature-branches]\nenabled = false\n\n\
             [extensions.agents-branch-workflow]\nenabled = false\n\n\
             [extensions.reprobuild]\nenabled = false\n",
        );
        assert_eq!(
            launcher.delivered(&mut log, "implementation", tier),
            baseline,
            "{tier}: a user selecting neither sees the default prompt"
        );
        for (name, text, _) in &practices {
            assert!(
                !baseline.contains(text.as_str()),
                "{tier}: {name} is not in the default prompt"
            );
        }

        let combinations: [&[&str]; 5] = [
            &["feature-branches"],
            &["agents-branch-workflow"],
            &["reprobuild"],
            &["feature-branches", "reprobuild"],
            &["agents-branch-workflow", "reprobuild"],
        ];
        for selected in combinations {
            launcher.write_user(&config_for(selected));
            let text = launcher.delivered(&mut log, "implementation", tier);
            let mut without = text.clone();
            for (name, fragment_text, _) in &practices {
                let present = text.contains(fragment_text.as_str());
                assert_eq!(
                    present,
                    selected.contains(name),
                    "{tier} {selected:?}: {name} appears exactly when selected"
                );
                if present {
                    without = without.replacen(&format!("\n\n{fragment_text}"), "", 1);
                }
            }
            assert_eq!(
                without, baseline,
                "{tier} {selected:?}: the selection adds its fragments and changes nothing else"
            );
            // A research session is not given branching or build rules.
            if tier == "lite" {
                let research = launcher.delivered(&mut log, "research", tier);
                launcher.write_user("");
                assert_eq!(
                    research,
                    launcher.delivered(&mut log, "research", tier),
                    "{selected:?}: a research session is unchanged"
                );
            }
        }
    }

    // The two branching models fill one exclusive slot.
    launcher.write_user(&config_for(&["feature-branches", "agents-branch-workflow"]));
    let stderr = match launcher.launch(&mut log, "implementation", "lite") {
        Ok(_) => panic!("two branching-model providers launched"),
        Err(stderr) => stderr,
    };
    assert!(
        stderr.contains("branching-model")
            && stderr.contains("feature-branches")
            && stderr.contains("agents-branch-workflow"),
        "the refusal names the slot and both providers: {stderr}"
    );
}

/// `just refresh-branching-policy-snapshot`'s script refuses a checkout that
/// is not on `latest` (a detached HEAD included) or has uncommitted or
/// untracked changes, writing nothing; from a clean `latest` it copies both
/// documents and writes a `SOURCE.toml` that the provenance check accepts.
/// Runs the real script against real git repositories with an `origin`
/// remote.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[cfg(unix)]
#[test]
fn refresh_branching_policy_snapshot_refuses_dirty_or_non_latest_checkouts() {
    let mut log = FailureLog::new(
        SUITE,
        "refresh_branching_policy_snapshot_refuses_dirty_or_non_latest_checkouts",
    );
    let temp = tempfile::tempdir().expect("tempdir");
    let checkout = temp.path().join("metacraft-dev-guidelines");
    init_git_repo(&checkout);
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&checkout)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .reliable_output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    fs::create_dir_all(checkout.join("policies")).expect("policies");
    for file in SNAPSHOT_FILES {
        fs::write(checkout.join("policies").join(file), format!("# {file}\n")).expect("policy");
    }
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "policies"]);
    git(&["branch", "-M", "latest"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/metacraft-labs/metacraft-dev-guidelines.git",
    ]);
    let script = manifest_dir().join("../../scripts/refresh-branching-policy-snapshot.sh");
    let refresh = |log: &mut FailureLog, dest: &Path| {
        let output = std::process::Command::new("bash")
            .arg(&script)
            .arg(&checkout)
            .arg(dest)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .reliable_output()
            .expect("run the refresh script");
        log.output(&format!("refresh into {}", dest.display()), &output);
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    };

    // Not on `latest`.
    git(&["checkout", "-q", "-b", "topic"]);
    let dest = temp.path().join("not-latest");
    let (ok, stderr) = refresh(&mut log, &dest);
    assert!(!ok && stderr.contains("'topic', not 'latest'"), "{stderr}");
    assert!(!dest.exists(), "a refused refresh writes nothing");
    // A detached HEAD.
    git(&["checkout", "-q", "--detach", "latest"]);
    let (ok, stderr) = refresh(&mut log, &dest);
    assert!(!ok && stderr.contains("a detached HEAD"), "{stderr}");
    assert!(!dest.exists());
    git(&["checkout", "-q", "latest"]);
    // Uncommitted, then untracked changes.
    fs::write(checkout.join("policies/branching-policy.md"), "# edited\n").expect("edit");
    let (ok, stderr) = refresh(&mut log, &dest);
    assert!(
        !ok && stderr.contains("uncommitted or untracked"),
        "{stderr}"
    );
    git(&["checkout", "-q", "--", "policies/branching-policy.md"]);
    fs::write(checkout.join("stray.txt"), "stray\n").expect("stray");
    let (ok, stderr) = refresh(&mut log, &dest);
    assert!(!ok && stderr.contains("stray.txt"), "{stderr}");
    assert!(!dest.exists());
    fs::remove_file(checkout.join("stray.txt")).expect("remove stray");

    // A clean `latest`.
    let (ok, stderr) = refresh(&mut log, &dest);
    assert!(ok, "{stderr}");
    for file in SNAPSHOT_FILES {
        assert_eq!(
            fs::read_to_string(dest.join(file)).expect("copied"),
            format!("# {file}\n")
        );
    }
    let problems = snapshot_source_problems(&dest);
    assert!(problems.is_empty(), "{problems:?}");
    let source: toml::Table = fs::read_to_string(dest.join("SOURCE.toml"))
        .expect("SOURCE.toml")
        .parse()
        .expect("parse SOURCE.toml");
    assert_eq!(
        source["repository"].as_str(),
        Some("https://github.com/metacraft-labs/metacraft-dev-guidelines")
    );
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&checkout)
        .reliable_output()
        .expect("rev-parse");
    assert_eq!(
        source["commit"].as_str(),
        Some(String::from_utf8_lossy(&head.stdout).trim()),
        "SOURCE.toml records the checkout's commit"
    );
}
