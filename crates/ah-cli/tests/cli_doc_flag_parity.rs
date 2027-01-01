// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `specs/CLI.md` and the binary must agree about which flags exist.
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
//!
//! **The spec is a directory, not a file.** `specs/CLI.md` was split into an
//! index plus one file per command group under `specs/CLI/`. This test used to
//! read `specs/CLI.md` alone, and every heading it looks for moved out from
//! under it — including the global-flag list — so it panicked on its first row
//! and stayed that way, a drift guard that had itself drifted. It now resolves
//! each heading against the whole corpus (`specs/CLI.md` plus `specs/CLI/*.md`)
//! and demands exactly one owning file, so the next reshuffle renames a file
//! without blinding the test, while a heading that is *deleted* or duplicated
//! still fails loudly.

use ah_process_output::ReliableOutput;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A documented command: the `CLI.md` heading that owns its fenced block, and
/// the argv that reaches it.
struct DocumentedCommand {
    /// The heading text owning the reference block, without its leading `#`s.
    ///
    /// The LEVEL is deliberately not part of the key. These blocks have already
    /// been re-levelled once (`####` -> `###`, when the split files were fixed
    /// to step one heading at a time), and a test that pins the depth would
    /// fail on a reshuffle that did not change a single documented flag. The
    /// text is what identifies the command; the depth is layout.
    heading: &'static str,
    /// Argv prefix, before `--help`.
    argv: &'static [&'static str],
}

