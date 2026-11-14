// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Smoke test to ensure key task flags appear in help output.

#[path = "common/failure_log.rs"]
mod failure_log;

use ah_process_output::ReliableOutput;
use assert_cmd::assert::OutputAssertExt;

/// Tests task help output includes expected flags like --agent, --delivery.
#[test]
fn task_help_snapshot() {
    let bin = option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah");
    let mut cmd = std::process::Command::new(bin);
    cmd.args(["task", "create", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();
    let help = String::from_utf8_lossy(&output);
    for needle in [
        "--agent",
        "--delivery",
        "--follow",
        "--notifications",
        // `--with <EXTENSION>` enables Extensions, a SaaS connector or
        // department preset among them, for this one task
        // (specs/Department-SaaS-Connectors.md).
        "--with",
        // `--executor` names the machine a task must run on, reaching
        // `CreateTaskRequest.fleet.required_hosts`. Asserted here because the
        // REST contract has always accepted it and the CLI silently sent
        // `fleet: None`, so its absence was invisible from the outside.
        "--executor",
    ] {
        assert!(
            help.contains(needle),
            "help output should include flag {needle}"
        );
    }
}

/// The help text for `ah session branch`, `ah branch` and `ah session branches`
/// names a different object in each case.
///
/// ## The defect
///
/// Three neighbouring commands used one word for three objects, and the
/// shortest description of each was so close to the others that a reader could
/// not tell them apart without opening the source:
///
///   * `ah session branch` — "Fork a session from a persisted snapshot or
///     moment"
///   * `ah session branches` — "List child branches in the session DAG"
///   * `ah branch` — "REST AgentHarborFS branch commands"
///
/// The middle one is the expensive mistake: it says "session DAG" and lists the
/// *branch* DAG, which is how a supervising agent came to run it looking for a
/// fan-out and read an empty list as "nothing was spawned"
/// (`milestones/2026-10-01-agentic-ux-improvements.milestones.org` M2).
///
/// ## Why the assertions are shaped this way
///
/// Asserting on fixed sentences would pin the wording and fail on a rephrasing
/// that was still clear. What is asserted instead is the property the
/// deliverable asks for: each command's help names ITS object (a session, a
/// filesystem branch, the branch DAG) AND points at the neighbour it is most
/// often confused with, and `branches` no longer claims to be about the session
/// DAG while serving forks. The last clause is the one that fails if the old
/// text comes back.
///
/// @tag ah-cli
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/CLI/session.md
#[test]
fn test_the_three_branch_named_commands_are_distinguishable_in_help() {
    let bin = option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah");
    let help_for = |argv: &[&str]| -> String {
        let mut cmd = std::process::Command::new(bin);
        cmd.args(argv).arg("--help");
        let output = cmd.assert().success().get_output().stdout.clone();
        String::from_utf8_lossy(&output).to_string()
    };

    // 1. `ah session branch` forks a SESSION, and says so.
    let session_branch = help_for(&["session", "branch"]);
    assert!(
        session_branch.to_lowercase().contains("session"),
        "`ah session branch` must name the object it forks: {session_branch}"
    );
    for neighbour in ["ah session branches", "ah branch"] {
        assert!(
            session_branch.contains(neighbour),
            "`ah session branch` must point a confused reader at {neighbour}: \
             {session_branch}"
        );
    }

    // 2. `ah branch` manages FILESYSTEM branches, not sessions.
    let filesystem_branch = help_for(&["branch"]);
    assert!(
        filesystem_branch.to_lowercase().contains("filesystem"),
        "`ah branch` must say that its branches are filesystem branches: \
         {filesystem_branch}"
    );
    assert!(
        filesystem_branch.contains("ah session branch"),
        "`ah branch` must disclaim the session commands it is confused with: \
         {filesystem_branch}"
    );

    // 3. `ah session branches` lists the BRANCH DAG and no longer claims the
    //    session DAG, and it names the command that does serve the session DAG.
    let branches = help_for(&["session", "branches"]);
    assert!(
        branches.contains("BRANCH DAG"),
        "`ah session branches` must name the DAG it actually lists: {branches}"
    );
    assert!(
        branches.contains("ah session children"),
        "`ah session branches` must hand a reader looking for a fan-out the \
         command that answers them: {branches}"
    );
    assert!(
        !branches.contains("List child branches in the session DAG"),
        "the old description claimed the session DAG while serving the branch \
         DAG, which is the confusion this test exists to keep out: {branches}"
    );

    // And the three one-line descriptions a reader sees in the parent listings
    // are distinct, which is the property "distinguishable" actually means.
    let session_listing = help_for(&["session"]);
    let branch_line = session_listing
        .lines()
        .find(|line| line.trim_start().starts_with("branch "))
        .expect("`ah session --help` lists `branch`")
        .trim()
        .to_string();
    let branches_line = session_listing
        .lines()
        .find(|line| line.trim_start().starts_with("branches "))
        .expect("`ah session --help` lists `branches`")
        .trim()
        .to_string();
    let children_line = session_listing
        .lines()
        .find(|line| line.trim_start().starts_with("children "))
        .expect("`ah session --help` lists `children`")
        .trim()
        .to_string();
    for (left, right) in [
        (&branch_line, &branches_line),
        (&branch_line, &children_line),
        (&branches_line, &children_line),
    ] {
        let left_words: std::collections::BTreeSet<&str> =
            left.split_whitespace().skip(1).collect();
        let right_words: std::collections::BTreeSet<&str> =
            right.split_whitespace().skip(1).collect();
        assert_ne!(
            left_words, right_words,
            "two of the session subcommand descriptions are interchangeable:\n\
             {left}\n{right}"
        );
    }
}

/// `ah session --help`, and the `session` line of `ah --help`, describe the
/// whole command group rather than four of its least-used subcommands.
///
/// ## The defect
///
/// The group's one-line description was "Session management commands
/// (export, import, resume, migrate)", while the group holds `new`, `list`,
/// `show`, `logs`, `prompt`, `stop`, `attach` and some thirty more. A reader
/// scanning `ah --help` for how to see their sessions was told this group is
/// about import and migration
/// (`issues/2026-10-31-ah-session-help-describes-the-command-as-export-import-resume-migrate.org`).
///
/// ## Why the assertions are shaped this way
///
/// As in the test above, no sentence is pinned. The description must name the
/// verbs that open `specs/CLI/session.md` (starting and listing sessions) and
/// must no longer be the four-subcommand list; a migration pointer may stay in
/// the long help.
///
/// @tag ah-cli
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/CLI/session.md
#[test]
fn test_session_help_describes_the_whole_command_group() {
    let bin = option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah");
    let help_for = |argv: &[&str]| -> String {
        let mut cmd = std::process::Command::new(bin);
        cmd.args(argv).arg("--help");
        let output = cmd.assert().success().get_output().stdout.clone();
        String::from_utf8_lossy(&output).to_string()
    };

    let top_level = help_for(&[]);
    let session_line = top_level
        .lines()
        .find(|line| line.trim_start().starts_with("session "))
        .expect("`ah --help` lists `session`")
        .trim()
        .to_string();
    let session_help = help_for(&["session"]);
    let about = session_help.lines().next().unwrap_or_default().trim().to_string();

    for (label, text) in [
        ("`ah --help`", &session_line),
        ("`ah session --help`", &about),
    ] {
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("export, import, resume, migrate"),
            "{label} still describes the group as four subcommands: {text}"
        );
        for verb in ["start", "list"] {
            assert!(
                lower.contains(verb),
                "{label} must say the group is where sessions are {verb}ed: {text}"
            );
        }
    }
}

/// `ah proposals` names its four subcommands and the flags the CLI spec
/// (`specs/CLI/proposals.md`) documents: the department and status filters, the
/// decision note, and the connector gateway's three flags.
#[test]
fn test_proposals_help_names_the_subcommands_and_documented_flags() {
    let log = std::cell::RefCell::new(failure_log::FailureLog::new(
        "cli_help_snapshots",
        "test_proposals_help_names_the_subcommands_and_documented_flags",
    ));
    let bin = option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah");
    let help_of = |args: &[&str]| {
        let mut cmd = std::process::Command::new(bin);
        cmd.args(args).arg("--help");
        let output = cmd.reliable_output().expect("run ah --help");
        log.borrow_mut().output(&format!("ah {} --help", args.join(" ")), &output);
        let output = output.assert().success().get_output().stdout.clone();
        String::from_utf8_lossy(&output).into_owned()
    };
    let group = help_of(&["proposals"]);
    for needle in ["list", "show", "approve", "reject"] {
        assert!(
            group.contains(needle),
            "`ah proposals --help` should name {needle}:\n{group}"
        );
    }
    let list = help_of(&["proposals", "list"]);
    for needle in ["--department", "--status", "--json"] {
        assert!(
            list.contains(needle),
            "`ah proposals list --help` should include {needle}:\n{list}"
        );
    }
    assert!(help_of(&["proposals", "approve"]).contains("--note"));
    let reject = help_of(&["proposals", "reject"]);
    assert!(
        reject.contains("--note") && reject.contains("REASON"),
        "{reject}"
    );
    let gateway = help_of(&["extensions", "connector-gateway"]);
    for needle in ["--extension", "--session", "COMMAND"] {
        assert!(
            gateway.contains(needle),
            "the gateway help should include {needle}:\n{gateway}"
        );
    }
}
