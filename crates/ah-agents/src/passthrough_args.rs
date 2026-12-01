// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Arguments the operator passed to the agent CLI after `--`.
//!
//! `ah <agent> [OPTIONS] -- AGENT_ARGS...` promises that everything after `--`
//! is "passed verbatim to the underlying agent CLI"
//! (`specs/CLI/direct-launchers.md`). The list travels unchanged from the
//! launcher to the adapter in [`crate::AgentLaunchConfig::passthrough_args`]:
//! it is never joined into one string and re-split, so an argument containing
//! spaces, quotes, `=` or a literal `--` reaches the agent as the same single
//! argv element the operator typed.
//!
//! This module holds the two pieces of shared knowledge about that list:
//!
//! - **Where it goes.** Every adapter calls [`append`] at the point in its argv
//!   where operator options still parse as options: after Agent Harbor's own
//!   flags, before a trailing positional prompt or a `--` the adapter emits
//!   itself, and before the command is wrapped for stdin prompt delivery. The
//!   position is per-adapter, which is why it is a call each adapter makes and
//!   not something done to the finished command.
//! - **What it already decides.** When the operator chose a model after `--`,
//!   Agent Harbor must not add a `--model` of its own (`specs/Model-Selection.md`:
//!   two model arguments must never meet on one command line). [`selects_model`] answers that per agent, using the same
//!   option scanner ([`contains_option`]) that de-duplicating Agent Harbor's
//!   own flags against the passthrough arguments needs.
//!
//! The scanner is deliberately a *recogniser*, not a parser of each agent's
//! grammar: it cannot know which of the operator's options take values, so a
//! value that happens to look like `--model` (`--append-system-prompt
//! --model`) is reported as present. That direction of error is the safe one
//! for its callers — it only ever makes Agent Harbor add *less* to the argv.

use ah_domain_types::AgentSoftware;
use tokio::process::Command;

/// The spellings of one agent CLI option.
///
/// `long` is matched as `--name` and `--name=value`. `short`, when set, is
/// matched as `-x`, `-x=value` and the attached form `-xvalue`, which is how
/// clap (Codex, Grok) and yargs (Gemini CLI, OpenCode, Qwen Code) parse a
/// value-taking short option. Only declare `short` for an option that takes a
/// value, since for a boolean flag `-xyz` would be a cluster of three flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptionSpelling {
    /// The long name without its leading `--`.
    pub long: &'static str,
    /// The short name, if the agent defines one.
    pub short: Option<char>,
}

/// The options the agent CLI parses: every argument before the first bare
/// `--` in `args`.
///
/// An operator who writes `ah claude -- --verbose -- --model` hands Claude a
/// literal `--model` *positional*, not a model option, so nothing after that
/// inner separator may be read as one.
fn option_region(args: &[String]) -> &[String] {
    let end = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    &args[..end]
}

/// Whether `arg` spells `option`, in any of the forms [`OptionSpelling`]
/// documents. Returns the inline value when the token carries one
/// (`--name=value`, `-x=value`, `-xvalue`), and `Some(None)` for a bare
/// `--name` / `-x` whose value, if any, is the next argument.
fn match_option<'a>(arg: &'a str, option: &OptionSpelling) -> Option<Option<&'a str>> {
    if let Some(rest) = arg.strip_prefix("--") {
        if rest == option.long {
            return Some(None);
        }
        return rest.strip_prefix(option.long).and_then(|tail| tail.strip_prefix('=')).map(Some);
    }
    let short = option.short?;
    let rest = arg.strip_prefix('-')?.strip_prefix(short)?;
    if rest.is_empty() {
        Some(None)
    } else {
        Some(Some(rest.strip_prefix('=').unwrap_or(rest)))
    }
}

/// Whether the operator's passthrough arguments contain `option`, in any of
/// its spellings, before the first bare `--`.
pub fn contains_option(args: &[String], option: &OptionSpelling) -> bool {
    option_region(args).iter().any(|arg| match_option(arg, option).is_some())
}

/// The values the operator gave `option` (inline, or as the following
/// argument), before the first bare `--`.
///
/// A bare `--name` at the very end of the region has no value and contributes
/// nothing; the agent CLI will report that itself.
pub fn option_values<'a>(args: &'a [String], option: &OptionSpelling) -> Vec<&'a str> {
    let region = option_region(args);
    let mut values = Vec::new();
    let mut index = 0;
    while index < region.len() {
        match match_option(&region[index], option) {
            Some(Some(inline)) => values.push(inline),
            Some(None) => {
                if let Some(next) = region.get(index + 1) {
                    values.push(next.as_str());
                    index += 1;
                }
            }
            None => {}
        }
        index += 1;
    }
    values
}

const MODEL_LONG_ONLY: OptionSpelling = OptionSpelling {
    long: "model",
    short: None,
};

const MODEL_WITH_SHORT_M: OptionSpelling = OptionSpelling {
    long: "model",
    short: Some('m'),
};

