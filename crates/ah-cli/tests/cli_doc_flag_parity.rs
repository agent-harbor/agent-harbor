// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `specs/Public/CLI.md` and the binary must agree about which flags exist.
//!
//! This campaign has found the same defect shape four times in `CLI.md` alone —
//! a flag the document describes as usable that the binary answers with
//! `unexpected argument`, and flags the binary accepts that the document never
//! mentions. A doc that promises a flag nobody implemented is worse than no doc,
//! because it sends a reader to a remedy that does not exist; and a flag the doc
//! omits is a capability nobody can find. Both directions are drift, so both are
//! asserted here.
//!
//! Three rules, all checked against the REAL `--help` of the REAL binary:
//!
//! 1. **Documented ⇒ accepted.** Every flag declared as an `OPTIONS` entry in a
//!    command's fenced block must be accepted by that command.
//! 2. **Accepted ⇒ documented.** Every long flag the command accepts must be
//!    declared in its block, or be one of the flags `CLI.md` documents once
//!    globally (`### Global Behavior and Flags`) instead of on every command.
//! 3. **Withdrawn ⇒ refused.** A flag the block explicitly records as
//!    `NOT IMPLEMENTED` must actually be refused. A negative claim in a document
//!    is still a claim, and this is what stops `--parallel` being quietly
//!    resurrected in the binary while the doc still says it does not exist — or
//!    the note outliving an implementation.
//!
//! **The `OPTIONS`-entry convention.** A "declared" flag is one that begins an
//! option entry: exactly two leading spaces, then the flag (optionally after a
//! short alias, `-f, --file`). Prose inside the block that merely *mentions* a
//! flag — a cross-reference in `DESCRIPTION`, the reason paragraph under a
//! `NOT IMPLEMENTED` note — is deliberately NOT a declaration. Anything else
//! would make rule 3 unwritable: the paragraph explaining why `--parallel` does
//! not exist names `--parallel`.
//!
//! **Scope.** The table below is the enforced set, not the whole CLI. It starts
//! at `ah implement` (M32's contract) and `ah review milestone` (the other half
//! of the same milestone). Adding a command is one row — and every row added
//! this way has found drift, so add rows.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A documented command: the `CLI.md` heading that owns its fenced block, and
/// the argv that reaches it.
struct DocumentedCommand {
    /// Exact `CLI.md` heading line owning the reference block.
    heading: &'static str,
    /// Argv prefix, before `--help`.
    argv: &'static [&'static str],
}

const COMMANDS: &[DocumentedCommand] = &[
    DocumentedCommand {
        heading: "#### ah implement (milestone execution)",
        argv: &["implement"],
    },
    DocumentedCommand {
        heading: "#### ah review milestone",
        argv: &["review", "milestone"],
    },
    // Added to prove the table extends and that adding a row finds drift:
    // `--status-gate` was accepted and undocumented until this row was written.
    DocumentedCommand {
        heading: "#### ah lint",
        argv: &["lint"],
    },
    // Fleet Connect M4's two resident-mode switches. Both are documented by one
    // block, because they are one contract with two subjects, and both accept
    // the same single flag.
    DocumentedCommand {
        heading: "#### ah daemon autostart / ah daemon remote-tasks",
        argv: &["daemon", "autostart"],
    },
    DocumentedCommand {
        heading: "#### ah daemon autostart / ah daemon remote-tasks",
        argv: &["daemon", "remote-tasks"],
    },
];

/// Flags every clap command carries; documenting them per command would be
/// noise, and their absence from a block is not drift.
const UNIVERSAL: &[&str] = &["--help", "--version"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("resolve repo root from CARGO_MANIFEST_DIR")
}

fn ah_binary() -> String {
    option_env!("CARGO_BIN_EXE_ah")
        .map(str::to_string)
        .unwrap_or_else(|| "target/debug/ah".to_string())
}

