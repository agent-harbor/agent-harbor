// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hook shim, `ah agent-hook run`, as a library
//! (`specs/Shared-Agent-Configuration/Hooks.md`; `specs/CLI/agent-config.md`
//! § `ah agent-hook run`).
//!
//! An agent runs the shim for each registered hook with its native payload on
//! standard input. [`run`]:
//!
//! 1. reads the session's hook snapshot and refuses it unless it has the
//!    digest the registration carries ([`super::session`]);
//! 2. finds the hook by its `id` (the registration's only other argument);
//! 3. for a registration in a location the agent's other sessions also read,
//!    runs nothing when the agent's environment names another session
//!    ([`super::session::SESSION_ENV`]); a missing variable runs the hook,
//!    so the guard fails closed;
//! 4. translates the native payload into the neutral one
//!    ([`super::native::to_neutral`]) and skips a tool event whose neutral
//!    tool the hook's `matcher` does not match;
//! 5. runs the command with the neutral payload on its standard input, stops
//!    it at the snapshot's deadline, and reads its answer: exit 2 is `deny`
//!    with standard error as the reason, else a JSON object on standard
//!    output (`decision`, `reason`, `additional_context`);
//! 6. applies `on-failure` to a crash or timeout on a blocking event, turns
//!    `ask` into `deny` (no agent's `ask` is measured), and spells the answer
//!    in the agent's native form ([`super::native`]).
//!
//! The shim never fails open on its own errors where it could block: a
//! snapshot it cannot trust is a `deny`, so a registered `pre-tool-use` hook
//! is never silently skipped. The exception is a payload that itself names a
//! non-blocking native event ([`unknown_hook`]): exit status 2 there is not a
//! deny but, on Claude Code's and Codex's `Stop`, an instruction to keep
//! going, so the shim lets the session proceed.

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_config_types::agent_config::validate::{NeutralTool, glob_matches, parse_neutral_tool};
use ah_config_types::agent_config::{HookEvent, HookOnFailure};
use ah_scenario_format::agent_question::config_facet::HookDialect;
use serde_json::Value;

use super::native::{
    AgentIdentity, NativeOutcome, event_id, is_blocking, is_duplicate_event, native_allow,
    native_deny, native_event, sniff_json_answer_dialect, to_neutral,
};
use super::session::{SessionHook, SessionHooks};

/// The most of a command's standard output or error the shim keeps.
const OUTPUT_LIMIT: usize = 1 << 20;

/// One invocation of the shim.
#[derive(Clone, Copy, Debug)]
pub struct ShimInvocation<'a> {
    /// The snapshot the registration names (`--session`).
    pub session_file: &'a Path,
    /// Its digest as the registration carries it (`--digest`).
    pub digest: &'a str,
    /// The hook's `id`.
    pub hook_id: &'a str,
    /// The agent's native payload.
    pub stdin: &'a [u8],
    /// The value of [`super::session::SESSION_ENV`] in the shim's
    /// environment, if set.
    pub session_env: Option<&'a str>,
}

/// The neutral answer of a hook's command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Proceed.
    Allow,
    /// Block, with the reason.
    Deny(String),
    /// Ask the user, with the reason.
    Ask(String),
}