/// Codex's generic configuration override, `-c key=value` /
/// `--config key=value`, which selects a model with `-c model=…`
/// (<https://github.com/openai/codex/blob/main/docs/config.md>).
const CODEX_CONFIG_OVERRIDE: OptionSpelling = OptionSpelling {
    long: "config",
    short: Some('c'),
};

/// The model option of `agent`'s CLI, as the operator would spell it.
///
/// Short `-m` is listed only where the agent's own CLI documents it as the
/// model option: Codex (`-m, --model`), Gemini CLI and its fork Qwen Code
/// (`-m, --model`), Grok (`-m`, which is also the spelling Agent Harbor
/// emits) and OpenCode (`-m, --model`). Claude Code, Copilot, Cursor, Goose
/// and AntiGravity are matched on `--model` alone.
fn model_option(agent: AgentSoftware) -> OptionSpelling {
    match agent {
        AgentSoftware::Codex
        | AgentSoftware::Gemini
        | AgentSoftware::Qwen
        | AgentSoftware::Grok
        | AgentSoftware::Opencode => MODEL_WITH_SHORT_M,
        _ => MODEL_LONG_ONLY,
    }
}

/// Whether the operator's passthrough arguments already choose the model for
/// `agent`, in which case Agent Harbor must not add a `--model` of its own.
///
/// Recognised: the agent's model option ([`model_option`]) and, for Codex,
/// a `-c`/`--config` override of the `model` key.
pub fn selects_model(agent: AgentSoftware, args: &[String]) -> bool {
    if contains_option(args, &model_option(agent)) {
        return true;
    }
    agent == AgentSoftware::Codex
        && option_values(args, &CODEX_CONFIG_OVERRIDE)
            .into_iter()
            .any(|value| value.split_once('=').is_some_and(|(key, _)| key.trim() == "model"))
}

/// The model the operator's passthrough arguments choose for `agent`, if any:
/// the value of the last model option ([`model_option`]) or, for Codex, of the
/// last `-c`/`--config` override of the `model` key, which is the one the
/// agent CLI acts on.
///
/// A value that is empty or starts with `-` is not a model: it is the next
/// option after a bare `--model` with no value, which [`selects_model`] still
/// reports so that Agent Harbor adds no model of its own.
pub fn selected_model(agent: AgentSoftware, args: &[String]) -> Option<String> {
    let model = model_option(agent);
    let region = option_region(args);
    let mut chosen = None;
    let mut index = 0;
    while index < region.len() {
        let arg = region[index].as_str();
        index += 1;
        let (value, from_override) = match match_option(arg, &model) {
            Some(value) => (value, false),
            None if agent == AgentSoftware::Codex => {
                match match_option(arg, &CODEX_CONFIG_OVERRIDE) {
                    Some(value) => (value, true),
                    None => continue,
                }
            }
            None => continue,
        };
        let value = match value {
            Some(inline) => inline,
            // A bare option takes the next argument, unless that is another
            // option, which is then read as one.
            None => match region.get(index).filter(|next| !next.starts_with('-')) {
                Some(next) => {
                    index += 1;
                    next.as_str()
                }
                None => continue,
            },
        };
        let value = if from_override {
            match value.split_once('=') {
                Some((key, value)) if key.trim() == "model" => {
                    value.trim().trim_matches(|quote| quote == '"' || quote == '\'')
                }
                _ => continue,
            }
        } else {
            value
        };
        let value = value.trim();
        if !value.is_empty() && !value.starts_with('-') {
            chosen = Some(value.to_string());
        }
    }
    chosen
}

pub const DANGEROUSLY_SKIP_PERMISSIONS: OptionSpelling = OptionSpelling {
    long: "dangerously-skip-permissions",
    short: None,
};

pub const PERMISSION_MODE: OptionSpelling = OptionSpelling {
    long: "permission-mode",
    short: None,
};

/// Claude Code's resume option, `--resume [sessionId]` / `-r`.
pub const CLAUDE_RESUME: OptionSpelling = OptionSpelling {
    long: "resume",
    short: Some('r'),
};

/// Claude Code's continue option, `--continue` / `-c`.
pub const CLAUDE_CONTINUE: OptionSpelling = OptionSpelling {
    long: "continue",
    short: Some('c'),
};

/// Claude Code's `--fork-session` flag: when resuming/continuing, fork the
/// restored conversation into a new session id instead of appending to the
/// original.
pub const CLAUDE_FORK_SESSION: OptionSpelling = OptionSpelling {
    long: "fork-session",
    short: None,
};

/// Claude Code's `--session-id <uuid>`: the id a new conversation starts
/// under (a fork's, with `--fork-session`).
pub const CLAUDE_SESSION_ID: OptionSpelling = OptionSpelling {
    long: "session-id",
    short: None,
};

/// Whether the operator's passthrough resumes or continues a Claude Code
/// session (`--resume`/`-r` or `--continue`/`-c`).
///
/// Claude Code refuses to combine either with a pinned `--session-id` unless
/// `--fork-session` is also present, so the launcher uses this to decide
/// whether it must add `--fork-session` alongside the `--session-id` it pins
/// for the Agent Notification Channel (see `claude.rs`).
pub fn claude_resumes_or_continues(args: &[String]) -> bool {
    contains_option(args, &CLAUDE_RESUME) || contains_option(args, &CLAUDE_CONTINUE)
}

