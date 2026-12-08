// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's prompts may only name `ah` commands the binary has.
//!
//! The role prompt (`ah-lib/agents/Manager-Agent.md`) and every situation
//! prompt under `ah-lib/agents/manager/` tell the Manager which commands to
//! run. A prompt that names a command nobody implemented (`ah session
//! transcript`, `ah session rewind`, `ah manager assign`) sends the Manager to
//! a refusal it cannot recover from. Every `ah ...` invocation in a backtick
//! span is therefore resolved against the REAL clap command tree: each
//! subcommand word must exist, and each `--flag` must be an argument of the
//! command it lands on (or a global one).

use clap::{Command, CommandFactory};
use std::path::{Path, PathBuf};

fn agents_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ah-lib/agents")
}

/// The role prompt plus every situation prompt (not the `design/` notes).
fn prompt_files() -> Vec<PathBuf> {
    let root = agents_dir();
    let mut files = vec![root.join("Manager-Agent.md")];
    for entry in std::fs::read_dir(root.join("manager")).expect("read manager prompt dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|e| e == "md") {
            files.push(path);
        }
    }
    // The default autonomy guide is rendered into the Manager's context too.
    files
        .push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ah-lib/roles/default-autonomy.md"));
    files.sort();
    files
}

/// Every backtick span that starts with `ah `, whitespace (and line wraps)
/// collapsed to single spaces. A span opens at "`ah " and ends at the next
/// backtick, so stray backticks elsewhere cannot shift the pairing.
fn ah_invocations(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("`ah ") {
        let after = &rest[i + 1..];
        let end = after.find('`').unwrap_or(after.len());
        out.push(after[..end].split_whitespace().collect::<Vec<_>>().join(" "));
        rest = &after[end..];
    }
    out
}

fn has_long_flag(cmd: &Command, flag: &str) -> bool {
    cmd.get_arguments().any(|a| a.get_long() == Some(flag))
        || cmd
            .get_arguments()
            .any(|a| a.get_all_aliases().is_some_and(|al| al.contains(&flag)))
}

/// Resolve one invocation; `Err` names what does not exist.
fn check(invocation: &str, root: &Command) -> Result<(), String> {
    let mut cmd = root;
    let mut chain: Vec<&Command> = vec![root];
    for token in invocation.split(' ').skip(1) {
        // `[--flag <VALUE>]` marks an optional flag; it is still a flag to check.
        let token = token.trim_matches(|c| c == '[' || c == ']');
        if let Some(flag) = token.strip_prefix("--") {
            let flag = flag.split('=').next().unwrap_or(flag);
            if !chain.iter().any(|c| has_long_flag(c, flag)) {
                return Err(format!(
                    "`--{flag}` is not an option of `{}`",
                    cmd.get_name()
                ));
            }
            continue;
        }
        let is_word = token.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && token.chars().all(|c| c.is_ascii_lowercase() || c == '-');
        if !is_word {
            continue; // placeholder, value, punctuation or `...`
        }
        match cmd.find_subcommand(token) {
            Some(sub) => {
                cmd = sub;
                chain.push(sub);
            }
            None if cmd.has_subcommands() => {
                return Err(format!("`{}` has no subcommand `{token}`", cmd.get_name()));
            }
            None => {} // a value word of a leaf command
        }
    }
    Ok(())
}

#[test]
fn manager_prompts_only_name_commands_the_cli_has() {
    // The full command tree is deep; building it overflows a default test
    // thread's stack, so build and check on a thread with room.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(run_command_check)
        .expect("spawn")
        .join()
        .expect("command check panicked");
}

fn run_command_check() {
    let mut root = ah_cli::Cli::command();
    root.build();
    let mut dead = Vec::new();
    let mut seen = 0;
    for file in prompt_files() {
        let text = std::fs::read_to_string(&file).expect("read prompt");
        for inv in ah_invocations(&text) {
            seen += 1;
            if let Err(why) = check(&inv, &root) {
                dead.push(format!(
                    "{}: `{inv}`: {why}",
                    file.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    assert!(
        seen > 10,
        "extracted only {seen} invocations; the extractor is broken"
    );
    assert!(
        dead.is_empty(),
        "prompts name commands the CLI lacks:\n{}",
        dead.join("\n")
    );
}

#[test]
fn manager_prompts_name_the_status_commands() {
    let all: String = prompt_files()
        .iter()
        .map(|f| std::fs::read_to_string(f).expect("read prompt"))
        .collect::<Vec<_>>()
        .join("\n");
    let invocations = ah_invocations(&all);
    for needle in [
        "ah agent status",
        "ah session list",
        "ah agent notifications",
    ] {
        assert!(
            invocations.iter().any(|i| i.starts_with(needle)),
            "no prompt documents `{needle}`"
        );
    }
}

fn all_prompt_text() -> String {
    prompt_files()
        .iter()
        .map(|f| std::fs::read_to_string(f).expect("read prompt"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// FM23 part C: the prompts say how a Manager starts and drives a worker, the
/// label convention, and what to do without a credential; and they do not
/// promise commands that were never built or the removed "not wired" caveat.
#[test]
fn manager_prompts_name_the_commands_and_the_label_convention() {
    let all = all_prompt_text();
    let invocations = ah_invocations(&all);
    for needle in [
        "ah session new",
        "ah task create",
        "ah inbox answer",
        "ah inbox approve",
        // FM23 step 4a (approved 2026-11-28 by operator, relayed by fm-mgr):
        // briefing another session; the Manager token may post it.
        "ah agent command message",
    ] {
        assert!(
            invocations.iter().any(|i| i.starts_with(needle)),
            "no prompt documents `{needle}`"
        );
    }
    assert!(
        all.contains("ah.conversation="),
        "the label convention `ah.conversation=<id>` is not stated"
    );
    assert!(
        all.contains("AH_JWT") && all.contains("unset"),
        "the AH_JWT-unset instruction is missing"
    );
    for banned in [
        "ah inbox route",
        "ah session rewind",
        "ah session transcript",
        "ah manager assign",
        "not wired",
        "may be refused there",
    ] {
        assert!(!all.contains(banned), "a prompt still contains `{banned}`");
    }
}