/// What became of the command.
#[derive(Debug)]
enum CommandRun {
    /// It exited with this status (`None`: killed by a signal).
    Exited {
        code: Option<i32>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// It did not finish by the deadline and was stopped.
    TimedOut,
    /// It could not be started.
    NotStarted(String),
}

/// Run the shim for one invocation and return the native answer.
pub fn run(invocation: &ShimInvocation<'_>) -> NativeOutcome {
    let hook_id = invocation.hook_id;
    let snapshot = match SessionHooks::load(invocation.session_file, invocation.digest) {
        Ok(snapshot) => snapshot,
        // Nothing in an untrusted snapshot can be believed, including the
        // event, so the answer is the one that blocks.
        Err(error) => {
            return unknown_hook(
                invocation.stdin,
                &format!("Agent Harbor hook `{hook_id}` refused to run: {error}"),
            );
        }
    };
    let Some(dialect) = HookDialect::from_id(&snapshot.dialect) else {
        return unknown_hook(
            invocation.stdin,
            &format!(
                "Agent Harbor hook `{hook_id}`: the session's snapshot names an unknown dialect `{}`",
                snapshot.dialect
            ),
        );
    };
    let Some(hook) = snapshot.hook(hook_id) else {
        return unknown_hook(
            invocation.stdin,
            &format!("Agent Harbor hook `{hook_id}` is not one this session registered"),
        );
    };
    if snapshot.shared_location && names_another_session(invocation.session_env, &snapshot.session)
    {
        // Another session of this agent reads the same managed home and so
        // this registration; it is not this hook's session.
        return native_allow(dialect, None);
    }
    let native: Value = match serde_json::from_slice(invocation.stdin) {
        Ok(value) => value,
        Err(error) => {
            return failure(
                dialect,
                hook,
                &format!("the agent's payload is not JSON ({error})"),
            );
        }
    };
    if is_duplicate_event(dialect, hook.event, &native) {
        return native_allow(dialect, None);
    }
    let identity = AgentIdentity {
        dialect,
        agent: &snapshot.agent,
        agent_version: snapshot.agent_version.as_deref(),
    };
    let payload = to_neutral(identity, hook.event, native);
    if let (Some(matcher), Some(tool)) = (hook.matcher.as_deref(), payload.tool.as_ref()) {
        if !tool.as_deref().is_some_and(|tool| matcher_matches(matcher, tool)) {
            return native_allow(dialect, None);
        }
    }
    let stdin = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(error) => return failure(dialect, hook, &format!("serializing the payload: {error}")),
    };
    let cwd = payload.cwd.as_deref().map(Path::new).filter(|dir| dir.is_dir());
    let run = run_command(hook, &stdin, cwd);
    answer(dialect, hook, run)
}

/// Whether a registration in a location other sessions also read is being
/// run by another session: only when the agent's environment carries
/// [`super::session::SESSION_ENV`] naming a different session. A missing
/// variable is not evidence of another session: an agent that ran its hooks
/// without its own environment (Goose under Flatpak runs them through
/// `flatpak-spawn --host`, which does not pass it) would otherwise have every
/// hook answered `allow` unseen, so the hook runs (`Hooks.md`
/// § Session-private registration: the guard fails closed).
fn names_another_session(session_env: Option<&str>, session: &str) -> bool {
    session_env.is_some_and(|named| named != session)
}

/// The answer when the hook cannot be known (an untrusted snapshot, an
/// unknown dialect or `id`): nothing in the snapshot can be believed,
/// including the hook's event, so the answer is the one that blocks —
/// unless the agent's own payload names a native event on which nothing can
/// be blocked. There a deny is ignored by the neutral contract (`Hooks.md`
/// § The neutral payload and answer), and exit status 2 would not be ignored
/// by the agent: Claude Code and Codex CLI read it on `Stop` as "do not
/// stop", so a deny there would keep the turn going on every stop.
///
/// The dialect is unknown too, so the answer is spelled for the payload:
/// Antigravity CLI's (recognisable, and the only one whose deny is not an
/// exit status) in its JSON, every other one with exit status 2, which every
/// other dialect's deny includes.
fn unknown_hook(stdin: &[u8], message: &str) -> NativeOutcome {
    let native = serde_json::from_slice::<Value>(stdin).ok();
    let dialect = native
        .as_ref()
        .and_then(sniff_json_answer_dialect)
        .unwrap_or(HookDialect::Claude);
    if native.as_ref().is_some_and(names_non_blocking_event) {
        native_allow(
            dialect,
            Some(&format!(
                "{message}; the event cannot block anything, so the session proceeds"
            )),
        )
    } else {
        native_deny(dialect, message)
    }
}