/// `args` resuming the Claude Code session that `resume` resumes instead of
/// any it resumed or continued: every `--resume`/`-r` (with its value) and
/// `--continue`/`-c` before the first bare `--` is removed, and `resume`, the
/// resume arguments the recovery capability registry renders for the session
/// (`ah_recovery_capability`), is put in front. A relaunch that recovers its
/// conversation from its lost execution's transcript resumes that session
/// (`crate::resumed_session::recover_lost_claude_session`); every other
/// argument is kept in its place.
pub fn with_claude_resume(args: &[String], resume: Vec<String>) -> Vec<String> {
    let region_end = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    let mut out = resume;
    let mut index = 0;
    while index < region_end {
        let arg = &args[index];
        match match_option(arg, &CLAUDE_RESUME) {
            Some(Some(_)) => {}
            Some(None) => {
                // `--resume` takes an optional value; a following option is
                // not it.
                if args
                    .get(index + 1)
                    .is_some_and(|next| index + 1 < region_end && !next.starts_with('-'))
                {
                    index += 1;
                }
            }
            None if match_option(arg, &CLAUDE_CONTINUE).is_some() => {}
            None => out.push(arg.clone()),
        }
        index += 1;
    }
    out.extend(args[region_end..].iter().cloned());
    out
}

/// The session id a Claude Code launch resumes **in place**: the id its last
/// `--resume <id>` / `--resume=<id>` / `-r <id>` names (as Claude Code reads a
/// repeated option), spelled as a session id, when the launch does not also
/// ask for `--fork-session`. A bare `--resume` (Claude Code's picker) and a
/// resume whose value is a search term name none. The id is returned in its
/// canonical lowercase hyphenated spelling, the one the session's requests
/// carry.
///
/// A launch that resumes a native session in place (a live agent upgrade,
/// `specs/Live-Upgrades.md` § Stop and resume) pins no new `--session-id` and
/// adds no `--fork-session`: the conversation continues under the id it has,
/// and the launcher's session correlation names that id. A fork continues
/// under a new id, so it has no id to keep. The flags and the pinned id are
/// both decided from this one answer.
pub fn claude_in_place_resume_id(args: &[String]) -> Option<String> {
    if contains_option(args, &CLAUDE_FORK_SESSION) {
        return None;
    }
    let last = option_values(args, &CLAUDE_RESUME).into_iter().next_back()?;
    uuid::Uuid::parse_str(last).ok().map(|id| id.hyphenated().to_string())
}

/// The conversation a Claude Code launch runs under by its own arguments: the
/// one it resumes in place ([`claude_in_place_resume_id`]), the one a fork
/// names for itself ([`claude_fork_session_id`]), or else the one it starts
/// with `--session-id <uuid>` (the Manager's proxy-fed baseline,
/// `specs/Manager-Agent.md` § "the proxy-fed baseline host"). The launcher
/// pins this id rather than a new one, so Claude Code is never handed a
/// second `--session-id`. `None` for a fork that names no id of its own,
/// which runs under one it does not name, and for any other launch.
pub fn claude_own_conversation_id(args: &[String]) -> Option<String> {
    claude_in_place_resume_id(args)
        .or_else(|| claude_fork_session_id(args))
        .or_else(|| {
            if contains_option(args, &CLAUDE_FORK_SESSION) {
                return None;
            }
            claude_named_session_id(args)
        })
}

/// The id of the new conversation a Claude Code fork names for itself: a
/// launch that resumes or continues a session (`--resume`/`-r`,
/// `--continue`/`-c`) with `--fork-session` and `--session-id <uuid>`. Claude
/// Code takes `--session-id` beside a resume only with `--fork-session`, and
/// then starts the fork under that id, writing its transcript as
/// `<uuid>.jsonl`. The id is returned in its canonical lowercase hyphenated
/// spelling, and only when it is spelled so (the last `--session-id`, as
/// Claude Code reads a repeated option).
///
/// The Manager's proxy-fed baseline host names each fork's id this way, so
/// the recorder knows the fork's transcript before the fork starts
/// (`specs/AHR-Event-Fusion.md` § "Native Session Ownership Invariant", rule
/// 4, the fork exception), and the launcher pins it for the Agent
/// Notification Channel rather than a new one ([`claude_own_conversation_id`]).
/// `None` for any launch that is not such a fork.
pub fn claude_fork_session_id(args: &[String]) -> Option<String> {
    if !contains_option(args, &CLAUDE_FORK_SESSION) || !claude_resumes_or_continues(args) {
        return None;
    }
    claude_named_session_id(args)
}

/// The last `--session-id <uuid>` of `args`, in its canonical spelling, when
/// it is spelled as a hyphenated UUID. Only that spelling, which Claude
/// Code's requests carry as given: a braced or URN form the `uuid` crate also
/// reads would be taken for the pinned id while Claude Code reports another.
fn claude_named_session_id(args: &[String]) -> Option<String> {
    let last = option_values(args, &CLAUDE_SESSION_ID).into_iter().next_back()?;
    let id = uuid::Uuid::parse_str(last).ok()?.hyphenated().to_string();
    last.eq_ignore_ascii_case(&id).then_some(id)
}

