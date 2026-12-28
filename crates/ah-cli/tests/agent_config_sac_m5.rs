// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M5 tests of Shared Agent Configuration hooks at the `ah` boundary
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Hooks.md`).
//!
//! - `sac_m5_pre_tool_use_deny_blocks_per_agent` feeds each agent's
//!   **recorded** native pre-tool payload (the fixtures under
//!   `crates/ah-agents/tests/fixtures/agent-hooks/`, written by the installed
//!   agent binaries) to the real `ah` binary, run exactly as the registration
//!   the translator planned says, with a user hook that exits 2, and checks
//!   the agent-native deny: exit status 2 and the reason alone on standard
//!   error (what every measured agent blocks on). Nothing is mocked: the
//!   configuration is resolved by the real resolver, the plan and the session
//!   snapshot are the translator's, and the hook is a real shell command.
//! - `sac_m5_documented_payload_deny_per_agent` does the same for the rows
//!   that deliver on a documented basis (Qwen Code, Copilot CLI, Cursor CLI,
//!   Goose) and for Antigravity CLI's dialect, with payloads written from
//!   each agent's documentation (no recorded payload exists: the agents are
//!   not installed on the measuring host, or ran no hook), and checks each
//!   documented native deny (exit 2, plus Cursor's and Copilot's JSON; JSON
//!   alone for Antigravity CLI).
//! - `sac_m5_repo_hook_requires_consent` plans a launch with the real consent
//!   store (an in-memory `ah_local_db` database, the store's own schema) and
//!   the launch's own planning function.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::hooks::HookRuntime;
use ah_agents::agent_config::hooks::session::{
    FORMAT, SESSION_ENV, SessionHook, SessionHooks, deadline_ms, digest,
};
use ah_agents::agent_config::report::ReportResult;
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, TargetAgent, plan};
use ah_config_types::agent_config::{HookEvent, HookOnFailure, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{Basis, config_facet};
use ah_scenario_format::agent_question::config_facet_records::HOOKS;
use serde_json::{Value, json};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "agent-config-sac-m5";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../ah-agents/tests/fixtures/agent-hooks")
}

/// The reason the user hook gives, alone on its standard error.
const REASON: &str = "SAC-M5: shell call blocked by policy";

/// A user hook that denies a neutral `shell` call whose arguments contain
/// the fixtures' marker (`echo ah-deny-me`), and allows anything else. It
/// reads the **neutral** payload: `"tool":"shell"` is the shim's mapping of
/// the agent's own tool name, so a payload the shim failed to translate is
/// allowed and the test fails.
const DENY_SCRIPT: &str = r#"payload=$(cat); case "$payload" in *'"tool":"shell"'*ah-deny-me*) echo 'SAC-M5: shell call blocked by policy' >&2; exit 2;; esac; exit 0"#;

fn hook_config() -> String {
    format!(
        "[[agent-config.hooks]]\nid = \"guard\"\nevent = \"pre-tool-use\"\nmatcher = \"shell\"\n\
         command = {}\n",
        toml::Value::String(DENY_SCRIPT.to_string())
    )
}

fn layer(tag: &str, tier: ConfigScopeTier, toml_text: &str) -> ConfigLayerView {
    ConfigLayerView {
        scope: ScopeRef::new(tag, tier),
        origin: None,
        document: serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("TOML"))
            .expect("JSON"),
    }
}

fn runtime() -> HookRuntime {
    HookRuntime {
        ah_program: ah_bin().to_string_lossy().into_owned(),
        command_shell: vec!["sh".into(), "-c".into()],
        own_command_shell: vec!["sh".into(), "-c".into()],
    }
}

/// Run `argv` (the registered command) with `stdin` and `env`.
fn run_registered(argv: &[String], stdin: &[u8], env: &[(String, String)], cwd: &Path) -> Output {
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        // The runner's own guard variable is not the launch's; the launch's
        // (for a registration in a shared home) is set next.
        .env_remove(SESSION_ENV)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the registered command");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().expect("wait for the shim")
}

/// The registered argv of hook `guard` in a delivered plan: a launch form's
/// entry, or the command a file form carries.
fn registered_argv(plan: &AgentConfigPlan) -> Vec<String> {
    if let Some(hooks) = &plan.delivery.launch_hooks {
        let entry = hooks.entries.iter().find(|e| e.hook_id == "guard").expect("guard entry");
        return entry.argv.clone();
    }
    for file in &plan.delivery.files {
        let text = String::from_utf8_lossy(&file.contents);
        let name = file.path.to_string_lossy();
        if name.ends_with("hooks/session.json") {
            continue;
        }
        if name.ends_with(".ts") {
            // `const SHIM: string[] = [...];` then the hook id.
            let line = text
                .lines()
                .find(|line| line.starts_with("const SHIM: string[] = "))
                .expect("the plugin's shim argv");
            let array = line.trim_start_matches("const SHIM: string[] = ").trim_end_matches(';');
            let mut argv: Vec<String> = serde_json::from_str(array).expect("a JSON array");
            argv.push("guard".into());
            return argv;
        }
        if name.ends_with(".json") && text.contains("agent-hook") {
            let document: Value = serde_json::from_str(&text).expect("JSON registration");
            // Gemini's, the Claude-shaped (Grok, Qwen, Goose), Copilot's and
            // Cursor's pre-tool entry.
            let command = [
                "/hooks/BeforeTool/0/hooks/0/command",
                "/hooks/PreToolUse/0/hooks/0/command",
                "/hooks/preToolUse/0/bash",
                "/hooks/preToolUse/0/command",
            ]
            .iter()
            .find_map(|pointer| document.pointer(pointer))
            .and_then(Value::as_str)
            .expect("the pre-tool entry's command");
            return shell_words::split(command).expect("a shell command line");
        }
    }
    panic!("no registration for guard in {:#?}", plan.delivery.files);
}

/// A planned and delivered registration of hook `guard`: what the agent
/// would run, the environment the launch gives it, the workspace, and what
/// must outlive the run (the session directory and the managed home).
struct Registered {
    argv: Vec<String>,
    env: Vec<(String, String)>,
    workspace: PathBuf,
    keep: (
        tempfile::TempDir,
        ah_agents::agent_config::delivery::DeliveredAgentConfig,
    ),
}

/// Plan `resolution` for `agent` at `version` with the translator, deliver
/// it into a managed home and a git workspace (Cursor CLI's form is the
/// workspace's), and return the registration of hook `guard`.
fn register(
    resolution: &ah_config_types::agent_config::AgentConfigResolution,
    agent: AgentSoftware,
    version: &str,
    dir: &str,
    log: &mut FailureLog,
) -> Registered {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workspace)
        .status()
        .expect("git init");
    assert!(init.success(), "git init");
    let context = DeliveryContext {
        session_dir: root.path().join("sessions").join(format!("sess-{dir}")),
        home: AgentHome::Managed(home),
        workspace: workspace.clone(),
        first_turn: true,
    };
    let plan = plan(
        &AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: runtime(),
        },
        &TargetAgent::new(agent, Some(version.into())),
        &context,
    );
    log.note(&format!("{dir}: report {:#?}", plan.report));
    let guard = plan.report.lines.iter().find(|l| l.name == "guard").expect("guard line");
    assert!(guard.result.reached_agent(), "{dir}: {guard:?}");
    let delivered = plan.deliver().expect("deliver");
    Registered {
        argv: registered_argv(&plan),
        env: plan.delivery.env.clone(),
        workspace,
        keep: (root, delivered),
    }
}

/// The payload a pre-tool fixture becomes on the shim's standard input: the
/// command-hook agents' stdin as recorded; for OpenCode and Amp, what the
/// generated plugin sends (`registration::opencode_plugin`, `amp_plugin`):
/// the plugin function's arguments with the hook's name.
fn shim_input(agent_dir: &str, fixture: &Value) -> Vec<u8> {
    let value = match agent_dir {
        "opencode" => json!({
            "hook": "tool.execute.before",
            "input": fixture["input"],
            "output": fixture["output"],
        }),
        "amp" => json!({"name": "tool.call", "event": fixture["event"]}),
        _ => fixture.clone(),
    };
    serde_json::to_vec(&value).unwrap()
}

/// A snapshot written by hand for a dialect no launcher delivers yet (Kimi
/// Code has no launcher; Amp's facet is unverified), with the same hook the
/// translator would write: returns the registered argv.
fn hand_snapshot(dir: &Path, agent: &str, dialect: &str) -> Vec<String> {
    let snapshot = SessionHooks {
        format: FORMAT,
        session: "hand".into(),
        agent: agent.into(),
        agent_version: None,
        dialect: dialect.into(),
        shared_location: false,
        hooks: vec![SessionHook {
            id: "guard".into(),
            key: "agent-config.hooks.guard".into(),
            event: HookEvent::PreToolUse,
            matcher: Some("shell".into()),
            argv: vec!["sh".into(), "-c".into(), DENY_SCRIPT.into()],
            timeout_secs: 60,
            deadline_ms: deadline_ms(60),
            on_failure: HookOnFailure::Allow,
        }],
    };
    let bytes = snapshot.to_bytes();
    let path = dir.join(format!("{dialect}-session.json"));
    std::fs::write(&path, &bytes).unwrap();
    ah_agents::agent_config::hooks::registration::shim_argv(
        &ah_bin().to_string_lossy(),
        &path.to_string_lossy(),
        &digest(&bytes),
        "guard",
    )
}

/// A `pre-tool-use` hook exiting 2 blocks the tool call, driven by each
/// agent's recorded native payload: the shim answers with the agent's
/// native deny (exit 2, the reason alone on standard error), and lets the
/// agent's recorded allowed call through (exit 0, nothing on standard
/// error).
#[test]
fn sac_m5_pre_tool_use_deny_blocks_per_agent() {
    let mut log = FailureLog::new(SUITE, "sac_m5_pre_tool_use_deny_blocks_per_agent");
    let resolution = resolve_agent_config(
        &[layer("user", ConfigScopeTier::Configured, &hook_config())],
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    let scratch = tempfile::tempdir().unwrap();

    // (fixture dir, version dir, deny fixture, allowed fixture, launcher,
    // whether the deny fixture is blocked)
    type Row = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        Option<(AgentSoftware, &'static str)>,
        bool,
    );
    let rows: &[Row] = &[
        (
            "claude-code",
            "2.1.322",
            "PreToolUse.json",
            "PreToolUse.allowed.json",
            Some((AgentSoftware::Claude, "2.1.322 (Claude Code)")),
            true,
        ),
        (
            "codex",
            "0.167.1",
            "PreToolUse.json",
            "PreToolUse.allowed.json",
            Some((AgentSoftware::Codex, "codex-cli 0.167.1")),
            true,
        ),
        (
            "gemini",
            "0.68.0",
            "BeforeTool.json",
            "BeforeTool.allowed.json",
            Some((AgentSoftware::Gemini, "0.68.0")),
            true,
        ),
        (
            "grok",
            "1.0.77",
            "PreToolUse.json",
            "PreToolUse.allowed.json",
            Some((AgentSoftware::Grok, "1.0.77")),
            true,
        ),
        (
            "muse",
            "1.4.15",
            "PreToolUse.json",
            "PreToolUse.allowed.json",
            Some((AgentSoftware::Muse, "1.4.15")),
            true,
        ),
        (
            "opencode",
            "1.19.5",
            "tool.execute.before.json",
            "tool.execute.before.allowed.json",
            Some((AgentSoftware::Opencode, "1.19.5")),
            true,
        ),
        // Kimi Code has no launcher in Agent Harbor; Amp's deny is not
        // measured, so its facet delivers nothing. Their translation is
        // still driven through the shim, from a snapshot written by hand.
        (
            "kimi",
            "2.5.3",
            "PreToolUse.json",
            "PreToolUse.allowed.json",
            None,
            true,
        ),
        // The recorded Amp call names `Bash`, a tool Amp 0.0.1794369644 does
        // not have (its run failed with `tool "Bash" not found`; the
        // fixture's observations.md): the shared tool mapping gives it no
        // neutral name, so the `shell` hook does not run and the call is
        // answered `allow`.
        (
            "amp",
            "0.0.1794369644",
            "tool.call.json",
            "tool.call.allowed.json",
            None,
            false,
        ),
    ];
    for &(dir, version, deny, allowed, launcher, blocked) in rows {
        let read = |name: &str| -> Value {
            let path = fixtures().join(dir).join(version).join(name);
            serde_json::from_slice(
                &std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
            )
            .expect("fixture JSON")
        };
        let (argv, env, workdir, _keep) = match launcher {
            Some((agent, agent_version)) => {
                let registered = register(&resolution, agent, agent_version, dir, &mut log);
                (
                    registered.argv,
                    registered.env,
                    registered.workspace,
                    Some(registered.keep),
                )
            }
            None => {
                let dialect = dir;
                (
                    hand_snapshot(scratch.path(), dir, dialect),
                    Vec::new(),
                    scratch.path().to_path_buf(),
                    None,
                )
            }
        };
        log.note(&format!("{dir}: registered argv {argv:?}"));
        assert_eq!(
            argv[0],
            ah_bin().to_string_lossy(),
            "{dir}: the registration runs ah"
        );
        assert_eq!(&argv[1..3], ["agent-hook", "run"], "{dir}");

        let denied = run_registered(&argv, &shim_input(dir, &read(deny)), &env, &workdir);
        log.output(&format!("{dir} deny"), &denied);
        if !blocked {
            assert_eq!(
                denied.status.code(),
                Some(0),
                "{dir}: a call whose tool has no neutral name does not run a `shell` hook"
            );
            assert!(
                denied.stdout.is_empty() && denied.stderr.is_empty(),
                "{dir}"
            );
            // The same recorded call naming the agent's own shell tool
            // (`shell_command`, `agent_config::tools`) is blocked, so the
            // row still drives the dialect's deny through the shim.
            let mut own_shell = read(deny);
            own_shell["event"]["tool"] = json!("shell_command");
            let renamed = run_registered(&argv, &shim_input(dir, &own_shell), &env, &workdir);
            log.output(&format!("{dir} deny (own shell tool)"), &renamed);
            assert_eq!(
                renamed.status.code(),
                Some(2),
                "{dir}: a call of the agent's shell tool is blocked"
            );
            assert_eq!(
                String::from_utf8_lossy(&renamed.stderr),
                format!("{REASON}\n"),
                "{dir}: the reason, alone, on standard error"
            );
            continue;
        }
        assert_eq!(
            denied.status.code(),
            Some(2),
            "{dir}: the deny fixture is blocked"
        );
        assert_eq!(
            String::from_utf8_lossy(&denied.stderr),
            format!("{REASON}\n"),
            "{dir}: the reason, alone, on standard error"
        );
        assert!(
            denied.stdout.is_empty(),
            "{dir}: nothing on standard output"
        );
        // A registration in a shared managed home is guarded by the session
        // variable: another session's value skips the hook, and a missing
        // one still runs it (the guard fails closed, Hooks.md
        // § Session-private registration).
        if env.iter().any(|(name, _)| name == SESSION_ENV) {
            let other = [(SESSION_ENV.to_string(), "another-session".to_string())];
            let skipped = run_registered(&argv, &shim_input(dir, &read(deny)), &other, &workdir);
            log.output(&format!("{dir} deny, another session"), &skipped);
            assert_eq!(
                skipped.status.code(),
                Some(0),
                "{dir}: another session's run skips the hook"
            );
            let unguarded = run_registered(&argv, &shim_input(dir, &read(deny)), &[], &workdir);
            log.output(&format!("{dir} deny, no session variable"), &unguarded);
            assert_eq!(
                unguarded.status.code(),
                Some(2),
                "{dir}: without the session variable the hook still runs"
            );
        }

        let passed = run_registered(&argv, &shim_input(dir, &read(allowed)), &env, &workdir);
        log.output(&format!("{dir} allowed"), &passed);
        assert_eq!(
            passed.status.code(),
            Some(0),
            "{dir}: the allowed fixture passes"
        );
        assert!(
            passed.stderr.is_empty(),
            "{dir}: {:?}",
            String::from_utf8_lossy(&passed.stderr)
        );
    }

    // No recorded payload exists for these agents. The documented rows
    // deliver on a documented basis and are driven with their documented
    // payloads by `sac_m5_documented_payload_deny_per_agent`; every other
    // one registers nothing.
    for (agent, version) in [
        (AgentSoftware::Qwen, "0.23.4"),
        (AgentSoftware::Copilot, "1.0.105"),
        (AgentSoftware::CursorCli, "2026.11.10-731fb78"),
        (AgentSoftware::Goose, "1.61.1"),
    ] {
        let facet = config_facet(agent, Some(version), HOOKS);
        log.note(&format!("documented: {agent:?}: {:?}", facet.support));
        assert!(
            facet.support.delivers() && matches!(facet.basis, Some(Basis::Documented { .. })),
            "{agent:?} delivers on a documented basis: {facet:?}"
        );
    }
    for agent in [
        AgentSoftware::Cursor,
        AgentSoftware::AntiGravity,
        AgentSoftware::Antigravity,
        AgentSoftware::Zcode,
        AgentSoftware::MinimaxCode,
    ] {
        let facet = config_facet(agent, Some("99.0.0"), HOOKS);
        log.note(&format!("not covered: {agent:?}: {:?}", facet.support));
        assert!(
            !facet.support.delivers(),
            "{agent:?} has no fixture yet delivers: {facet:?}"
        );
    }
}

/// The documented rows' pre-tool deny, through the real `ah` and the
/// registration the translator planned (Qwen Code, Copilot CLI, Cursor CLI,
/// Goose) or a hand-written snapshot (Antigravity CLI, whose facet does not
/// deliver: no hook ran under `agy -p`). No recorded payload exists for
/// them: these agents are not installed on the measuring host, or ran no
/// hook, so each payload is the **documented** shape, written here from the
/// agent's own documentation or source (cited per row), not a fixture. The
/// user hook reads the neutral payload, so a payload the shim failed to
/// translate is allowed and the test fails; each agent's documented native
/// deny is checked.
#[test]
fn sac_m5_documented_payload_deny_per_agent() {
    let mut log = FailureLog::new(SUITE, "sac_m5_documented_payload_deny_per_agent");
    let resolution = resolve_agent_config(
        &[layer("user", ConfigScopeTier::Configured, &hook_config())],
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    let scratch = tempfile::tempdir().unwrap();

    /// What the agent reads back.
    #[derive(Debug)]
    enum Deny {
        /// Exit status 2 and the reason alone on standard error.
        ExitTwo,
        /// Exit status 2, the reason on standard error, and this JSON on
        /// standard output.
        ExitTwoAndJson(Value),
        /// Exit status 0 and this JSON on standard output.
        Json(Value),
    }
    let call = |command: &str| json!({ "command": command });
    // (name, launcher and version, payload of a `command`, expected deny,
    // expected standard output of an allowed call)
    type PayloadOf = Box<dyn Fn(&str) -> Value>;
    type Row = (
        &'static str,
        Option<(AgentSoftware, &'static str)>,
        PayloadOf,
        Deny,
        &'static str,
    );
    let rows: Vec<Row> = vec![
        (
            // Qwen Code's hooks guide (qwen-code 0.23.4,
            // `docs/features/hooks.md`: common fields and PreToolUse input);
            // its shell tool is `run_shell_command`.
            "qwen",
            Some((AgentSoftware::Qwen, "0.23.4")),
            Box::new(move |command| {
                json!({
                    "session_id": "qwen-session",
                    "transcript_path": "/tmp/t.jsonl",
                    "cwd": "/tmp",
                    "hook_event_name": "PreToolUse",
                    "timestamp": "2026-12-06T00:00:00Z",
                    "permission_mode": "default",
                    "tool_name": "run_shell_command",
                    "tool_input": call(command),
                })
            }),
            Deny::ExitTwo,
            "",
        ),
        (
            // Copilot CLI's hooks reference: `toolName`, `toolArgs` as a
            // JSON string; its shell tool is `bash`.
            "copilot",
            Some((AgentSoftware::Copilot, "1.0.105")),
            Box::new(move |command| {
                json!({
                    "timestamp": 1_796_515_200_000_u64,
                    "cwd": "/tmp",
                    "toolName": "bash",
                    "toolArgs": call(command).to_string(),
                })
            }),
            Deny::ExitTwoAndJson(json!({
                "permissionDecision": "deny",
                "permissionDecisionReason": REASON,
            })),
            "",
        ),
        (
            // cursor-agent 2026.11.10-731fb78's hook payload members
            // (`hook_event_name`, `conversation_id`, `workspace_roots`,
            // `tool_name`, `tool_input`); its shell tool is `Shell`.
            "cursor",
            Some((AgentSoftware::CursorCli, "2026.11.10-731fb78")),
            Box::new(move |command| {
                json!({
                    "conversation_id": "cursor-conversation",
                    "generation_id": "g",
                    "hook_event_name": "preToolUse",
                    "workspace_roots": ["/tmp"],
                    "tool_name": "Shell",
                    "tool_input": call(command),
                    "tool_use_id": "t",
                })
            }),
            Deny::ExitTwoAndJson(json!({
                "permission": "deny",
                "user_message": REASON,
                "agent_message": REASON,
            })),
            "",
        ),
        (
            // Goose's hooks guide (`event`, `session_id`, `tool_name`,
            // `tool_input`, `working_dir`); its shell tool is `shell`.
            "goose",
            Some((AgentSoftware::Goose, "1.61.1")),
            Box::new(move |command| {
                json!({
                    "event": "PreToolUse",
                    "session_id": "goose-session",
                    "tool_name": "shell",
                    "tool_input": call(command),
                    "working_dir": "/tmp",
                    "tool_call_id": "t",
                })
            }),
            Deny::ExitTwo,
            "",
        ),
        (
            // Antigravity CLI 1.5.5's embedded "Lifecycle Hooks" document
            // (camelCase, `toolCall {id, name, args}`); its shell tool is
            // `run_command` with `CommandLine`.
            "antigravity",
            None,
            Box::new(|command| {
                json!({
                    "conversationId": "agy-conversation",
                    "workspacePaths": ["/tmp"],
                    "hookEventName": "PreToolUse",
                    "cwd": "/tmp",
                    "toolCall": {
                        "id": "t",
                        "name": "run_command",
                        "args": { "CommandLine": command },
                    },
                    "stepIdx": 1,
                })
            }),
            Deny::Json(json!({"decision": "deny", "reason": REASON})),
            "{}\n",
        ),
    ];
    for (name, launcher, payload, deny, allowed_stdout) in rows {
        let (argv, env, workdir, _keep) = match launcher {
            Some((agent, version)) => {
                let registered = register(&resolution, agent, version, name, &mut log);
                (
                    registered.argv,
                    registered.env,
                    registered.workspace,
                    Some(registered.keep),
                )
            }
            None => (
                hand_snapshot(scratch.path(), "agy", name),
                Vec::new(),
                scratch.path().to_path_buf(),
                None,
            ),
        };
        log.note(&format!("{name}: registered argv {argv:?}"));
        assert_eq!(&argv[1..3], ["agent-hook", "run"], "{name}");
        let input = |command: &str| serde_json::to_vec(&payload(command)).unwrap();

        let denied = run_registered(&argv, &input("echo ah-deny-me"), &env, &workdir);
        log.output(&format!("{name} deny"), &denied);
        let stdout_json = || -> Value {
            serde_json::from_slice(&denied.stdout).unwrap_or_else(|error| {
                panic!(
                    "{name}: standard output is JSON ({error}): {:?}",
                    String::from_utf8_lossy(&denied.stdout)
                )
            })
        };
        match &deny {
            Deny::ExitTwo | Deny::ExitTwoAndJson(_) => {
                assert_eq!(denied.status.code(), Some(2), "{name}: blocked");
                assert_eq!(
                    String::from_utf8_lossy(&denied.stderr),
                    format!("{REASON}\n"),
                    "{name}: the reason, alone, on standard error"
                );
                match &deny {
                    Deny::ExitTwoAndJson(expected) => {
                        assert_eq!(&stdout_json(), expected, "{name}: the JSON deny");
                    }
                    _ => assert!(denied.stdout.is_empty(), "{name}: nothing on stdout"),
                }
            }
            Deny::Json(expected) => {
                assert_eq!(denied.status.code(), Some(0), "{name}: a JSON answer");
                assert_eq!(&stdout_json(), expected, "{name}: the JSON deny");
                assert!(denied.stderr.is_empty(), "{name}");
            }
        }

        let passed = run_registered(&argv, &input("echo ah-allowed"), &env, &workdir);
        log.output(&format!("{name} allowed"), &passed);
        assert_eq!(passed.status.code(), Some(0), "{name}: allowed");
        assert_eq!(
            String::from_utf8_lossy(&passed.stdout),
            allowed_stdout,
            "{name}: the allow answer"
        );
        assert!(passed.stderr.is_empty(), "{name}");
    }
}

/// A hook a repository layer introduces is not registered until the user
/// consents to it, and is withheld again when its command changes; the same
/// hook from the user's own layer needs no consent.
#[tokio::test]
async fn sac_m5_repo_hook_requires_consent() {
    use ah_cli::agent_config_consent::ConsentTerms;
    use ah_cli::agent_config_launch::plan_launch;

    let mut log = FailureLog::new(SUITE, "sac_m5_repo_hook_requires_consent");
    let db = ah_local_db::Database::open_in_memory().await.expect("in-memory consent store");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let context = DeliveryContext {
        session_dir: root.path().join("sessions").join("s"),
        home: AgentHome::Managed(home),
        workspace: root.path().to_path_buf(),
        first_turn: true,
    };
    let target = TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into()));
    let repo_hook = |command: &str| {
        format!(
            "[[agent-config.hooks]]\nid = \"guard\"\nevent = \"pre-tool-use\"\ncommand = \"{command}\"\n"
        )
    };
    let terms = ConsentTerms::new(Some(root.path()), None, runtime());
    let plan_with = |toml_text: String, tier: ConfigScopeTier| {
        let layers = vec![layer(
            if tier == ConfigScopeTier::Untrusted {
                "repo"
            } else {
                "user"
            },
            tier,
            &toml_text,
        )];
        let context = context.clone();
        let target = target.clone();
        let db = &db;
        let terms = &terms;
        async move {
            plan_launch(
                &layers,
                &[],
                &target,
                &context,
                SessionPolicy::UNRESTRICTED,
                Some(db),
                &ah_agents::agent_config::LaunchFacts::default(),
                terms,
            )
            .await
        }
    };
    let registered = |plan: &AgentConfigPlan| -> Vec<String> {
        plan.delivery
            .launch_hooks
            .as_ref()
            .map(|hooks| hooks.entries.iter().map(|e| e.hook_id.clone()).collect())
            .unwrap_or_default()
    };
    let guard_line = |plan: &AgentConfigPlan| {
        plan.report
            .lines
            .iter()
            .find(|l| l.key == "agent-config.hooks.guard")
            .cloned()
            .expect("a report line for the hook")
    };

    // 1. Introduced by the repository: withheld, nothing registered.
    let first = plan_with(repo_hook("./guard.sh"), ConfigScopeTier::Untrusted).await;
    log.note(&format!("before consent: {:#?}", first.plan.report));
    assert_eq!(guard_line(&first.plan).result, ReportResult::Withheld);
    assert!(
        registered(&first.plan).is_empty(),
        "no registration before consent"
    );
    assert!(first.plan.delivery.is_empty(), "no snapshot before consent");
    let question = first
        .pending_consent
        .iter()
        .find(|q| q.key == "agent-config.hooks.guard")
        .cloned()
        .expect("a consent question for the hook");
    assert!(question.text.contains("./guard.sh"), "{question:?}");

    // 2. Consented: registered, and the snapshot runs that command.
    ah_cli::agent_config_consent::record_consent(&db, &question, &terms)
        .await
        .unwrap();
    let second = plan_with(repo_hook("./guard.sh"), ConfigScopeTier::Untrusted).await;
    log.note(&format!("after consent: {:#?}", second.plan.report));
    assert!(
        guard_line(&second.plan).result.reached_agent(),
        "{:?}",
        guard_line(&second.plan)
    );
    assert_eq!(registered(&second.plan), ["guard"]);
    let snapshot = second
        .plan
        .delivery
        .files
        .iter()
        .find(|f| f.path.ends_with("hooks/session.json"))
        .expect("the snapshot");
    assert!(String::from_utf8_lossy(&snapshot.contents).contains("./guard.sh"));
    assert!(
        second.pending_consent.is_empty(),
        "{:?}",
        second.pending_consent
    );

    // 3. The command changes: withheld again, a new question.
    let third = plan_with(
        repo_hook("./guard.sh --everything"),
        ConfigScopeTier::Untrusted,
    )
    .await;
    log.note(&format!("changed: {:#?}", third.plan.report));
    assert_eq!(guard_line(&third.plan).result, ReportResult::Withheld);
    assert!(
        registered(&third.plan).is_empty(),
        "a changed command is not registered"
    );
    let changed = third
        .pending_consent
        .iter()
        .find(|q| q.key == "agent-config.hooks.guard")
        .expect("asked again");
    assert_ne!(changed.text, question.text);

    // 4. The user's own layer needs no consent.
    let user = plan_with(
        repo_hook("./guard.sh --everything"),
        ConfigScopeTier::Configured,
    )
    .await;
    assert_eq!(registered(&user.plan), ["guard"]);
}

/// A hook runs under the interpreter of the layer that defines it, and a
/// consent covers a repository's hook with its interpreter: under another one
/// the hook is withheld. A hook of the user that a repository's toggle restores
/// keeps the user's.
#[tokio::test]
async fn a_consent_covers_the_interpreter_of_a_hook() {
    use ah_cli::agent_config_consent::{ConsentTerms, record_consent};
    use ah_cli::agent_config_launch::plan_launch;

    let db = ah_local_db::Database::open_in_memory().await.expect("in-memory consent store");
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let context = DeliveryContext {
        session_dir: root.path().join("sessions").join("s"),
        home: AgentHome::Managed(home),
        workspace: root.path().to_path_buf(),
        first_turn: true,
    };
    let target = TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into()));
    let hook = |id: &str, more: &str| {
        format!(
            "[[agent-config.hooks]]\nid = \"{id}\"\nevent = \"pre-tool-use\"\n\
             command = \"a\"\n{more}"
        )
    };
    let layers = [
        layer(
            "user",
            ConfigScopeTier::Configured,
            &format!(
                "{}{}",
                hook("own", ""),
                hook("restored", "enabled = false\n")
            ),
        ),
        layer(
            "repo",
            ConfigScopeTier::Untrusted,
            &format!(
                "{}[[agent-config.hooks]]\nid = \"restored\"\nenabled = true\n",
                hook("given", "")
            ),
        ),
    ];
    let terms = |repositorys: &str| {
        let runtime = HookRuntime {
            command_shell: vec![repositorys.into(), "-c".into()],
            own_command_shell: vec!["own-sh".into(), "-c".into()],
            ..runtime()
        };
        ConsentTerms::new(Some(root.path()), None, runtime)
    };
    let interpreters = |plan: &AgentConfigPlan| -> Vec<(String, String)> {
        let snapshot = plan
            .delivery
            .files
            .iter()
            .find(|f| f.path.ends_with("hooks/session.json"))
            .expect("the snapshot");
        let snapshot: Value = serde_json::from_slice(&snapshot.contents).expect("JSON");
        let hooks = snapshot["hooks"].as_array().expect("hooks");
        let mut found: Vec<_> = hooks
            .iter()
            .map(|hook| {
                let text = |value: &Value| value.as_str().expect("a string").to_string();
                (text(&hook["id"]), text(&hook["argv"][0]))
            })
            .collect();
        found.sort();
        found
    };
    let runs = |found: &[(&str, &str)]| -> Vec<(String, String)> {
        found.iter().map(|(id, shell)| (id.to_string(), shell.to_string())).collect()
    };
    let facts = ah_agents::agent_config::LaunchFacts::default();
    let session = SessionPolicy::UNRESTRICTED;

    let first = terms("repo-sh");
    let planned = plan_launch(
        &layers,
        &[],
        &target,
        &context,
        session,
        Some(&db),
        &facts,
        &first,
    )
    .await;
    assert_eq!(interpreters(&planned.plan), runs(&[("own", "own-sh")]));
    assert_eq!(planned.pending_consent.len(), 2);
    for question in &planned.pending_consent {
        record_consent(&db, question, &first).await.expect("record");
    }
    let planned = plan_launch(
        &layers,
        &[],
        &target,
        &context,
        session,
        Some(&db),
        &facts,
        &first,
    )
    .await;
    assert_eq!(
        interpreters(&planned.plan),
        runs(&[
            ("given", "repo-sh"),
            ("own", "own-sh"),
            ("restored", "own-sh")
        ])
    );

    let other = terms("other-sh");
    let planned = plan_launch(
        &layers,
        &[],
        &target,
        &context,
        session,
        Some(&db),
        &facts,
        &other,
    )
    .await;
    assert_eq!(
        interpreters(&planned.plan),
        runs(&[("own", "own-sh"), ("restored", "own-sh")])
    );
    let asked: Vec<&str> = planned.pending_consent.iter().map(|query| query.key.as_str()).collect();
    assert_eq!(asked, ["agent-config.hooks.given"]);
}