/// Whether `native` names, in any dialect's spelling, an event no answer
/// blocks, and no event one does. The members read are the event names the
/// recorded or documented payloads carry: `hook_event_name` (every
/// Claude-shaped agent, Grok Build's alias included), Antigravity CLI's
/// `hookEventName`, Goose's `event`, and the `hook` / `name` the generated
/// OpenCode and Amp plugins send (OpenCode's bus `event` hook carries only
/// `session.created` and `session.idle`). Copilot CLI's payload names no
/// event, so an untrusted snapshot there is always a deny.
fn names_non_blocking_event(native: &Value) -> bool {
    const EVENTS: [HookEvent; 12] = [
        HookEvent::SessionStart,
        HookEvent::SessionEnd,
        HookEvent::UserPromptSubmit,
        HookEvent::PreToolUse,
        HookEvent::PostToolUse,
        HookEvent::PostToolUseFailure,
        HookEvent::PermissionRequest,
        HookEvent::Stop,
        HookEvent::SubagentStart,
        HookEvent::SubagentStop,
        HookEvent::PreCompact,
        HookEvent::Notification,
    ];
    let names: Vec<&str> = ["hook_event_name", "hookEventName", "event", "hook", "name"]
        .iter()
        .filter_map(|member| native.get(member).and_then(Value::as_str))
        .collect();
    if names.is_empty() {
        return false;
    }
    let mut non_blocking = false;
    for name in names {
        if name == "event" && native.get("hook").and_then(Value::as_str) == Some("event") {
            non_blocking = true;
            continue;
        }
        let mut known = false;
        for dialect in HookDialect::ALL {
            for event in EVENTS {
                if native_event(dialect, event) == Some(name) {
                    if is_blocking(event) {
                        return false;
                    }
                    known = true;
                }
            }
        }
        non_blocking |= known;
    }
    non_blocking
}

/// Whether a neutral `matcher` (a neutral tool name or a glob over them,
/// `Hooks.md` § Keys) matches the neutral `tool`. `mcp:<server>` matches
/// every tool of that server.
pub fn matcher_matches(matcher: &str, tool: &str) -> bool {
    if !matcher.contains(['*', '?']) {
        return match parse_neutral_tool(matcher) {
            Ok(NeutralTool::Mcp { server, tool: None }) => tool
                .strip_prefix("mcp:")
                .and_then(|rest| rest.split_once(':'))
                .is_some_and(|(found, _)| found == server),
            _ => matcher == tool,
        };
    }
    glob_matches(matcher, tool)
}

/// The native answer for a command's outcome.
fn answer(dialect: HookDialect, hook: &SessionHook, run: CommandRun) -> NativeOutcome {
    let verdict = match run {
        CommandRun::Exited {
            code: Some(0),
            stdout,
            ..
        } => verdict_from_stdout(&stdout),
        CommandRun::Exited {
            code: Some(2),
            stderr,
            ..
        } => {
            let reason = String::from_utf8_lossy(&stderr).trim().to_string();
            Verdict::Deny(if reason.is_empty() {
                format!("denied by Agent Harbor hook `{}`", hook.id)
            } else {
                reason
            })
        }
        CommandRun::Exited { code, stderr, .. } => {
            let status =
                code.map_or_else(|| "a signal".to_string(), |code| format!("status {code}"));
            let detail = String::from_utf8_lossy(&stderr).trim().to_string();
            let detail = if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            };
            return failure(
                dialect,
                hook,
                &format!("the command exited with {status}{detail}"),
            );
        }
        CommandRun::TimedOut => {
            return failure(
                dialect,
                hook,
                &format!("the command did not finish within {} ms", hook.deadline_ms),
            );
        }
        CommandRun::NotStarted(error) => {
            return failure(
                dialect,
                hook,
                &format!("the command could not start: {error}"),
            );
        }
    };
    let blocking = is_blocking(hook.event);
    match verdict {
        Verdict::Allow => native_allow(dialect, None),
        Verdict::Deny(reason) if blocking => native_deny(dialect, &reason),
        // No agent's `ask` answer is measured, so it is applied as the
        // stricter `deny` (`Hooks.md` § The neutral payload and answer); the
        // launch report lists the hook as `partial` for it.
        Verdict::Ask(reason) if blocking => native_deny(
            dialect,
            &format!("{reason} (Agent Harbor applied the hook's `ask` as `deny`)"),
        ),
        Verdict::Deny(_) | Verdict::Ask(_) => native_allow(
            dialect,
            Some(&format!(
                "Agent Harbor hook `{}`: a `{}` hook cannot block anything; its answer is ignored",
                hook.id,
                event_id(hook.event)
            )),
        ),
    }
}

