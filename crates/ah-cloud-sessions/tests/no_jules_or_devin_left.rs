// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M10 verification `no_jules_or_devin_left`
//! (`milestones/2026-12-15-Cloud-Environments.milestones.org`).
//!
//! specs/Cloud-Environments.md, CENV-AREQ6 and CENV-D6: Google Jules and Devin
//! are not supported, and "no `jules` or `devin` service, agent type or setup
//! script exists in the tree". This test scans every file tracked in the
//! repository and reports what the removal must not leave behind:
//!
//! * in code (`crates/`, `bins/`, `scripts/`, `tests/`, `electron-app/src/`,
//!   `webui/` and the extension-less files at the root, where the per-service
//!   setup scripts lived) any mention of either name, in a path or in the
//!   content: code has no reason to name a service it cannot run;
//! * in prose (`specs/`, the current `docs/`, the documentation site, the
//!   root and `public-repo/` documents and the published OpenAPI schema) an
//!   identifier of the retired surface: the `cloud-jules` agent type (any
//!   spelling), a Jules or Devin cloud adapter, a `*-setup` script of either,
//!   or the Jules CLI and API hosts.
//!
//! Prose may still name the products where the fact is about something else
//! (Antigravity's sandbox still mounts a `julesfs` pool; the WebUI benchmarks
//! study Devin's screens), which is why prose is held to identifiers only.
//! Recorded history is not scanned: milestone and issue files, `.org` files,
//! the archived, audit and research documents.
//!
//! No mocks: the scan reads the real tracked files through `git ls-files`.
//! The rules also run over planted sources, so each is shown able to fail
//! (vacuity guard) and the prose exemptions are shown to hold (negative
//! control).

use std::path::{Path, PathBuf};
use std::process::Command;

// `Command::output` is disallowed here (#681); this reads the output reliably.
use ah_process_output::ReliableOutput;

/// This file names the retired identifiers in its rules and fixtures.
const SELF: &str = "crates/ah-cloud-sessions/tests/no_jules_or_devin_left.rs";

/// The one approved mention: `(path, text the line contains, reason)`. Each
/// entry must still match a finding, so a removed mention cannot linger here.
const ALLOWED: &[(&str, &str, &str)] = &[(
    "crates/ah-config-types/src/llm_proxy.rs",
    "pub const RETIRED_AGENT_NAMES: &[&str] = &[\"cloud-jules\"];",
    "the retired name is dropped from a generated `llm-proxy.direct-agents` \
     list instead of refusing the whole configuration (CENV-M10, 2026-12-17)",
)];

/// Whether `finding` is an [`ALLOWED`] mention.
fn allowed(finding: &Finding) -> bool {
    ALLOWED
        .iter()
        .any(|(path, text, _)| finding.path == *path && finding.text.contains(text))
}

/// The retired product names, matched case-insensitively.
const NAMES: &[&str] = &["jules", "devin"];

/// Identifiers of the retired surface, matched case-insensitively after `-`,
/// `_` and spaces are removed, so `cloud-jules`, `CloudJules`, `cloud_jules`
/// and "Cloud Jules" all match `cloudjules`.
const PROSE_IDENTIFIERS: &[&str] = &[
    "cloudjules",
    "julescloud",
    "julessetup",
    "julesadapter",
    "jules.google",
    "@google/jules",
    "jules.googleapis",
    "clouddevin",
    "devincloud",
    "devinsetup",
    "devinadapter",
];

/// How strictly a tracked path is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Any mention of a retired name, in the path or the content.
    Code,
    /// Identifiers of the retired surface only.
    Prose,
    /// Not scanned: history, or outside the areas the requirement names.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    path: String,
    /// 0 for a finding in the path itself.
    line: usize,
    text: String,
}

fn scope_of(path: &str) -> Scope {
    let history = path == SELF
        || path.starts_with("milestones/")
        || path.starts_with("issues/")
        || path.starts_with("docs/archive/")
        || path.starts_with("docs/audits/")
        || path.starts_with("docs/research/")
        || path.ends_with(".org");
    if history {
        return Scope::Skipped;
    }
    let code_dirs = [
        "crates/",
        "bins/",
        "scripts/",
        "tests/",
        "electron-app/src/",
        "webui/",
    ];
    if code_dirs.iter().any(|d| path.starts_with(d)) {
        return Scope::Code;
    }
    if !path.contains('/') {
        // The root: extension-less files are the setup scripts and their
        // helpers; the rest are documents and tool configuration.
        return if path.contains('.') {
            if path.ends_with(".md") || path.ends_with(".txt") {
                Scope::Prose
            } else {
                Scope::Skipped
            }
        } else {
            Scope::Code
        };
    }
    let prose_dirs = [
        "specs/",
        "docs/",
        "apps/docs.agent-harbor.com/app/",
        "public-repo/",
    ];
    if prose_dirs.iter().any(|d| path.starts_with(d)) {
        return Scope::Prose;
    }
    Scope::Skipped
}

fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The findings of one tracked file, given its content (`None` when it is
/// not UTF-8 text, in which case only the path is checked).
fn scan(path: &str, content: Option<&str>) -> Vec<Finding> {
    let mut out = Vec::new();
    match scope_of(path) {
        Scope::Skipped => {}
        Scope::Code => {
            let lower = path.to_lowercase();
            if NAMES.iter().any(|n| lower.contains(n)) {
                out.push(Finding {
                    path: path.to_string(),
                    line: 0,
                    text: path.to_string(),
                });
            }
            for (i, line) in content.unwrap_or("").lines().enumerate() {
                let lower = line.to_lowercase();
                if NAMES.iter().any(|n| lower.contains(n)) {
                    out.push(Finding {
                        path: path.to_string(),
                        line: i + 1,
                        text: line.trim().to_string(),
                    });
                }
            }
        }
        Scope::Prose => {
            for (i, line) in content.unwrap_or("").lines().enumerate() {
                let squashed = squash(line);
                if PROSE_IDENTIFIERS.iter().any(|id| squashed.contains(id)) {
                    out.push(Finding {
                        path: path.to_string(),
                        line: i + 1,
                        text: line.trim().to_string(),
                    });
                }
            }
        }
    }
    out
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root exists")
}

fn tracked_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(["ls-files", "-z"])
        .reliable_output()
        .expect("run `git ls-files`; git is a prerequisite of this repository");
    assert!(
        out.status.success(),
        "`git ls-files` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("tracked paths are UTF-8")
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// A unique log file for this test's output (AGENTS.md § Test writing
/// guidelines).
fn log_path(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ah-cloud-sessions-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("findings.log")
}

#[test]
fn no_jules_or_devin_left() {
    let root = repo_root();
    let files = tracked_files(&root);
    let mut findings = Vec::new();
    let (mut code, mut prose) = (0usize, 0usize);
    for path in &files {
        let scope = scope_of(path);
        match scope {
            Scope::Code => code += 1,
            Scope::Prose => prose += 1,
            Scope::Skipped => continue,
        }
        // A tracked file deleted in the working tree is no longer there.
        let Ok(bytes) = std::fs::read(root.join(path)) else {
            continue;
        };
        let content = String::from_utf8(bytes).ok();
        findings.extend(scan(path, content.as_deref()));
    }

    // Every allowance still names a real mention.
    for (path, text, reason) in ALLOWED {
        assert!(
            findings.iter().any(|f| f.path == *path && f.text.contains(text)),
            "stale allowance ({reason}): {path} no longer contains {text:?}"
        );
    }
    findings.retain(|f| !allowed(f));

    // Vacuity guard: the scan saw the areas it is meant to cover.
    assert!(code > 1000, "only {code} code files were scanned");
    assert!(prose > 100, "only {prose} prose files were scanned");
    assert!(
        files.iter().any(|p| p == "crates/ah-domain-types/src/agent.rs"),
        "the agent type list is not among the scanned files"
    );

    if !findings.is_empty() {
        let log = log_path("no_jules_or_devin_left");
        let report: String = findings
            .iter()
            .map(|f| format!("{}:{}: {}\n", f.path, f.line, f.text))
            .collect();
        std::fs::write(&log, &report).unwrap();
        panic!(
            "{} Jules or Devin references are left (CENV-AREQ6); full list in {} ({} bytes). First: {}",
            findings.len(),
            log.display(),
            report.len(),
            report.lines().next().unwrap_or_default()
        );
    }
}

/// Each rule fails on a planted reference: the agent type, an adapter class,
/// a setup script at the root, and the identifiers in a spec.
#[test]
fn no_jules_or_devin_left_rules_catch_planted_references() {
    let planted: &[(&str, &str)] = &[
        ("crates/ah-domain-types/src/agent.rs", "    CloudJules,\n"),
        (
            "scripts/cloud-agents/adapter.ts",
            "export class DevinAdapter {}\n",
        ),
        (
            "docs/Component-Architecture.md",
            "`jules.rs::GoogleJulesAdapter`\n",
        ),
        ("electron-app/src/main/automation-rpc.ts", "  | 'jules';\n"),
        ("specs/CLI/task.md", "- `cloud-jules`: Google Jules\n"),
        (
            "docs/Cloud-Coding-CLI.md",
            "ah task cloud submit --agent jules-cloud\n",
        ),
        ("specs/Setup.md", "run `devin-setup` first\n"),
        ("public-repo/api/openapi.json", "          \"CloudJules\"\n"),
    ];
    for (path, content) in planted {
        assert_eq!(
            scan(path, Some(content)).len(),
            1,
            "{path}: {content:?} was not caught"
        );
    }
    // A root setup script is caught by its name alone.
    assert!(!scan("jules-setup", Some("#!/usr/bin/env bash\n")).is_empty());
    assert!(!scan("crates/x/src/devin.rs", Some("")).is_empty());
}

/// Prose that names the products for another fact, history, and code that
/// names neither pass.
#[test]
fn no_jules_or_devin_left_negative_control() {
    let clean: &[(&str, &str)] = &[
        (
            "specs/3rd-Party-Agents/AntiGravity-Cloud.md",
            "a `julesfs` virtiofs pool\n",
        ),
        (
            "specs/Design-System/WebUI/benchmarks.md",
            "| Devin | 8 | 8 | 0 |\n",
        ),
        (
            "specs/3rd-Party-Agents/OpenHands.md",
            "OpenHands (formerly OpenDevin)\n",
        ),
        // The requirement that names the retired products.
        (
            "specs/Cloud-Environments.md",
            "Google Jules (read-only since 2026-11-11) and Devin\n",
        ),
        (
            "milestones/2026-12-15-Cloud-Environments.milestones.org",
            "`cloud-jules`\n",
        ),
        ("issues/2026-12-04-jules-parallel.org", "CloudJules\n"),
        (
            "docs/archive/milestone-status/Cloud-Providers/Jules.md",
            "GoogleJulesAdapter\n",
        ),
        ("crates/ah-domain-types/src/agent.rs", "    CloudCursor,\n"),
        (".cspell.json", "\"Devin\",\n"),
        (SELF, "cloud-jules\n"),
    ];
    for (path, content) in clean {
        assert_eq!(
            scan(path, Some(content)),
            Vec::new(),
            "{path}: {content:?} was reported"
        );
    }
}