/// Every long flag named on `line`, in order of appearance.
fn long_flags_in(line: &str) -> Vec<String> {
    let bytes: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < bytes.len() {
        let starts_token = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if starts_token
            && bytes[i] == '-'
            && bytes[i + 1] == '-'
            && bytes[i + 2].is_ascii_alphanumeric()
        {
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == '-') {
                j += 1;
            }
            // A trailing `-` is punctuation (an em-dash-ish hyphen), not part of
            // the flag.
            let mut end = j;
            while end > i + 2 && bytes[end - 1] == '-' {
                end -= 1;
            }
            out.push(bytes[i..end].iter().collect::<String>());
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// The first fenced code block following `heading`.
fn fenced_block(cli_md: &str, heading: &str) -> Vec<String> {
    let lines: Vec<&str> = cli_md.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim_end() == heading)
        .unwrap_or_else(|| panic!("`CLI.md` has no heading {heading:?}"));
    let open = lines[start..]
        .iter()
        .position(|l| l.starts_with("```"))
        .unwrap_or_else(|| panic!("no fenced block follows {heading:?} in CLI.md"))
        + start;
    let close = lines[open + 1..]
        .iter()
        .position(|l| l.starts_with("```"))
        .unwrap_or_else(|| panic!("unterminated fenced block under {heading:?} in CLI.md"))
        + open
        + 1;
    lines[open + 1..close].iter().map(|l| l.to_string()).collect()
}

/// Flags DECLARED as `OPTIONS` entries — see the module comment for why a prose
/// mention does not count.
fn declared_options(block: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in block {
        if !line.starts_with("  ") || line.starts_with("   ") {
            continue;
        }
        let trimmed = line.trim_start();
        if !trimmed.starts_with('-') {
            continue;
        }
        // Consume the flag spec — flags, short aliases and `<VALUE>`
        // placeholders — and stop at the first descriptive word.
        for token in trimmed.split_whitespace() {
            let is_spec = token.starts_with('-') || token.starts_with('<') || token == "/";
            if !is_spec {
                break;
            }
            if token.starts_with("--") {
                out.extend(long_flags_in(token));
            }
        }
    }
    out
}

/// Flags the block records as explicitly absent (`NOT IMPLEMENTED: `--x``).
fn withdrawn_flags(block: &[String]) -> BTreeSet<String> {
    block
        .iter()
        .filter(|line| line.contains("NOT IMPLEMENTED") || line.contains("NOT ACCEPTED TODAY"))
        .flat_map(|line| long_flags_in(line))
        .collect()
}

/// The flags `CLI.md` documents once, globally, rather than on each command:
/// the `- Actual top-level global flags:` sub-list plus the shared REST-client
/// sentence. Parsed rather than hardcoded, so this test cannot drift from the
/// document it is guarding.
fn globally_documented(cli_md: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = cli_md.lines().collect();
    let mut out = BTreeSet::new();

    let head = lines
        .iter()
        .position(|l| l.trim() == "- Actual top-level global flags:")
        .expect("`CLI.md` no longer lists `- Actual top-level global flags:`");
    for line in &lines[head + 1..] {
        if !line.starts_with("  - `--") {
            break;
        }
        out.extend(long_flags_in(line).into_iter().take(1));
    }

    let shared = lines
        .iter()
        .find(|l| l.starts_with("- Shared REST client flags"))
        .expect("`CLI.md` no longer documents the shared REST client flags");
    out.extend(long_flags_in(shared));

    assert!(
        out.contains("--repo") && out.contains("--json") && out.contains("--remote-server"),
        "the global-flag list parsed out of CLI.md looks wrong: {out:?}"
    );
    out
}

/// Long flags the binary actually accepts for `argv`, read off its own `--help`.
fn accepted_flags(bin: &str, argv: &[&str]) -> BTreeSet<String> {
    let mut cmd = Command::new(bin);
    cmd.args(argv).arg("--help");
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("running `ah {} --help` failed: {e}", argv.join(" ")));
    assert!(
        out.status.success(),
        "`ah {} --help` exited {:?}",
        argv.join(" "),
        out.status.code()
    );
    let help = String::from_utf8_lossy(&out.stdout);
    let mut flags = BTreeSet::new();
    for line in help.lines() {
        // clap indents each option entry; the flag spec is the first thing on
        // the line. Descriptions are indented further and are not entries.
        let trimmed = line.trim_start();
        if line == trimmed || !trimmed.starts_with('-') {
            continue;
        }
        for token in trimmed.split_whitespace() {
            if !(token.starts_with('-') || token.starts_with('<')) {
                break;
            }
            if token.starts_with("--") {
                flags.extend(long_flags_in(token));
            }
        }
    }
    flags
}

#[test]
fn every_flag_cli_md_documents_is_accepted_and_every_flag_accepted_is_documented() {
    let root = repo_root();
    let cli_md = std::fs::read_to_string(root.join("specs/Public/CLI.md"))
        .expect("read specs/Public/CLI.md");
    let bin = ah_binary();
    let globals = globally_documented(&cli_md);

    let mut failures: Vec<String> = Vec::new();

    for command in COMMANDS {
        let name = command.argv.join(" ");
        let block = fenced_block(&cli_md, command.heading);
        let declared = declared_options(&block);
        let withdrawn = withdrawn_flags(&block);
        let accepted = accepted_flags(&bin, command.argv);

        assert!(
            !declared.is_empty(),
            "parsed no OPTIONS entries out of CLI.md's `ah {name}` block — the parser or the doc's shape changed"
        );
        assert!(
            !accepted.is_empty(),
            "parsed no flags out of `ah {name} --help`"
        );

        // Rule 1: documented ⇒ accepted.
        let promised_but_absent: Vec<&String> =
            declared.iter().filter(|f| !accepted.contains(*f)).collect();
        if !promised_but_absent.is_empty() {
            failures.push(format!(
                "`ah {name}`: CLI.md documents {promised_but_absent:?} but the binary rejects them. \
                 Implement the flag, or move it under a `NOT IMPLEMENTED:` note that says so."
            ));
        }

        // Rule 2: accepted ⇒ documented.
        let present_but_undocumented: Vec<&String> = accepted
            .iter()
            .filter(|f| {
                !declared.contains(*f) && !globals.contains(*f) && !UNIVERSAL.contains(&f.as_str())
            })
            .collect();
        if !present_but_undocumented.is_empty() {
            failures.push(format!(
                "`ah {name}`: the binary accepts {present_but_undocumented:?} and CLI.md's block \
                 never declares them. Document them, or take them off the command."
            ));
        }

        // Rule 3: withdrawn ⇒ refused. Asserted against a real invocation, not
        // just against `--help`, because a `hide`-ed flag is absent from help
        // and still accepted.
        for flag in withdrawn.difference(&declared) {
            let out = Command::new(&bin)
                .args(command.argv)
                .arg(flag)
                .output()
                .unwrap_or_else(|e| panic!("running `ah {name} {flag}` failed: {e}"));
            let stderr = String::from_utf8_lossy(&out.stderr);
            if out.status.success() || !stderr.contains(&format!("unexpected argument '{flag}'")) {
                failures.push(format!(
                    "`ah {name}`: CLI.md records {flag} as NOT IMPLEMENTED, but the binary did not \
                     refuse it as an unexpected argument. Either it shipped (delete the note) or \
                     the note is describing the wrong flag. stderr was:\n{stderr}"
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "CLI.md and the binary disagree about which flags exist:\n\n{}",
        failures.join("\n\n")
    );
}