/// A crash, timeout or unusable payload: on a blocking event, `on-failure`
/// decides; elsewhere the session proceeds.
fn failure(dialect: HookDialect, hook: &SessionHook, problem: &str) -> NativeOutcome {
    let message = format!("Agent Harbor hook `{}` failed: {problem}", hook.id);
    if is_blocking(hook.event) && hook.on_failure == HookOnFailure::Block {
        native_deny(dialect, &format!("{message} (on-failure = block)"))
    } else {
        native_allow(dialect, Some(&message))
    }
}

/// The verdict of a command that exited 0: its standard output, when it is
/// a JSON object, else `allow`.
pub fn verdict_from_stdout(stdout: &[u8]) -> Verdict {
    let text = String::from_utf8_lossy(stdout);
    let Ok(Value::Object(answer)) = serde_json::from_str::<Value>(text.trim()) else {
        return Verdict::Allow;
    };
    let reason = answer
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("denied by an Agent Harbor hook")
        .to_string();
    match answer.get("decision").and_then(Value::as_str) {
        Some("deny") => Verdict::Deny(reason),
        Some("ask") => Verdict::Ask(reason),
        _ => Verdict::Allow,
    }
}

/// Run `hook`'s command with `stdin`, stopping it (and every process it
/// started in its process group) at the hook's deadline.
fn run_command(hook: &SessionHook, stdin: &[u8], cwd: Option<&Path>) -> CommandRun {
    let Some((program, args)) = hook.argv.split_first() else {
        return CommandRun::NotStarted("the hook has an empty command".to_string());
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("AH_AGENT_HOOK_ID", &hook.id)
        .env("AH_AGENT_HOOK_EVENT", event_id(hook.event));
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return CommandRun::NotStarted(format!("{program}: {error}")),
    };
    // Feed stdin from a thread: a command that never reads it must not
    // block the shim past its deadline.
    let input = stdin.to_vec();
    let writer = child.stdin.take().map(|mut pipe| {
        std::thread::spawn(move || {
            use std::io::Write as _;
            let _ = pipe.write_all(&input);
        })
    });
    let stdout = child.stdout.take().map(read_limited);
    let stderr = child.stderr.take().map(read_limited);
    let deadline = Instant::now() + Duration::from_millis(hook.deadline_ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => return CommandRun::NotStarted(format!("waiting for {program}: {error}")),
        }
    };
    let Some(status) = status else {
        stop_group(&mut child);
        return CommandRun::TimedOut;
    };
    // A process the command left running in its group keeps the pipes open.
    // Wait for the readers until the deadline, then stop what is left: the
    // group still has members then, so its id cannot have been reused.
    while [stdout.as_ref(), stderr.as_ref()]
        .into_iter()
        .flatten()
        .any(|reader| !reader.is_finished())
    {
        if Instant::now() >= deadline {
            stop_group(&mut child);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let collect = |handle: Option<std::thread::JoinHandle<Vec<u8>>>| {
        handle.and_then(|handle| handle.join().ok()).unwrap_or_default()
    };
    CommandRun::Exited {
        code: status.code(),
        stdout: collect(stdout),
        stderr: collect(stderr),
    }
}

/// Read a pipe to its end on a thread, keeping at most [`OUTPUT_LIMIT`]
/// bytes (and draining the rest, so the command never blocks on a full
/// pipe).
fn read_limited<R: std::io::Read + Send + 'static>(
    mut pipe: R,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    let room = OUTPUT_LIMIT.saturating_sub(kept.len());
                    kept.extend_from_slice(&buffer[..read.min(room)]);
                }
            }
        }
        kept
    })
}

/// Stop the command's process group (Unix), or the command (elsewhere), and
/// reap it. Called only while the group has members (the command has not
/// been reaped, or a process it started still holds its pipes), so the group
/// id is still the command's.
fn stop_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: `killpg` only sends a signal; the group is the one the
            // command was started in (`process_group(0)` made its pid the
            // group id), so nothing outside it is signalled.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Read all of standard input (the agent's payload).