const COMMANDS: &[DocumentedCommand] = &[
    DocumentedCommand {
        heading: "ah implement (milestone execution)",
        argv: &["implement"],
    },
    // SAC-M5: the hook shim agents run (`specs/CLI/agent-config.md`).
    DocumentedCommand {
        heading: "ah agent-hook run",
        argv: &["agent-hook", "run"],
    },
    DocumentedCommand {
        heading: "ah review milestone",
        argv: &["review", "milestone"],
    },
    // Added to prove the table extends and that adding a row finds drift:
    // `--status-gate` was accepted and undocumented until this row was written.
    DocumentedCommand {
        heading: "ah lint",
        argv: &["lint"],
    },
    // Inbox Question Tags IQT-M2: the search flags of `ah inbox list` and the
    // tag changes of `ah inbox tag` (`specs/CLI/inbox.md`), pinned to the
    // spec's OPTIONS blocks.
    DocumentedCommand {
        heading: "ah inbox list",
        argv: &["inbox", "list"],
    },
    DocumentedCommand {
        heading: "ah inbox tag",
        argv: &["inbox", "tag"],
    },
    // Fleet-Connect M11. Listed so the attach flags are pinned to the spec's
    // OPTIONS block, not merely that the command exists.
    DocumentedCommand {
        heading: "ah session attach",
        argv: &["session", "attach"],
    },
    // Fleet Connect M4's two resident-mode switches. Both are documented by one
    // block, because they are one contract with two subjects, and both accept
    // the same single flag.
    //
    // Spelled `ah server` because that is the surface the spec documents: SC2
    // moved the lifecycle verbs onto `ah server`, and M4 shipped these two onto
    // the older `ah daemon` group after the rename. `ah daemon autostart` still
    // resolves, exactly as `ah daemon status` does, and
    // `both_spellings_of_the_resident_mode_switches_resolve` pins that.
    // Agent Notification Channel M3. The channel's `session.finished` names this
    // command and nothing else, so the flags it accepts are part of the contract
    // a reader is told about.
    DocumentedCommand {
        heading: "ah session report",
        argv: &["session", "report"],
    },
    // EP14: the cost and cache report. Pinned so its documented options (the
    // price table and the credentials registry) are the ones it accepts.
    DocumentedCommand {
        heading: "ah session cost",
        argv: &["session", "cost"],
    },
    // Native-Session-Migration M3 (R5). Pinned so the documented migrate
    // flags (--verify and --rearm-prompt-file included, implemented in M5
    // and M4) are the ones the binary accepts.
    DocumentedCommand {
        heading: "ah session migrate",
        argv: &["session", "migrate"],
    },
    // Fleet-Session-Archive FSA7: resuming an archived session, from the
    // server (`--agent`) and from a local AHR.
    DocumentedCommand {
        heading: "ah session resume",
        argv: &["session", "resume"],
    },
    DocumentedCommand {
        heading: "ah session resume-ahr",
        argv: &["session", "resume-ahr"],
    },
    DocumentedCommand {
        heading: "ah server autostart / ah server remote-tasks",
        argv: &["server", "autostart"],
    },
    DocumentedCommand {
        heading: "ah server autostart / ah server remote-tasks",
        argv: &["server", "remote-tasks"],
    },
    // Agentic-UX M9's discovery surface. Listed because these two commands are
    // what an agent reads to choose a machine, and a flag the document promises
    // and the binary refuses would send it to a filter that does not exist.
    DocumentedCommand {
        heading: "ah executor list",
        argv: &["executor", "list"],
    },
    DocumentedCommand {
        heading: "ah executor show",
        argv: &["executor", "show"],
    },
    // Agentic-UX M6's push side of the notification channel. These three were
    // documented in NO file under `specs/CLI/` at all until `specs/CLI/server.md`
    // gained a block for them beside `ah agent command fork` — the command
    // existed, shipped, and was named by `issue.confirmed`'s `follow_up`, and
    // the only CLI reference was the clap help text. A command this guard
    // cannot see is a command whose docs can rot silently, which is how that
    // gap arose, so all three verbs are listed rather than just the group.
    DocumentedCommand {
        heading: "ah agent issue confirmed",
        argv: &["agent", "issue", "confirmed"],
    },
    DocumentedCommand {
        heading: "ah agent issue withdrawn",
        argv: &["agent", "issue", "withdrawn"],
    },
    DocumentedCommand {
        heading: "ah agent issue show",
        argv: &["agent", "issue", "show"],
    },
    // The READ side of the same channel. It had no reference block under
    // `specs/CLI/` at all — the only CLI documentation of the one command an
    // agent is supposed to attach to the notification queue was its clap help
    // text — while the agent-facing guide told agents the session bootstrap
    // started it, which nothing does. A command this guard cannot see is a
    // command whose docs can rot silently, and this one's had.
    DocumentedCommand {
        heading: "ah agent notifications",
        argv: &["agent", "notifications"],
    },
    // Agent Notification Channel M11 phase 3: the commands the
    // `[AH-ANTI-HALT]` block tells an agent to run when its command has been
    // taken over. The block prints three of them verbatim, so a flag the
    // document promises and the binary refuses would send an agent — not a
    // human who can read `--help` — to a remedy that does not exist.
    DocumentedCommand {
        heading: "ah agent list-background",
        argv: &["agent", "list-background"],
    },
    DocumentedCommand {
        heading: "ah agent pty-snapshot",
        argv: &["agent", "pty-snapshot"],
    },
    DocumentedCommand {
        heading: "ah agent send-keys",
        argv: &["agent", "send-keys"],
    },
    DocumentedCommand {
        heading: "ah agent kill",
        argv: &["agent", "kill"],
    },
    // ICH1 D1: handing a taken-over command to a person.
    DocumentedCommand {
        heading: "ah agent ask-user",
        argv: &["agent", "ask-user"],
    },
    // Workspace Templates M5: the terminal org-chart. Pinned so `--json` (the
    // REST projection) is the flag the document promises and the binary accepts.
    DocumentedCommand {
        heading: "ah workspace org-chart",
        argv: &["workspace", "org-chart"],
    },
    // Spend Circuit-Breakers M7 part 2: the approval of a tripped workspace
    // breaker's window. Pinned so its window, delta, top-up and note flags
    // are the ones the document declares.
    DocumentedCommand {
        heading: "ah workspace approve-breaker",
        argv: &["workspace", "approve-breaker"],
    },
    // Department SaaS Connectors M3: the proposals queue and the Connector Tool
    // Gateway. Pinned so the documented filters, `--note` and the gateway's
    // `--extension`/`--session` are the flags the binary accepts.
    DocumentedCommand {
        heading: "ah proposals list",
        argv: &["proposals", "list"],
    },
    DocumentedCommand {
        heading: "ah proposals show",
        argv: &["proposals", "show"],
    },
    DocumentedCommand {
        heading: "ah proposals approve",
        argv: &["proposals", "approve"],
    },
    DocumentedCommand {
        heading: "ah proposals reject",
        argv: &["proposals", "reject"],
    },
    DocumentedCommand {
        heading: "ah extensions connector-gateway",
        argv: &["extensions", "connector-gateway"],
    },
    // Account Limits AL4, AL11 and AL18. Pinned so the documented flags (AL11
    // adds `--refresh` and `--timeout-seconds`, AL18 `--history`, `--since`,
    // `--scope` and `--limit`) are the ones the binary accepts.
    DocumentedCommand {
        heading: "ah credentials status",
        argv: &["credentials", "status"],
    },
    // Account Limits AL11: the `status --refresh` alias. Its hidden
    // `--fixture-json` test hook is not documented (hidden flags are not
    // part of the reference).
    DocumentedCommand {
        heading: "ah credentials refresh-usage",
        argv: &["credentials", "refresh-usage"],
    },
    // Public-Telemetry-Badges M5: every category's `--show-*` / `--hide-*`
    // pair and the REST target flags are declared in `specs/CLI/profile.md`.
    DocumentedCommand {
        heading: "ah profile badge",
        argv: &["profile", "badge"],
    },
];