/// The Claude Code conversation a launch continues, in place or as a fork:
/// the session id its last `--resume <id>` / `--resume=<id>` / `-r <id>`
/// names, in its canonical lowercase hyphenated spelling, with or without
/// `--fork-session`. A fork continues under a new id but starts from this
/// conversation's history, so its prompt cache is the conversation's
/// (RAR-AREQ6). `None` for `--continue` and a bare `--resume` (Claude Code
/// picks the session itself, so the launcher cannot name it) and for a
/// resume whose value is a search term rather than a session id.
///
/// The remote proxy keeps a resumed or forked conversation on the account
/// that served it from this id (`continues_native_session`,
/// `specs/Remote-LLM-Proxy-Account-Selection.md` decision Q119).
pub fn claude_continued_session_id(args: &[String]) -> Option<String> {
    let last = option_values(args, &CLAUDE_RESUME).into_iter().next_back()?;
    uuid::Uuid::parse_str(last).ok().map(|id| id.hyphenated().to_string())
}

/// The Codex thread a launch continues, in place or as a fork: the UUID
/// that `codex resume <id>`, `codex fork <id>`, `codex exec resume <id>` or
/// `codex exec fork <id>` names, canonical lowercase (`ResumeCommand` /
/// `ForkCommand` in `third-party/codex/codex-rs/cli/src/main.rs`,
/// `ResumeArgs` / `ForkArgs` in `.../exec/src/cli.rs`). The id is the first
/// positional argument after the subcommand (the session id comes before the
/// prompt), taken only when it is a UUID: a session *name*, `--last` and the
/// picker name no thread the launcher can tell, so they give `None`, as does
/// any other launch. An option's value that does not start with `-` would be
/// taken for the positional; it is then not a UUID and the launch is served
/// as before.
///
/// The subcommand must lead the arguments (after `exec`): Codex's own
/// options before it may take values, and a recogniser that guessed which
/// would misread a prompt as the subcommand. A launch spelled otherwise is
/// served as before, on a selected account.
pub fn codex_continued_session_id(args: &[String]) -> Option<String> {
    let after = match (
        args.first().map(String::as_str),
        args.get(1).map(String::as_str),
    ) {
        (Some("resume" | "fork"), _) => 1,
        (Some("exec"), Some("resume" | "fork")) => 2,
        _ => return None,
    };
    let rest = &args[after..];
    if rest.iter().take_while(|arg| *arg != "--").any(|arg| arg == "--last") {
        return None;
    }
    let positional =
        rest.iter().take_while(|arg| *arg != "--").find(|arg| !arg.starts_with('-'))?;
    uuid::Uuid::parse_str(positional).ok().map(|id| id.hyphenated().to_string())
}

pub const DANGEROUSLY_BYPASS_APPROVALS_AND_SANDBOX: OptionSpelling = OptionSpelling {
    long: "dangerously-bypass-approvals-and-sandbox",
    short: None,
};

pub const YOLO_LONG_ONLY: OptionSpelling = OptionSpelling {
    long: "yolo",
    short: None,
};

pub const FULL_AUTO: OptionSpelling = OptionSpelling {
    long: "full-auto",
    short: None,
};

pub const SANDBOX_WITH_SHORT_S: OptionSpelling = OptionSpelling {
    long: "sandbox",
    short: Some('s'),
};

pub const SANDBOX_LONG_ONLY: OptionSpelling = OptionSpelling {
    long: "sandbox",
    short: None,
};

pub const NO_SANDBOX_FLAG: OptionSpelling = OptionSpelling {
    long: "no-sandbox",
    short: None,
};

pub const APPROVAL_MODE: OptionSpelling = OptionSpelling {
    long: "approval-mode",
    short: None,
};

pub const ALLOW_ALL_TOOLS: OptionSpelling = OptionSpelling {
    long: "allow-all-tools",
    short: None,
};

pub const ALLOW_ALL_PATHS: OptionSpelling = OptionSpelling {
    long: "allow-all-paths",
    short: None,
};

pub const ALLOW_ALL: OptionSpelling = OptionSpelling {
    long: "allow-all",
    short: None,
};

pub const DANGEROUSLY_ALLOW_ALL: OptionSpelling = OptionSpelling {
    long: "dangerously-allow-all",
    short: None,
};

pub const ALWAYS_APPROVE: OptionSpelling = OptionSpelling {
    long: "always-approve",
    short: None,
};

pub const FORCE_LONG_ONLY: OptionSpelling = OptionSpelling {
    long: "force",
    short: None,
};