pub fn read_stdin() -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::io::stdin().lock().read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::super::session::{FORMAT, SessionHook, deadline_ms, digest};
    use super::*;

    fn hook(event: HookEvent, script: &str, on_failure: HookOnFailure) -> SessionHook {
        SessionHook {
            id: "h".to_string(),
            key: "agent-config.hooks.h".to_string(),
            event,
            matcher: None,
            argv: vec!["sh".to_string(), "-c".to_string(), script.to_string()],
            timeout_secs: 2,
            deadline_ms: deadline_ms(2),
            on_failure,
        }
    }

    fn invoke(
        hooks: Vec<SessionHook>,
        shared: bool,
        env: Option<&str>,
        stdin: &[u8],
    ) -> NativeOutcome {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = SessionHooks {
            format: FORMAT,
            session: "sess".to_string(),
            agent: "claude".to_string(),
            agent_version: None,
            dialect: "claude".to_string(),
            shared_location: shared,
            hooks,
        };
        let bytes = snapshot.to_bytes();
        let path = dir.path().join("session.json");
        std::fs::write(&path, &bytes).unwrap();
        run(&ShimInvocation {
            session_file: &path,
            digest: &digest(&bytes),
            hook_id: "h",
            stdin,
            session_env: env,
        })
    }

    const BASH: &[u8] =
        br#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#;

    #[test]
    fn exit_two_denies_with_the_reason() {
        let out = invoke(
            vec![hook(
                HookEvent::PreToolUse,
                "echo no way >&2; exit 2",
                HookOnFailure::Allow,
            )],
            false,
            None,
            BASH,
        );
        assert_eq!(out.exit_code, 2);
        assert_eq!(String::from_utf8_lossy(&out.stderr), "no way\n");
    }

    #[test]
    fn the_command_reads_the_neutral_payload() {
        let out = invoke(
            vec![hook(
                HookEvent::PreToolUse,
                r#"grep -q '"tool":"shell"' && echo '{"decision":"deny","reason":"saw shell"}'"#,
                HookOnFailure::Allow,
            )],
            false,
            None,
            BASH,
        );
        assert_eq!(out.exit_code, 2, "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "saw shell\n");
    }

    #[test]
    fn ask_is_applied_as_deny_and_noted() {
        let out = invoke(
            vec![hook(
                HookEvent::PreToolUse,
                r#"echo '{"decision":"ask","reason":"check"}'"#,
                HookOnFailure::Allow,
            )],
            false,
            None,
            BASH,
        );
        assert_eq!(out.exit_code, 2);
        assert!(String::from_utf8_lossy(&out.stderr).contains("`ask` as `deny`"));
    }

    #[test]
    fn on_failure_decides_a_crash_or_timeout_on_a_blocking_event() {
        let allow = invoke(
            vec![hook(HookEvent::PreToolUse, "exit 7", HookOnFailure::Allow)],
            false,
            None,
            BASH,
        );
        assert_eq!(allow.exit_code, 0, "{allow:?}");
        let block = invoke(
            vec![hook(HookEvent::PreToolUse, "exit 7", HookOnFailure::Block)],
            false,
            None,
            BASH,
        );
        assert_eq!(block.exit_code, 2, "{block:?}");
        let started = Instant::now();
        let timeout = invoke(
            vec![hook(
                HookEvent::PreToolUse,
                "sleep 30",
                HookOnFailure::Block,
            )],
            false,
            None,
            BASH,
        );
        assert_eq!(timeout.exit_code, 2, "{timeout:?}");
        assert!(String::from_utf8_lossy(&timeout.stderr).contains("did not finish"));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the group was stopped"
        );
        // Not a blocking event: a deny or a failure blocks nothing.
        let post = invoke(
            vec![hook(HookEvent::PostToolUse, "exit 2", HookOnFailure::Block)],
            false,
            None,
            BASH,
        );
        assert_eq!(post.exit_code, 0, "{post:?}");
    }

    #[test]
    fn a_matcher_skips_other_tools() {
        let mut only_edit = hook(HookEvent::PreToolUse, "exit 2", HookOnFailure::Allow);
        only_edit.matcher = Some("edit".to_string());
        assert_eq!(
            invoke(vec![only_edit.clone()], false, None, BASH).exit_code,
            0
        );
        only_edit.matcher = Some("sh*".to_string());
        assert_eq!(invoke(vec![only_edit], false, None, BASH).exit_code, 2);
        assert!(matcher_matches("mcp:github", "mcp:github:create_issue"));
        assert!(!matcher_matches("mcp:github", "mcp:gitlab:x"));
        assert!(matcher_matches("mcp:github:*", "mcp:github:create_issue"));
    }

    #[test]
    fn a_shared_registration_runs_only_in_its_session() {
        let deny = || vec![hook(HookEvent::PreToolUse, "exit 2", HookOnFailure::Allow)];
        assert_eq!(invoke(deny(), true, Some("other"), BASH).exit_code, 0);
        assert_eq!(invoke(deny(), true, Some("sess"), BASH).exit_code, 2);
    }

    /// Regression: a shared registration run without the session variable
    /// (an agent that does not pass its environment to hooks, such as Goose
    /// under Flatpak) used to be answered `allow` without running the hook,
    /// so a user's deny hook silently did not deny. A missing variable now
    /// runs the hook: the guard fails closed.
    #[test]
    fn a_shared_registration_without_the_session_variable_still_runs() {
        let deny = || vec![hook(HookEvent::PreToolUse, "exit 2", HookOnFailure::Allow)];
        assert_eq!(invoke(deny(), true, None, BASH).exit_code, 2);
        assert_eq!(invoke(deny(), false, None, BASH).exit_code, 2);
    }

    #[test]
    fn an_untrusted_snapshot_or_unknown_id_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.json");
        let out = run(&ShimInvocation {
            session_file: &path,
            digest: "sha256:00",
            hook_id: "h",
            stdin: BASH,
            session_env: None,
        });
        assert_eq!(out.exit_code, 2);
        let other = invoke(
            vec![SessionHook {
                id: "not-h".to_string(),
                ..hook(HookEvent::PreToolUse, "true", HookOnFailure::Allow)
            }],
            false,
            None,
            BASH,
        );
        assert_eq!(other.exit_code, 2, "{other:?}");
    }

    /// Regression: an untrusted snapshot used to answer exit status 2 on
    /// every event, which Claude Code and Codex CLI read on `Stop` as "do not
    /// stop", keeping the turn going on every stop. A payload that names a
    /// non-blocking native event now lets the session proceed; one that
    /// names a blocking event, or none, is still denied.
    #[test]
    fn an_untrusted_snapshot_blocks_only_where_something_can_be_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.json");
        let answer = |stdin: &[u8]| {
            run(&ShimInvocation {
                session_file: &path,
                digest: "sha256:00",
                hook_id: "h",
                stdin,
                session_env: None,
            })
        };
        for stdin in [
            &br#"{"hook_event_name":"Stop"}"#[..],
            br#"{"hook_event_name":"AfterAgent"}"#,
            br#"{"hook_event_name":"SessionStart"}"#,
            br#"{"hook_event_name":"PostToolUse","tool_name":"Bash"}"#,
            br#"{"hook":"event","input":{"event":{"type":"session.idle"}}}"#,
            br#"{"hook":"tool.execute.after","input":{}}"#,
            br#"{"name":"tool.result","event":{}}"#,
        ] {
            let out = answer(stdin);
            assert_eq!(
                out.exit_code,
                0,
                "{}: {out:?}",
                String::from_utf8_lossy(stdin)
            );
            assert!(String::from_utf8_lossy(&out.stderr).contains("refused to run"));
        }
        for stdin in [
            BASH,
            br#"{"hook_event_name":"BeforeTool"}"#,
            br#"{"hook_event_name":"UserPromptSubmit"}"#,
            br#"{"hook_event_name":"BeforeAgent"}"#,
            br#"{"hook":"tool.execute.before","input":{}}"#,
            br#"{"hook":"chat.message","input":{}}"#,
            br#"{"name":"tool.call","event":{}}"#,
            br#"{"hook_event_name":"SomethingNew"}"#,
            br#"{}"#,
            b"not json",
        ] {
            let out = answer(stdin);
            assert_eq!(
                out.exit_code,
                2,
                "{}: {out:?}",
                String::from_utf8_lossy(stdin)
            );
        }
    }

    #[test]
    fn stdout_answers_are_read_defensively() {
        assert_eq!(verdict_from_stdout(b""), Verdict::Allow);
        assert_eq!(verdict_from_stdout(b"plain text"), Verdict::Allow);
        assert_eq!(
            verdict_from_stdout(br#"{"decision":"allow"}"#),
            Verdict::Allow
        );
        assert_eq!(
            verdict_from_stdout(br#"{"decision":"deny","reason":"r"}"#),
            Verdict::Deny("r".to_string())
        );
    }
}