/// Flags every clap command carries; documenting them per command would be
/// noise, and their absence from a block is not drift.
const UNIVERSAL: &[&str] = &["--help", "--version"];

/// One CLI spec file: its repo-relative path (for error messages) and text.
struct SpecFile {
    path: String,
    text: String,
}

/// Every file that can own a command's reference block: the `specs/CLI.md`
/// index plus each per-group file under `specs/CLI/`.
///
/// Read as a set rather than a list of known names so that adding a group file
/// needs no change here.
fn load_spec_corpus(root: &Path) -> Vec<SpecFile> {
    let mut corpus = Vec::new();

    let index = root.join("specs/CLI.md");
    corpus.push(SpecFile {
        path: "specs/CLI.md".to_string(),
        text: std::fs::read_to_string(&index).expect("read specs/CLI.md"),
    });

    let dir = root.join("specs/CLI");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("read specs/CLI entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    // Deterministic order so a duplicate-heading panic names files the same way
    // on every machine.
    entries.sort();
    for entry in entries {
        let name = entry.file_name().expect("spec file has a name").to_string_lossy().into_owned();
        corpus.push(SpecFile {
            path: format!("specs/CLI/{name}"),
            text: std::fs::read_to_string(&entry)
                .unwrap_or_else(|e| panic!("read {}: {e}", entry.display())),
        });
    }

    assert!(
        corpus.len() > 1,
        "specs/CLI/ holds no .md files — the CLI spec layout changed again"
    );
    corpus
}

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

/// True when `line` is a Markdown ATX heading whose text is `heading`, at any
/// level. See [`DocumentedCommand::heading`] for why the level is ignored.
fn is_heading_for(line: &str, heading: &str) -> bool {
    let trimmed = line.trim_end();
    let rest = trimmed.trim_start_matches('#');
    // A real heading has at least one `#` and a space after the run of them.
    rest.len() < trimmed.len() && rest.strip_prefix(' ').is_some_and(|text| text == heading)
}

/// The first fenced code block following `heading`, wherever in the corpus that
/// heading lives.
///
/// Exactly one file must own the heading. Zero means the block was deleted or
/// renamed — the case that silently disarmed this test when `specs/CLI.md` was
/// split — and more than one means two files describe the same command, so a
/// reader (and this test) cannot tell which is authoritative. Both are drift,
/// so both panic.
fn fenced_block(corpus: &[SpecFile], heading: &str) -> Vec<String> {
    let owners: Vec<&SpecFile> = corpus
        .iter()
        .filter(|f| f.text.lines().any(|l| is_heading_for(l, heading)))
        .collect();

    let file = match owners.as_slice() {
        [one] => *one,
        [] => panic!(
            "no CLI spec file has the heading {heading:?}. Searched {} files under specs/. \
             If the section was renamed, update this test's COMMANDS table to match; if it was \
             deleted, drop the row.",
            corpus.len()
        ),
        many => panic!(
            "the heading {heading:?} appears in {:?}. One command, one authoritative block — \
             delete the duplicate or give it a distinct heading.",
            many.iter().map(|f| f.path.as_str()).collect::<Vec<_>>()
        ),
    };

    let lines: Vec<&str> = file.text.lines().collect();
    let start = lines
        .iter()
        .position(|l| is_heading_for(l, heading))
        .expect("heading located above");
    let open = lines[start..]
        .iter()
        .position(|l| l.starts_with("```"))
        .unwrap_or_else(|| panic!("no fenced block follows {heading:?} in {}", file.path))
        + start;
    let close = lines[open + 1..].iter().position(|l| l.starts_with("```")).unwrap_or_else(|| {
        panic!(
            "unterminated fenced block under {heading:?} in {}",
            file.path
        )
    }) + open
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

/// The flags the CLI spec documents once, globally, rather than on each command:
/// the `- Actual top-level global flags:` sub-list plus the shared REST-client
/// sentence. Parsed rather than hardcoded, so this test cannot drift from the
/// document it is guarding.
///
/// Both markers live in whichever file currently holds the global-behavior
/// section — `specs/CLI/README.md` since the split — so they are located by
/// content rather than by path.
fn globally_documented(corpus: &[SpecFile]) -> BTreeSet<String> {
    let file = corpus
        .iter()
        .find(|f| f.text.lines().any(|l| l.trim() == "- Actual top-level global flags:"))
        .expect(
            "no CLI spec file lists `- Actual top-level global flags:` any more — \
             the global-behavior section moved or was rewritten",
        );
    let lines: Vec<&str> = file.text.lines().collect();
    let mut out = BTreeSet::new();

    let head = lines
        .iter()
        .position(|l| l.trim() == "- Actual top-level global flags:")
        .expect("marker located above");
    for line in &lines[head + 1..] {
        if !line.starts_with("  - `--") {
            break;
        }
        out.extend(long_flags_in(line).into_iter().take(1));
    }

    let shared = lines
        .iter()
        .find(|l| l.starts_with("- Shared REST client flags"))
        .unwrap_or_else(|| {
            panic!(
                "{} no longer documents the shared REST client flags",
                file.path
            )
        });
    out.extend(long_flags_in(shared));

    assert!(
        out.contains("--repo") && out.contains("--json") && out.contains("--remote-server"),
        "the global-flag list parsed out of {} looks wrong: {out:?}",
        file.path
    );
    out
}

/// Long flags the binary actually accepts for `argv`, read off its own `--help`.
fn accepted_flags(bin: &str, argv: &[&str]) -> BTreeSet<String> {
    let mut cmd = Command::new(bin);
    cmd.args(argv).arg("--help");
    let out = cmd
        .reliable_output()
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

/// Commands the CLI specs fully document but the binary does not implement.
///
/// Each is a real gap, listed so that it is tracked rather than invisible —
/// and so that a NEW one fails immediately instead of joining a silent
/// backlog. None belongs to Fleet-Connect; they are named here with the
/// surface they were documented for.
///
/// Removing a row is how a command graduates: implement it and the test that
/// reads this list starts requiring it.
const DOCUMENTED_BUT_UNIMPLEMENTED: &[&str] = &[
    // Follower admission control, documented with `ah agent followers`.
    "ah agent followers accept-connections",
    // Workspace preparation, documented with the agent workspace surface.
    "ah agent workspace prepare",
    // The conversational front end.
    "ah chat",
    // Hosted-agent control.
    "ah cloud-agent",
    // Session audit log retrieval.
    "ah session audit",
    // Vault credential write path, specified in specs/CLI/credentials.md
    // but not implemented.
    "ah credentials set",
    // Federated cross-executor session search, specified in
    // specs/CLI/session.md but not implemented.
    "ah session search",
    // Moving stored conversations to another account email, specified in
    // specs/CLI/chat-history.md and Chat-History-Sync-State.md §6.5 as
    // Planned (milestone HBR7, f1df01b517) and not implemented yet.
    "ah chat-history reattribute",
    // Local-database maintenance, specified in specs/CLI/db.md (approved
    // 2026-10-25, Local-State-Isolation.md) and not implemented yet; the
    // Local-State-Isolation milestones build it.
    "ah db repair",
    "ah db import",
    // Streaming access to the inbox and its cursors, specified in
    // specs/CLI/inbox.md ("☐ Proposed (2026-10-23)") and not implemented yet;
    // FM9 of milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org
    // builds them (`ah inbox list` shipped with Inbox Prioritization M4).
    "ah inbox watch",
    "ah inbox next",
    "ah inbox prev",
    // Manager visibility, specified under specs/CLI/session.md § "Planned
    // Changes: Manager Visibility" ("☐ Proposed (2026-10-21)") and not
    // implemented yet. FM7 of the Fleet-and-Campaign-Manager milestones
    // builds `ah session status`; no milestone builds `ah session
    // transcript`, whose only owner is that spec section.
    "ah session status",
    "ah session transcript",
    // One-shot questions to the Manager, specified in specs/CLI/manager.md
    // § "ah manager ask" (approved 2026-12-17/18) and not implemented yet.
    // FM28 of milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org
    // builds it; the commit that adds the command removes this line.
    "ah manager ask",
    // The Manager's decision-bundle tool, specified in specs/CLI/manager.md
    // § "ah agent bundle" (approved 2026-12-18) and not implemented yet.
    // FM31 of the same milestones file builds it; the commit that adds the
    // command removes this line.
    "ah agent bundle",
    // Writing a branch's files into a new folder, specified in
    // specs/CLI/snapshot.md and not implemented yet. WA3o of
    // milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org
    // builds it; the commit that adds the command removes this line.
    "ah branch export",
    // The opt-in managed home of a GUI application, specified in
    // specs/CLI/agent-config.md and not implemented yet. SAC-M17 of
    // milestones/2026-12-04-Shared-Agent-Configuration.milestones.org builds
    // `sign-in` and `remove`; the commit that adds the command removes this line.
    "ah agent-config managed-home",
    // Giving a directory on ZFS a dataset of its own, specified in
    // specs/CLI/workspace.md and not implemented yet. M23 of
    // milestones/Task-Resource-Management.milestones.org builds it; the commit
    // that adds the command removes this line.
    "ah workspace dataset",
];

/// Every command the CLI specs give a heading to must exist.
///
/// The flag-parity test above iterates a hand-maintained table, which means it
/// can only find drift in commands someone remembered to list. It cannot see a
/// command that is documented in full and simply absent — which is exactly how
/// `ah session attach` came to have a complete spec entry, a resolution
/// module, and no subcommand at all. This one derives its subjects from the
/// specs themselves, so nothing has to be remembered.
#[test]
fn every_command_the_specs_document_is_a_command_the_binary_accepts() {
    let root = repo_root();
    let corpus = load_spec_corpus(&root);
    let bin = ah_binary();

    let mut headings: Vec<String> = Vec::new();
    for file in &corpus {
        for line in file.text.lines() {
            let trimmed = line.trim();
            let Some(rest) = trimmed
                .strip_prefix("## ")
                .or_else(|| trimmed.strip_prefix("### ").or_else(|| trimmed.strip_prefix("#### ")))
            else {
                continue;
            };
            let rest = rest.trim();
            // Only plain `ah <word> [<word>...]` headings, or several of them
            // joined with ` / ` (`ah inbox next / ah inbox prev`,
            // `ah server autostart / ah server remote-tasks`): one block that
            // documents two full commands documents each of them. A heading
            // carrying prose or parentheses is describing a topic rather than
            // naming a command, and the short joined form
            // (`ah credentials add / import`) is not expanded either: which
            // words the second part shares with the first is a guess, and
            // guessing at an argv would invent subjects the specs never
            // claimed.
            let commands: Vec<&str> = rest.split(" / ").map(str::trim).collect();
            if !commands.iter().all(|command| command.starts_with("ah ")) {
                continue;
            }
            // Every word must be a subcommand word: lowercase, digits and
            // inner dashes. A word starting with `-` is a FLAG the heading is
            // about (`ah task --schedule`), not a command to look up.
            let words_are_subcommands = commands.iter().all(|command| {
                command.split_whitespace().all(|word| {
                    word.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                        && word
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                })
            });
            if !words_are_subcommands {
                continue;
            }
            for command in commands {
                if !headings.contains(&command.to_string()) {
                    headings.push(command.to_string());
                }
            }
        }
    }

    assert!(
        headings.len() > 50,
        "parsed only {} command headings out of the CLI specs — the heading \
         shape changed and this test stopped looking at anything",
        headings.len()
    );

    let mut absent: Vec<String> = Vec::new();
    let mut unexpectedly_present: Vec<String> = Vec::new();

    for heading in &headings {
        let argv: Vec<&str> = heading.split_whitespace().skip(1).collect();
        let accepted = std::process::Command::new(&bin)
            .args(&argv)
            .arg("--help")
            .reliable_output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        let known_gap = DOCUMENTED_BUT_UNIMPLEMENTED.contains(&heading.as_str());

        match (accepted, known_gap) {
            (false, false) => absent.push(heading.clone()),
            // A known gap that now works: the list is stale, and leaving it
            // would keep excusing a command that no longer needs excusing.
            (true, true) => unexpectedly_present.push(heading.clone()),
            _ => {}
        }
    }

    assert!(
        absent.is_empty(),
        "the CLI specs document these commands but `ah` does not accept them: {absent:?}. \
         Implement them, or add them to DOCUMENTED_BUT_UNIMPLEMENTED with a note saying why."
    );
    assert!(
        unexpectedly_present.is_empty(),
        "these are listed as unimplemented but `ah` accepts them now: {unexpectedly_present:?}. \
         Remove them from DOCUMENTED_BUT_UNIMPLEMENTED."
    );
}

#[test]
fn every_flag_cli_md_documents_is_accepted_and_every_flag_accepted_is_documented() {
    let root = repo_root();
    let corpus = load_spec_corpus(&root);
    let bin = ah_binary();
    let globals = globally_documented(&corpus);

    let mut failures: Vec<String> = Vec::new();

    for command in COMMANDS {
        let name = command.argv.join(" ");
        let block = fenced_block(&corpus, command.heading);
        let declared = declared_options(&block);
        let withdrawn = withdrawn_flags(&block);
        let accepted = accepted_flags(&bin, command.argv);

        assert!(
            !declared.is_empty(),
            "parsed no OPTIONS entries out of the `ah {name}` block — the parser or the doc's shape changed"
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
                "`ah {name}`: the CLI spec documents {promised_but_absent:?} but the binary rejects them. \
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
                "`ah {name}`: the binary accepts {present_but_undocumented:?} and the spec's block \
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
                .reliable_output()
                .unwrap_or_else(|e| panic!("running `ah {name} {flag}` failed: {e}"));
            let stderr = String::from_utf8_lossy(&out.stderr);
            if out.status.success() || !stderr.contains(&format!("unexpected argument '{flag}'")) {
                failures.push(format!(
                    "`ah {name}`: the CLI spec records {flag} as NOT IMPLEMENTED, but the binary did not \
                     refuse it as an unexpected argument. Either it shipped (delete the note) or \
                     the note is describing the wrong flag. stderr was:\n{stderr}"
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "the CLI spec and the binary disagree about which flags exist:\n\n{}",
        failures.join("\n\n")
    );
}

/// SC2 moved the server lifecycle verbs onto `ah server`; Fleet Connect M4
/// added `autostart` and `remote-tasks` to the older `ah daemon` group after
/// that rename, so the shipped surface and the documented one disagreed.
///
/// Both spellings now resolve, exactly as `ah daemon status` and `ah server
/// status` both do during the SC2 transition. This pins that pairing so the
/// legacy spelling cannot rot silently while the spec describes the new one:
/// they must accept the same flags and the same verbs.
#[test]
fn both_spellings_of_the_resident_mode_switches_resolve() {
    let bin = ah_binary();

    // Flags `ah` declares globally. They are compared separately from the
    // command's own flags because the two groups legitimately inherit a
    // different set: `ah server` flattens `AccessPointArgs`, which declares its
    // own `--fs-snapshots`, and a locally-declared arg stops clap propagating
    // the identically-named global into that subtree. So every `ah server *`
    // subcommand lacks `--fs-snapshots` while every `ah daemon *` one has it —
    // a property of the parent group that predates these two switches and says
    // nothing about whether they have drifted from each other.
    let top_level = accepted_flags(&bin, &[]);

    for mode in ["autostart", "remote-tasks"] {
        let server = accepted_flags(&bin, &["server", mode]);
        let daemon = accepted_flags(&bin, &["daemon", mode]);

        // The command's OWN surface: what it declares, not what it inherits.
        let server_own: BTreeSet<&String> = server.difference(&top_level).collect();
        let daemon_own: BTreeSet<&String> = daemon.difference(&top_level).collect();
        assert_eq!(
            server_own, daemon_own,
            "`ah server {mode}` and `ah daemon {mode}` declare different flags; the legacy \
             spelling has drifted from the documented one"
        );
        assert!(
            server.contains("--json"),
            "`ah server {mode}` no longer accepts --json, which the spec block documents"
        );

        // Pin the inherited difference rather than merely tolerating it, so the
        // day the shadowing is fixed (or spreads to another global) this says
        // so instead of drifting on quietly.
        let inherited: BTreeSet<&String> = server.symmetric_difference(&daemon).collect();
        let fs_snapshots = "--fs-snapshots".to_string();
        assert_eq!(
            inherited,
            BTreeSet::from([&fs_snapshots]),
            "the inherited-flag gap between `ah server {mode}` and `ah daemon {mode}` changed. \
             It was exactly --fs-snapshots, shadowed out of the `ah server` subtree by the \
             `AccessPointArgs` flatten. Update this expectation and say why in the comment above."
        );

        // The verbs matter as much as the flags: a group that parses but
        // rejects `enable` would satisfy a flags-only comparison.
        for verb in ["enable", "disable", "status"] {
            for group in ["server", "daemon"] {
                let out = Command::new(&bin)
                    .args([group, mode, verb, "--help"])
                    .reliable_output()
                    .unwrap_or_else(|e| panic!("running `ah {group} {mode} {verb} --help`: {e}"));
                assert!(
                    out.status.success(),
                    "`ah {group} {mode} {verb} --help` exited {:?}; stderr:\n{}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}