/// Whether the operator's arguments explicitly disable the underlying agent's
/// native sandbox or permission-prompt boundary (for example,
/// `ah claude -- --dangerously-skip-permissions` or
/// `ah codex -- --dangerously-bypass-approvals-and-sandbox`).
///
/// When the user explicitly disables the native sandbox on the `ah <agent>`
/// command line, Agent Harbor disables its own sandbox (`--no-sandbox`) for
/// that launch as well while still forwarding the bypass flag to the
/// third-party agent.
pub fn disables_native_sandbox(agent: AgentSoftware, args: &[String]) -> bool {
    let region = option_region(args);
    if region.is_empty() {
        return false;
    }

    // Universal unambiguous bypass flags recognised across all launchers.
    for universal in [
        &DANGEROUSLY_SKIP_PERMISSIONS,
        &DANGEROUSLY_BYPASS_APPROVALS_AND_SANDBOX,
        &DANGEROUSLY_ALLOW_ALL,
        &ALLOW_ALL_TOOLS,
        &ALLOW_ALL_PATHS,
        &ALLOW_ALL,
        &ALWAYS_APPROVE,
        &YOLO_LONG_ONLY,
        &NO_SANDBOX_FLAG,
    ] {
        if contains_option(args, universal) {
            return true;
        }
    }

    match agent {
        AgentSoftware::Claude | AgentSoftware::AntiGravity => {
            option_values(args, &PERMISSION_MODE)
                .into_iter()
                .any(|mode| mode.trim() == "bypassPermissions")
                || option_values(args, &SANDBOX_LONG_ONLY).into_iter().any(|val| {
                    matches!(
                        val.trim().to_ascii_lowercase().as_str(),
                        "false" | "0" | "off" | "none" | "disabled"
                    )
                })
        }
        AgentSoftware::Codex | AgentSoftware::CloudCodex => {
            contains_option(args, &FULL_AUTO)
                || option_values(args, &SANDBOX_WITH_SHORT_S)
                    .into_iter()
                    .any(|mode| mode.trim() == "danger-full-access")
                || option_values(args, &CODEX_CONFIG_OVERRIDE).into_iter().any(|kv| {
                    kv.split_once('=').is_some_and(|(k, v)| {
                        k.trim() == "sandbox_mode"
                            && v.trim().trim_matches('"').trim_matches('\'') == "danger-full-access"
                    })
                })
        }
        AgentSoftware::Gemini | AgentSoftware::Qwen => {
            region.iter().any(|arg| arg == "-y")
                || option_values(args, &APPROVAL_MODE)
                    .into_iter()
                    .any(|mode| mode.trim().eq_ignore_ascii_case("yolo"))
                || option_values(args, &SANDBOX_LONG_ONLY).into_iter().any(|val| {
                    matches!(
                        val.trim().to_ascii_lowercase().as_str(),
                        "false" | "0" | "off" | "none" | "disabled"
                    )
                })
        }
        AgentSoftware::CursorCli | AgentSoftware::Cursor => {
            contains_option(args, &FORCE_LONG_ONLY) || region.iter().any(|arg| arg == "-f")
        }
        _ => false,
    }
}

/// Append the operator's passthrough arguments to `cmd`, verbatim and in
/// order.
///
/// Each adapter calls this at the argv position described in the module
/// documentation. It is a no-op for an empty list, so adapters call it
/// unconditionally.
pub fn append(cmd: &mut Command, args: &[String]) {
    cmd.args(args);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_string()).collect()
    }

    /// Decision Q119: the conversation a Claude Code launch continues, in
    /// place or forked, in every spelling of `--resume`; none for the picker,
    /// `--continue` or a search term.
    #[test]
    fn claude_continued_session_id_reads_resume_and_fork() {
        const ID: &str = "4f1c2d8e-0b7a-4c55-9a39-1f0e6d2b7c11";
        let upper = ID.to_ascii_uppercase();
        for launch in [
            args(&["-p", "q", "--resume", ID]),
            args(&["--resume", ID, "--fork-session", "-p", "q"]),
            args(&["-r", &upper]),
            args(&["--resume=other", &format!("--resume={ID}")]),
        ] {
            assert_eq!(
                claude_continued_session_id(&launch).as_deref(),
                Some(ID),
                "{launch:?}"
            );
        }
        for launch in [
            args(&["--resume"]),
            args(&["--resume", "-p", "q"]),
            args(&["--continue", "-p", "q"]),
            args(&["--resume", "a search term"]),
            args(&["--session-id", ID]),
            args(&["--", "--resume", ID]),
        ] {
            assert_eq!(claude_continued_session_id(&launch), None, "{launch:?}");
        }
    }

    /// Decision Q119: the thread a Codex launch continues (`resume`, `fork`,
    /// under `exec` or not), as the fleet's Manager measurement spells them;
    /// none for `--last`, a name, or an `exec` that only starts a thread.
    #[test]
    fn codex_continued_session_id_reads_resume_and_fork() {
        const ID: &str = "0199a213-81c0-7800-8aa1-bbab2a035a53";
        for launch in [
            args(&[
                "exec",
                "resume",
                ID,
                "--json",
                "--skip-git-repo-check",
                "entry",
            ]),
            args(&["exec", "fork", ID, "--ephemeral", "--json", "question"]),
            args(&["resume", ID]),
            args(&["fork", "--yolo", &ID.to_ascii_uppercase()]),
        ] {
            assert_eq!(
                codex_continued_session_id(&launch).as_deref(),
                Some(ID),
                "{launch:?}"
            );
        }
        for launch in [
            args(&["exec", "--json", "prompt"]),
            args(&["exec", "resume", "--last", "entry"]),
            args(&["resume", "my-named-thread"]),
            args(&["exec", "prompt about resume", ID]),
            args(&["exec", "resume", "--", ID]),
            args(&["exec", "resume", "my-thread", ID]),
            args(&[]),
        ] {
            assert_eq!(codex_continued_session_id(&launch), None, "{launch:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_resume_and_continue_are_detected_in_every_form() {
        // Long and short spellings of --resume / --continue.
        assert!(claude_resumes_or_continues(&args(&["--resume", "abc"])));
        assert!(claude_resumes_or_continues(&args(&["--resume=abc"])));
        assert!(claude_resumes_or_continues(&args(&["-r", "abc"])));
        assert!(claude_resumes_or_continues(&args(&["--continue"])));
        assert!(claude_resumes_or_continues(&args(&["-c"])));
        // Neither present.
        assert!(!claude_resumes_or_continues(&args(&["--model", "x"])));
        assert!(!claude_resumes_or_continues(&args(&[])));
        // A bare `--` ends the option region: a resume *after* it is a
        // positional, not a resume request.
        assert!(!claude_resumes_or_continues(&args(&[
            "--", "--resume", "abc"
        ])));
        // --fork-session is matched on its own spelling, not confused with
        // --resume/--continue.
        assert!(contains_option(
            &args(&["--resume", "abc", "--fork-session"]),
            &CLAUDE_FORK_SESSION
        ));
        assert!(!contains_option(
            &args(&["--resume", "abc"]),
            &CLAUDE_FORK_SESSION
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn long_option_is_found_in_separate_and_inline_forms() {
        let option = MODEL_LONG_ONLY;
        assert!(contains_option(&args(&["--model", "x"]), &option));
        assert!(contains_option(&args(&["--model=x"]), &option));
        assert!(contains_option(&args(&["--verbose", "--model"]), &option));
        // A longer option sharing the prefix is a different option.
        assert!(!contains_option(&args(&["--models", "x"]), &option));
        assert!(!contains_option(
            &args(&["--model-reasoning=high"]),
            &option
        ));
        // Positional text that merely mentions the option is not the option.
        assert!(!contains_option(&args(&["use --model x"]), &option));
        assert!(!contains_option(&args(&[]), &option));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn short_option_is_found_in_separate_inline_and_attached_forms() {
        let option = MODEL_WITH_SHORT_M;
        assert!(contains_option(&args(&["-m", "x"]), &option));
        assert!(contains_option(&args(&["-m=x"]), &option));
        assert!(contains_option(&args(&["-mx"]), &option));
        assert!(!contains_option(&args(&["-v"]), &option));
        // Without a declared short, `-m` means nothing to the scanner.
        assert!(!contains_option(&args(&["-m", "x"]), &MODEL_LONG_ONLY));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nothing_after_an_inner_separator_is_an_option() {
        let option = MODEL_WITH_SHORT_M;
        assert!(!contains_option(
            &args(&["--verbose", "--", "--model", "x"]),
            &option
        ));
        assert!(!contains_option(&args(&["--", "-m"]), &option));
        assert!(contains_option(
            &args(&["--model", "x", "--", "rest"]),
            &option
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn option_values_reads_inline_and_following_values() {
        let option = CODEX_CONFIG_OVERRIDE;
        let list = args(&[
            "-c",
            "model=a",
            "--config=model_provider=b",
            "-cmodel=c",
            "--config",
            "d=e",
            "-c",
        ]);
        assert_eq!(
            option_values(&list, &option),
            vec!["model=a", "model_provider=b", "model=c", "d=e"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_selected_model_is_the_last_one_the_agent_reads() {
        assert_eq!(
            selected_model(
                AgentSoftware::Claude,
                &args(&["--verbose", "--model", "fable"])
            ),
            Some("fable".to_string())
        );
        assert_eq!(
            selected_model(
                AgentSoftware::Claude,
                &args(&["--model=opus", "--model", "sonnet"])
            ),
            Some("sonnet".to_string())
        );
        // Claude Code has no `-m`, and nothing after an inner `--` is an option.
        assert_eq!(
            selected_model(AgentSoftware::Claude, &args(&["-m", "x"])),
            None
        );
        assert_eq!(
            selected_model(AgentSoftware::Claude, &args(&["--", "--model", "x"])),
            None
        );
        // A bare `--model` followed by another option names no model.
        assert_eq!(
            selected_model(AgentSoftware::Claude, &args(&["--model", "--verbose"])),
            None
        );
        assert_eq!(
            selected_model(AgentSoftware::Claude, &args(&["--model="])),
            None
        );
        assert_eq!(
            selected_model(AgentSoftware::Gemini, &args(&["-mpro"])),
            Some("pro".to_string())
        );
        assert_eq!(
            selected_model(AgentSoftware::Codex, &args(&["-c", "model = \"astra\""])),
            Some("astra".to_string())
        );
        assert_eq!(
            selected_model(AgentSoftware::Codex, &args(&["--config=model='astra'"])),
            Some("astra".to_string())
        );
        assert_eq!(
            selected_model(AgentSoftware::Codex, &args(&["-c", "model_provider=x"])),
            None
        );
        assert_eq!(
            selected_model(AgentSoftware::Claude, &args(&["--verbose"])),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn model_selection_is_recognised_per_agent() {
        // Claude Code has no `-m`; only `--model` selects its model.
        assert!(selects_model(
            AgentSoftware::Claude,
            &args(&["--model", "x"])
        ));
        assert!(selects_model(AgentSoftware::Claude, &args(&["--model=x"])));
        assert!(!selects_model(AgentSoftware::Claude, &args(&["-m", "x"])));

        for agent in [
            AgentSoftware::Codex,
            AgentSoftware::Gemini,
            AgentSoftware::Grok,
            AgentSoftware::Opencode,
        ] {
            assert!(selects_model(agent, &args(&["-m", "x"])), "{agent:?}");
            assert!(selects_model(agent, &args(&["--model", "x"])), "{agent:?}");
        }

        // Codex also takes the model as a configuration override.
        assert!(selects_model(
            AgentSoftware::Codex,
            &args(&["-c", "model=x"])
        ));
        assert!(selects_model(
            AgentSoftware::Codex,
            &args(&["--config", "model = \"x\""])
        ));
        assert!(!selects_model(
            AgentSoftware::Codex,
            &args(&["-c", "model_provider=x"])
        ));
        assert!(!selects_model(
            AgentSoftware::Claude,
            &args(&["-c", "model=x"])
        ));

        assert!(!selects_model(
            AgentSoftware::Claude,
            &args(&["--permission-mode", "plan", "--verbose"])
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn append_preserves_every_argument_verbatim_and_in_order() {
        let list = args(&[
            "--permission-mode",
            "plan",
            "--flag=value",
            "KEY=VALUE",
            "two words",
            "quote\"d 'arg'",
            "--",
            "after",
            "",
        ]);
        let mut cmd = Command::new("agent");
        cmd.arg("--own-flag");
        append(&mut cmd, &list);
        let argv: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(argv[0], "--own-flag");
        assert_eq!(&argv[1..], list.as_slice());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_sandbox_bypass_is_recognised_per_agent() {
        assert!(disables_native_sandbox(
            AgentSoftware::Claude,
            &args(&["--dangerously-skip-permissions"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Claude,
            &args(&["--permission-mode", "bypassPermissions"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Claude,
            &args(&["--permission-mode=bypassPermissions"])
        ));
        assert!(!disables_native_sandbox(
            AgentSoftware::Claude,
            &args(&["--permission-mode", "plan"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Codex,
            &args(&["--dangerously-bypass-approvals-and-sandbox"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Codex,
            &args(&["--sandbox", "danger-full-access"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Codex,
            &args(&["-s", "danger-full-access"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Codex,
            &args(&["-c", "sandbox_mode=danger-full-access"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Gemini,
            &args(&["--yolo"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Gemini,
            &args(&["-y"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Gemini,
            &args(&["--approval-mode", "yolo"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Amp,
            &args(&["--dangerously-allow-all"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Copilot,
            &args(&["--allow-all-tools"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::Grok,
            &args(&["--always-approve"])
        ));
        assert!(disables_native_sandbox(
            AgentSoftware::CursorCli,
            &args(&["--force"])
        ));
        // Nothing after an inner `--` is treated as an option.
        assert!(!disables_native_sandbox(
            AgentSoftware::Claude,
            &args(&["--", "--dangerously-skip-permissions"])
        ));
    }

    /// The conversation a launch runs under by its own arguments: the one it
    /// resumes in place, the one a fork names for itself with `--session-id`,
    /// or the one it starts with `--session-id <uuid>` (the Manager's
    /// proxy-fed baseline, `specs/Manager-Agent.md` § "the proxy-fed baseline
    /// host"). A fork that names no id runs under a new one it does not name,
    /// and a value that is not an id names none.
    #[test]
    fn a_claude_launch_names_the_conversation_it_runs_under() {
        let id = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
        let other = "5b1f3c1e-0000-4000-8000-000000000001";
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        for (launch, expected) in [
            (args(&["--session-id", id]), Some(id)),
            (args(&[&format!("--session-id={id}"), "-p", "q"]), Some(id)),
            (args(&["--session-id", &id.to_uppercase()]), Some(id)),
            (args(&["--session-id", other, "--session-id", id]), Some(id)),
            (args(&["--resume", id]), Some(id)),
            (args(&["--resume", other, "--fork-session"]), None),
            (
                args(&["--resume", other, "--fork-session", "--session-id", id]),
                Some(id),
            ),
            (args(&["--session-id", "not-an-id"]), None),
            (args(&["--session-id", &format!("{{{id}}}")]), None),
            (args(&["--session-id", id, "--fork-session"]), None),
            (args(&["--session-id"]), None),
            (args(&["--", "--session-id", id]), None),
            (args(&["-p", "q"]), None),
        ] {
            assert_eq!(
                claude_own_conversation_id(&launch).as_deref(),
                expected,
                "{launch:?}"
            );
        }
    }

    /// A fork names its own conversation only with `--fork-session`, a
    /// resume or continue, and a `--session-id` spelled as a hyphenated UUID
    /// (the last one, canonical), all before any bare `--`.
    #[test]
    fn a_claude_fork_names_its_own_session_id() {
        let id = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
        let origin = "5b1f3c1e-0000-4000-8000-000000000001";
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        for (launch, expected) in [
            (
                args(&["--resume", origin, "--fork-session", "--session-id", id]),
                Some(id),
            ),
            (
                args(&["--session-id", id, "-r", origin, "--fork-session"]),
                Some(id),
            ),
            (
                args(&[
                    "--continue",
                    "--fork-session",
                    &format!("--session-id={id}"),
                ]),
                Some(id),
            ),
            (
                args(&[
                    "--resume",
                    origin,
                    "--fork-session",
                    "--session-id",
                    &id.to_uppercase(),
                ]),
                Some(id),
            ),
            (
                args(&[
                    "--resume",
                    origin,
                    "--fork-session",
                    "--session-id",
                    origin,
                    "--session-id",
                    id,
                ]),
                Some(id),
            ),
            // No `--session-id`: the fork runs under an id it does not name.
            (args(&["--resume", origin, "--fork-session"]), None),
            // Not a fork: an in-place resume, a start, `--fork-session`
            // without a resume.
            (args(&["--resume", origin, "--session-id", id]), None),
            (args(&["--session-id", id]), None),
            (args(&["--session-id", id, "--fork-session"]), None),
            // Not spelled as a hyphenated UUID.
            (
                args(&["--resume", origin, "--fork-session", "--session-id", "x"]),
                None,
            ),
            (
                args(&[
                    "--resume",
                    origin,
                    "--fork-session",
                    "--session-id",
                    &format!("{{{id}}}"),
                ]),
                None,
            ),
            (
                args(&["--resume", origin, "--fork-session", "--session-id"]),
                None,
            ),
            // After a bare `--`, words are positionals.
            (
                args(&[
                    "--resume",
                    origin,
                    "--fork-session",
                    "--",
                    "--session-id",
                    id,
                ]),
                None,
            ),
            (args(&[]), None),
        ] {
            assert_eq!(
                claude_fork_session_id(&launch).as_deref(),
                expected,
                "{launch:?}"
            );
        }
    }

    #[test]
    fn an_in_place_claude_resume_names_its_session_id() {
        let id = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
        let other = "5b1f3c1e-0000-4000-8000-000000000001";
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(
            claude_in_place_resume_id(&args(&["--resume", id])).as_deref(),
            Some(id)
        );
        assert_eq!(
            claude_in_place_resume_id(&args(&["-r", id])).as_deref(),
            Some(id)
        );
        assert_eq!(
            claude_in_place_resume_id(&args(&[&format!("--resume={id}")])).as_deref(),
            Some(id)
        );
        // Claude Code reads the last of a repeated option; the id is the
        // canonical spelling its requests carry.
        assert_eq!(
            claude_in_place_resume_id(&args(&["--resume", other, "--resume", id])).as_deref(),
            Some(id)
        );
        assert_eq!(
            claude_in_place_resume_id(&args(&["--resume", &id.to_uppercase()])).as_deref(),
            Some(id)
        );
        // The picker, a search term, a continue, anything after `--`, a last
        // value that is not an id, and a fork (which gets a new id).
        assert_eq!(claude_in_place_resume_id(&args(&["--resume"])), None);
        assert_eq!(
            claude_in_place_resume_id(&args(&["--resume", "my feature"])),
            None
        );
        assert_eq!(claude_in_place_resume_id(&args(&["--continue"])), None);
        assert_eq!(
            claude_in_place_resume_id(&args(&["--", "--resume", id])),
            None
        );
        assert_eq!(
            claude_in_place_resume_id(&args(&["--resume", id, "--resume", "x"])),
            None
        );
        assert_eq!(
            claude_in_place_resume_id(&args(&["--resume", id, "--fork-session"])),
            None
        );
    }

    /// A recovered relaunch resumes its own session: every resume or
    /// continue the arguments had is replaced, and the rest is kept in order.
    #[test]
    fn a_recovered_relaunch_resumes_its_own_session() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
        assert_eq!(
            with_claude_resume(&args(&[]), args(&["--resume", "new"])),
            args(&["--resume", "new"])
        );
        assert_eq!(
            with_claude_resume(
                &args(&[
                    "--resume",
                    "old",
                    "--verbose",
                    "-r=x",
                    "-c",
                    "--model",
                    "m",
                    "--",
                    "--resume"
                ]),
                args(&["--resume", "new"])
            ),
            args(&[
                "--resume",
                "new",
                "--verbose",
                "--model",
                "m",
                "--",
                "--resume"
            ])
        );
        assert_eq!(
            with_claude_resume(
                &args(&["--resume", "--verbose"]),
                args(&["--resume", "new"])
            ),
            args(&["--resume", "new", "--verbose"]),
            "a bare --resume takes no following option as its value"
        );
    }
}
