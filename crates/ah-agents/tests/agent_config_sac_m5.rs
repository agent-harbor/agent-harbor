// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M5 tests of the Shared Agent Configuration hooks emitter and of the
//! launchers' hook merge (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Hooks.md`).
//!
//! No mocks in the translator tests: the configuration is resolved by the
//! real resolver, the emitter plans against the real capability facet, and
//! delivery writes into real temporary homes. The launcher test runs the real
//! adapters' `prepare_launch` with `true` as the agent binary, which is
//! justified: what is under test is the hook configuration Agent Harbor puts
//! on the agent's command line, which `prepare_launch` returns without
//! starting the agent; that the agents run it is measured
//! (`crates/ah-agents/tests/fixtures/agent-hooks/`) and is SAC-M8's matrix.
//! The shim itself is driven through the real `ah` binary in
//! `crates/ah-cli/tests/agent_config_sac_m5.rs`.
//!
//! Golden files live in `tests/golden/agent_config/hooks/`; run with
//! `AH_UPDATE_GOLDEN=1` to rewrite them after an intended change, and review
//! the diff.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::agent_compaction::launch::codex_launch_overrides;
use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::hooks::HookRuntime;
use ah_agents::agent_config::hooks::registration::{
    LaunchHookRegistration, ShimEntry, amp_plugin, antigravity_plugin_files, muse_hook_overrides,
    shim_argv, zcode_hooks_config,
};
use ah_agents::agent_config::hooks::session::SESSION_ENV;
use ah_agents::agent_config::report::ReportResult;
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, TargetAgent, plan};
use ah_config_types::agent_config::{
    AgentConfigResolution, HookEvent, NoConsent, resolve_agent_config,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{HookRegistration, config_facet};
use ah_scenario_format::agent_question::config_facet_records::HOOKS;

/// A per-test log under `.result/sac-m5-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m5-tests");
        fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "SAC-M5 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    let document: serde_json::Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document,
    };
    let resolution = resolve_agent_config(
        std::slice::from_ref(&layer),
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// The two hooks of the golden test: a blocking tool hook with a matcher and
/// a string command, and a session-end hook with an argv command and a
/// timeout Codex caps.
const GOLDEN_HOOKS: &str = r#"
[[agent-config.hooks]]
id = "guard"
event = "pre-tool-use"
matcher = "shell"
command = "./scripts/guard.sh"

[[agent-config.hooks]]
id = "bye"
event = "session-end"
command = ["notify-send", "bye"]
timeout-secs = 10
"#;

const AH_PROGRAM: &str = "/opt/agent-harbor/bin/ah";

fn runtime() -> HookRuntime {
    HookRuntime {
        ah_program: AH_PROGRAM.to_string(),
        command_shell: vec!["sh".to_string(), "-c".to_string()],
        own_command_shell: vec!["sh".to_string(), "-c".to_string()],
    }
}

/// Each delivering agent at the version its hook facet holds from, as the
/// agent prints it: the measured rows, then the documented ones (Qwen Code's
/// record is `Any`; the others hold from their seeded version).
const DELIVERING: &[(AgentSoftware, &str)] = &[
    (AgentSoftware::Claude, "2.1.322 (Claude Code)"),
    (AgentSoftware::Codex, "codex-cli 0.167.1"),
    (AgentSoftware::Gemini, "0.68.0"),
    (AgentSoftware::Grok, "1.0.77"),
    (AgentSoftware::Muse, "1.4.15"),
    (AgentSoftware::Opencode, "1.19.5"),
    (AgentSoftware::Qwen, "0.23.4"),
    (AgentSoftware::Copilot, "1.0.105"),
    (AgentSoftware::CursorCli, "2026.11.10-731fb78"),
    (AgentSoftware::Goose, "1.61.1"),
];

struct Planned {
    root: tempfile::TempDir,
    plan: AgentConfigPlan,
}

fn plan_for(
    resolution: &AgentConfigResolution,
    agent: AgentSoftware,
    version: Option<&str>,
) -> Planned {
    let root = tempfile::tempdir().expect("tempdir");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    // A git repository, so the workspace offers a rule-3 location (Cursor
    // CLI's project hooks file).
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workspace)
        .status()
        .expect("git init");
    assert!(init.success(), "git init");
    let context = DeliveryContext {
        session_dir: root.path().join("sessions").join("5e55a1d2-0000-4000-8000-000000000001"),
        home: AgentHome::Managed(home),
        workspace,
        first_turn: true,
    };
    let inputs = AgentConfigInputs {
        resolution,
        extensions: Vec::new(),
        consent: &NoConsent,
        hook_runtime: runtime(),
    };
    let plan = plan(
        &inputs,
        &TargetAgent::new(agent, version.map(str::to_string)),
        &context,
    );
    Planned { root, plan }
}

/// The registration as text, with the run's temporary root and every
/// SHA-256 (the snapshot digest is stable, but Codex's trust hashes cover
/// the command line, which names the root) replaced by placeholders.
fn normalized(text: &str, root: &Path) -> String {
    let text = text.replace(&root.to_string_lossy().into_owned(), "<ROOT>");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("sha256:") {
        out.push_str(&rest[..at]);
        out.push_str("sha256:<HASH>");
        let tail = &rest[at + "sha256:".len()..];
        let hex_len = tail.chars().take_while(char::is_ascii_hexdigit).count();
        rest = &tail[hex_len..];
    }
    out.push_str(rest);
    out
}

/// Whether `path` is a file the hooks emitter registers: the session-named
/// registration (`agent-harbor-hooks-<id8>`) or Cursor CLI's project hooks
/// file. Other concepts deliver files in the same plan (SAC-M3's
/// `instructions.agents-md` writes Gemini CLI's workspace
/// `.gemini/settings.json`), which their own tests check.
fn is_hook_registration_file(path: &Path) -> bool {
    path.to_string_lossy().contains("agent-harbor-hooks-") || path.ends_with(".cursor/hooks.json")
}

/// The native registration a plan produced, as the agent receives it.
fn rendered_registration(planned: &Planned) -> String {
    let delivery = &planned.plan.delivery;
    if let Some(hooks) = &delivery.launch_hooks {
        return match hooks.registration {
            HookRegistration::ClaudeSettingsFlag => {
                let mut settings = serde_json::json!({});
                ah_agents::agent_config::hooks::registration::merge_claude_settings(
                    &mut settings,
                    hooks,
                );
                format!("{}\n", serde_json::to_string_pretty(&settings).unwrap())
            }
            HookRegistration::CodexConfigFlag => {
                format!(
                    "{}\n",
                    codex_launch_overrides(None, &hooks.codex_entries()).join("\n")
                )
            }
            HookRegistration::MuseConfigFlag => {
                format!("{}\n", muse_hook_overrides(&[], Some(hooks)).join("\n"))
            }
            other => panic!("not a launch form: {other:?}"),
        };
    }
    let mut files: Vec<_> = delivery
        .files
        .iter()
        .filter(|file| is_hook_registration_file(&file.path))
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut out = String::new();
    for file in files {
        out.push_str(&format!("=== {}\n", file.path.display()));
        out.push_str(&String::from_utf8_lossy(&file.contents));
    }
    out
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/hooks")
}

fn check_golden(name: &str, actual: &str, log: &mut TestLog) {
    let path = golden_dir().join(name);
    log.record(name, actual);
    if std::env::var_os("AH_UPDATE_GOLDEN").is_some() {
        fs::create_dir_all(golden_dir()).expect("create the golden directory");
        fs::write(&path, actual).expect("write the golden file");
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("golden file {}: {error}", path.display()));
    assert_eq!(
        actual,
        expected,
        "the registration differs from {}",
        path.display()
    );
}

fn line<'a>(planned: &'a Planned, id: &str) -> &'a ah_agents::agent_config::report::ReportLine {
    planned
        .plan
        .report
        .lines
        .iter()
        .find(|line| line.kind == "hook" && line.name == id)
        .unwrap_or_else(|| panic!("a report line for hook {id}: {:#?}", planned.plan.report))
}

/// One configured pair of hooks produces the expected native registration
/// for each agent the facet records as delivering (golden files), the
/// session snapshot they name, and the report the spec asks for: a clamped
/// timeout is `partial(timeout clamped to <n> s)`, an event the agent lacks
/// is refused with the facet's reason, an undelivering agent registers
/// nothing.
#[test]
fn sac_m5_hook_registration_golden_per_agent() {
    let mut log = TestLog::new("sac_m5_hook_registration_golden_per_agent");
    let resolution = resolve_user(GOLDEN_HOOKS);
    let golden_names = [
        (AgentSoftware::Claude, "claude.settings.json.golden"),
        (AgentSoftware::Codex, "codex.flags.toml.golden"),
        (AgentSoftware::Gemini, "gemini.extension.golden"),
        (AgentSoftware::Grok, "grok.hooks.json.golden"),
        (AgentSoftware::Muse, "muse.flags.golden"),
        (AgentSoftware::Opencode, "opencode.plugin.ts.golden"),
        (AgentSoftware::Qwen, "qwen.extension.golden"),
        (AgentSoftware::Copilot, "copilot.hooks.json.golden"),
        (AgentSoftware::CursorCli, "cursor.hooks.json.golden"),
        (AgentSoftware::Goose, "goose.plugin.golden"),
    ];
    for &(agent, version) in DELIVERING {
        let planned = plan_for(&resolution, agent, Some(version));
        log.record(&format!("{agent:?} report"), &planned.plan.report);
        let guard = line(&planned, "guard");
        assert!(guard.result.reached_agent(), "{agent:?}: {guard:?}");
        assert!(
            guard.detail.contains("`ask` answer is applied as `deny`"),
            "a blocking hook names the ask degradation: {guard:?}"
        );
        let bye = line(&planned, "bye");
        match agent {
            AgentSoftware::Codex => {
                assert_eq!(bye.result, ReportResult::Partial, "{bye:?}");
                assert!(bye.detail.contains("timeout clamped to 3 s"), "{bye:?}");
            }
            AgentSoftware::Opencode => {
                assert_eq!(bye.result, ReportResult::Unsupported, "{bye:?}");
                assert!(
                    bye.detail.starts_with("event `session-end`: unverified"),
                    "{bye:?}"
                );
            }
            _ => assert_eq!(bye.result, ReportResult::Delivered, "{agent:?}: {bye:?}"),
        }
        let snapshot = planned
            .plan
            .delivery
            .files
            .iter()
            .find(|file| file.path.ends_with("hooks/session.json"))
            .expect("the session snapshot is planned");
        assert!(
            snapshot.path.starts_with(planned.root.path().join("sessions")),
            "the snapshot is in the session's own directory"
        );
        let name = golden_names.iter().find(|(a, _)| *a == agent).unwrap().1;
        check_golden(
            name,
            &normalized(&rendered_registration(&planned), planned.root.path()),
            &mut log,
        );
        if agent == AgentSoftware::Claude {
            check_golden(
                "session.json.golden",
                &String::from_utf8_lossy(&snapshot.contents),
                &mut log,
            );
        }
        // Cursor CLI's form is the workspace's project file (rule 3); every
        // other file form is in the managed home (rule 2).
        let workspace = planned.root.path().join("workspace");
        for file in &planned.plan.delivery.files {
            if !is_hook_registration_file(&file.path) {
                continue;
            }
            assert_eq!(
                file.path.starts_with(&workspace),
                agent == AgentSoftware::CursorCli,
                "{agent:?}: {}",
                file.path.display()
            );
        }
        // File forms carry the session guard; launch forms do not need it.
        let guarded = planned.plan.delivery.env.iter().any(|(name, _)| name == SESSION_ENV);
        assert_eq!(
            guarded,
            planned.plan.delivery.launch_hooks.is_none(),
            "{agent:?}"
        );
        // Delivery writes into the managed home and the session directory,
        // and teardown removes exactly that.
        let mut delivered = planned.plan.deliver().expect("deliver");
        for file in &planned.plan.delivery.files {
            assert!(file.path.is_file(), "{agent:?}: {}", file.path.display());
        }
        delivered.teardown();
        for file in &planned.plan.delivery.files {
            assert!(
                !file.path.exists(),
                "{agent:?}: {} left behind",
                file.path.display()
            );
        }
    }

    // Amp's plugin is rendered from its record but not delivered (its deny is
    // not measured).
    let entries = vec![ShimEntry {
        hook_id: "guard".into(),
        event: HookEvent::PreToolUse,
        native_event: "tool.call",
        argv: shim_argv(
            AH_PROGRAM,
            "<ROOT>/sessions/s/hooks/session.json",
            "sha256:<HASH>",
            "guard",
        ),
        timeout_secs: 60,
    }];
    check_golden(
        "amp.plugin.ts.golden",
        &String::from_utf8_lossy(&amp_plugin(&entries)),
        &mut log,
    );

    // Antigravity CLI's plugin and ZCode's configuration hooks are rendered
    // from their records but not delivered (no hook ran under `agy -p`;
    // ZCode has no session-private location).
    let session_start = ShimEntry {
        hook_id: "hello".into(),
        event: HookEvent::SessionStart,
        native_event: "SessionStart",
        argv: shim_argv(
            AH_PROGRAM,
            "<ROOT>/sessions/s/hooks/session.json",
            "sha256:<HASH>",
            "hello",
        ),
        timeout_secs: 10,
    };
    let mut rendered = String::new();
    for (path, bytes) in antigravity_plugin_files(
        "agent-harbor-hooks-5e55a1d2",
        &[
            ShimEntry {
                native_event: "PreToolUse",
                ..entries[0].clone()
            },
            session_start.clone(),
        ],
    ) {
        rendered.push_str(&format!("=== {path}\n{}", String::from_utf8_lossy(&bytes)));
    }
    check_golden("antigravity.plugin.golden", &rendered, &mut log);
    check_golden(
        "zcode.config.json.golden",
        &String::from_utf8_lossy(&zcode_hooks_config(&[
            ShimEntry {
                native_event: "PreToolUse",
                ..entries[0].clone()
            },
            session_start,
        ])),
        &mut log,
    );

    // Agents whose facet does not deliver register nothing and say why.
    for (agent, version, reason) in [
        (AgentSoftware::Amp, Some("0.0.1794369644"), "unverified: "),
        (AgentSoftware::MinimaxCode, Some("0.7.6"), "unverified: "),
        (AgentSoftware::AntiGravity, Some("1.5.5"), "unverified: "),
        (AgentSoftware::Zcode, None, "no-session-private-location"),
    ] {
        let planned = plan_for(&resolution, agent, version);
        assert!(
            planned.plan.delivery.is_empty(),
            "{agent:?} delivers nothing"
        );
        assert!(planned.plan.delivery.launch_hooks.is_none(), "{agent:?}");
        let guard = line(&planned, "guard");
        assert_eq!(
            guard.result,
            ReportResult::Unsupported,
            "{agent:?}: {guard:?}"
        );
        assert!(guard.detail.starts_with(reason), "{agent:?}: {guard:?}");
    }
}

/// A host-home launch has no session-private place for a file form, so the
/// hooks are refused (never written into the user's home), while a launch
/// form still registers for the process alone.
#[test]
fn sac_m5_host_home_never_receives_a_hook_file() {
    let resolution = resolve_user(GOLDEN_HOOKS);
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(&home).unwrap();
    for (agent, version, delivers) in [
        (AgentSoftware::Grok, "1.0.77", false),
        (AgentSoftware::Claude, "2.1.322", true),
    ] {
        let inputs = AgentConfigInputs {
            resolution: &resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: runtime(),
        };
        let launch = plan(
            &inputs,
            &TargetAgent::new(agent, Some(version.into())),
            &DeliveryContext {
                session_dir: root.path().join("sessions").join("s"),
                home: AgentHome::Host(home.clone()),
                workspace: root.path().to_path_buf(),
                first_turn: true,
            },
        );
        let guard = launch.report.lines.iter().find(|l| l.name == "guard").unwrap();
        assert_eq!(
            guard.result.reached_agent(),
            delivers,
            "{agent:?}: {guard:?}"
        );
        if !delivers {
            assert!(
                guard.detail.contains("no-session-private-location"),
                "{guard:?}"
            );
            assert!(launch.delivery.is_empty(), "{agent:?}");
        }
        assert!(
            launch.delivery.files.iter().all(|file| !file.path.starts_with(&home)),
            "{agent:?}: nothing is planned in the host home"
        );
    }
}

/// The hook config of a launch, from the real adapters: Claude Code's
/// `--settings` document (host home, where Agent Harbor's own hooks are in
/// the same document), Codex's `hooks={…}` override and Muse's
/// `-c hooks.PostToolUse=…`.
fn arg_after<'a>(args: &'a [String], flag: &str, prefix: &str) -> Option<&'a String> {
    args.windows(2)
        .find(|w| w[0] == flag && w[1].starts_with(prefix))
        .map(|w| &w[1])
}

fn args_of(cmd: &tokio::process::Command) -> Vec<String> {
    cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect()
}

fn registration(form: HookRegistration, entries: Vec<ShimEntry>) -> LaunchHookRegistration {
    LaunchHookRegistration {
        registration: form,
        entries,
    }
}

fn shim_entry(id: &str, event: HookEvent, native: &'static str) -> ShimEntry {
    ShimEntry {
        hook_id: id.into(),
        event,
        native_event: native,
        argv: shim_argv(AH_PROGRAM, "/s/hooks/session.json", "sha256:ab", id),
        timeout_secs: 30,
    }
}

/// Agent Harbor's own hooks come first in the native configuration they
/// share with the user's hooks, as separate entries the user's cannot
/// change: the entries of a launch without user hooks are exactly the
/// leading entries of the launch with them, and every user entry follows.
/// An agent runs every matching entry whatever another entry decides
/// (Claude Code runs them in parallel; Codex and Muse run each handler of
/// an event), so Agent Harbor's recording hooks fire regardless of a user
/// hook's deny.
#[tokio::test]
async fn sac_m5_ah_hooks_still_run_first() {
    use ah_agents::AgentExecutor as _;
    use ah_agents::AgentLaunchConfig;

    let mut log = TestLog::new("sac_m5_ah_hooks_still_run_first");
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let user_pre = shim_entry("guard", HookEvent::PreToolUse, "PreToolUse");
    let user_post = shim_entry("audit", HookEvent::PostToolUse, "PostToolUse");
    let user_shim = |text: &str| text.contains(" agent-hook run ");

    // --- Claude Code, host home: one `--settings` document holds both.
    // SAFETY of the environment change: nextest runs each test in its own
    // process.
    unsafe {
        std::env::set_var("HOME", root.path());
        std::env::set_var("AH_DISABLE_KEYCHAIN_FALLBACK", "1");
        std::env::set_var("ANTHROPIC_API_KEY", "test-key");
        std::env::remove_var("AH_RECORDER_IPC_SOCKET");
        std::env::remove_var("CLAUDE_CONFIG_DIR");
    }
    let claude_config = |hooks: Option<LaunchHookRegistration>| {
        let mut config = AgentLaunchConfig::new(root.path())
            .working_dir(&work)
            .prompt("test")
            .copy_credentials(false)
            .snapshot_cmd("ah agent fs snapshot 2>/dev/null")
            .activity_cmd("ah agent fs snapshot 2>/dev/null");
        config.agent_config_hooks = hooks;
        config
    };
    let claude = ah_agents::claude::ClaudeAgent::with_binary_path("true");
    let settings_of = |args: &[String]| -> serde_json::Value {
        serde_json::from_str(arg_after(args, "--settings", "{").expect("--settings")).unwrap()
    };
    let without = settings_of(&args_of(
        &claude.prepare_launch(claude_config(None)).await.unwrap(),
    ));
    let with = settings_of(&args_of(
        &claude
            .prepare_launch(claude_config(Some(registration(
                HookRegistration::ClaudeSettingsFlag,
                vec![user_pre.clone(), user_post.clone()],
            ))))
            .await
            .unwrap(),
    ));
    log.record("claude without", &without);
    log.record("claude with", &with);
    for event in ["PreToolUse", "PostToolUse"] {
        let own = without["hooks"][event].as_array().expect("Agent Harbor's own hook").clone();
        let all = with["hooks"][event].as_array().unwrap();
        assert!(
            !own.is_empty(),
            "{event}: Agent Harbor installs its own hook"
        );
        assert_eq!(
            &all[..own.len()],
            &own[..],
            "{event}: Agent Harbor's own groups first, unchanged"
        );
        assert!(
            all[own.len()..]
                .iter()
                .all(|group| user_shim(group["hooks"][0]["command"].as_str().unwrap())),
            "{event}: then the user's: {all:#?}"
        );
        assert_eq!(all.len(), own.len() + 1, "{event}");
    }

    // --- Codex CLI: one `hooks={…}` override, Agent Harbor's observer first.
    unsafe {
        std::env::set_var("AH_CODEX_BINARY", "true");
        std::env::remove_var("CODEX_HOME");
    }
    let log_path = work.join("compaction.log");
    let codex_config = |hooks: Option<LaunchHookRegistration>| {
        let mut config = AgentLaunchConfig::new(root.path().join("codex-home"))
            .working_dir(&work)
            .api_key("test-key")
            .copy_credentials(false)
            .interactive(false)
            .prompt("test")
            .compaction(ah_agents::agent_compaction::CompactionLaunch::new(
                &log_path,
            ));
        config.agent_config_hooks = hooks;
        config
    };
    let codex = ah_agents::codex::CodexAgent::new();
    let hooks_of = |args: &[String]| -> toml::Value {
        let text = arg_after(args, "-c", "hooks=").expect("the hooks override").clone();
        toml::from_str(&text).expect("TOML")
    };
    let codex_without = hooks_of(&args_of(
        &codex.prepare_launch(codex_config(None)).await.unwrap(),
    ));
    let codex_with = hooks_of(&args_of(
        &codex
            .prepare_launch(codex_config(Some(registration(
                HookRegistration::CodexConfigFlag,
                vec![shim_entry(
                    "compact-audit",
                    HookEvent::PreCompact,
                    "PreCompact",
                )],
            ))))
            .await
            .unwrap(),
    ));
    log.record("codex without", &codex_without);
    log.record("codex with", &codex_with);
    let own = codex_without["hooks"]["PreCompact"].as_array().unwrap().clone();
    let all = codex_with["hooks"]["PreCompact"].as_array().unwrap();
    assert_eq!(
        &all[..own.len()],
        &own[..],
        "Codex: Agent Harbor's observer first, unchanged"
    );
    assert_eq!(all.len(), own.len() + 1);
    assert!(user_shim(
        all[own.len()]["hooks"][0]["command"].as_str().unwrap()
    ));
    // Each handler is trusted by its own key; Agent Harbor's keys and hashes
    // are those of the launch without user hooks.
    let state_without = codex_without["hooks"]["state"].as_table().unwrap();
    let state_with = codex_with["hooks"]["state"].as_table().unwrap();
    for (key, value) in state_without {
        assert_eq!(
            state_with.get(key),
            Some(value),
            "Codex trust of {key} unchanged"
        );
    }
    assert_eq!(state_with.len(), state_without.len() + 1, "{state_with:#?}");

    // --- Muse Code, host home: one `-c hooks.PostToolUse=` per event.
    let muse_config = |hooks: Option<LaunchHookRegistration>| {
        let mut config = AgentLaunchConfig::new(root.path())
            .working_dir(&work)
            .prompt("test")
            .interactive(false)
            .snapshot_cmd("ah agent fs snapshot 2>/dev/null");
        config.agent_config_hooks = hooks;
        config
    };
    let muse = ah_agents::muse::MuseAgent::with_binary("true");
    let post_of = |args: &[String]| -> Vec<String> {
        args.windows(2)
            .filter(|w| w[0] == "-c" && w[1].starts_with("hooks.PostToolUse="))
            .map(|w| w[1].clone())
            .collect()
    };
    let muse_without = post_of(&args_of(
        &muse.prepare_launch(muse_config(None)).await.unwrap(),
    ));
    let muse_with = post_of(&args_of(
        &muse
            .prepare_launch(muse_config(Some(registration(
                HookRegistration::MuseConfigFlag,
                vec![user_post.clone()],
            ))))
            .await
            .unwrap(),
    ));
    log.record("muse without", &muse_without);
    log.record("muse with", &muse_with);
    assert_eq!(
        muse_without.len(),
        1,
        "Agent Harbor's own snapshot hook: {muse_without:?}"
    );
    assert_eq!(muse_with.len(), 1, "one setting per event: {muse_with:?}");
    let parse = |setting: &str| -> Vec<serde_json::Value> {
        serde_json::from_str(setting.split_once('=').unwrap().1).unwrap()
    };
    let own = parse(&muse_without[0]);
    let all = parse(&muse_with[0]);
    assert_eq!(
        &all[..own.len()],
        &own[..],
        "Muse: Agent Harbor's own group first, unchanged"
    );
    assert_eq!(all.len(), own.len() + 1);
    assert!(user_shim(
        all[own.len()]["hooks"][0]["command"].as_str().unwrap()
    ));

    // The facet agrees that these three are launch forms.
    for (agent, version, form) in [
        (
            AgentSoftware::Claude,
            "2.1.322",
            HookRegistration::ClaudeSettingsFlag,
        ),
        (
            AgentSoftware::Codex,
            "0.167.1",
            HookRegistration::CodexConfigFlag,
        ),
        (
            AgentSoftware::Muse,
            "1.4.15",
            HookRegistration::MuseConfigFlag,
        ),
    ] {
        let facet = config_facet(agent, Some(version), HOOKS);
        assert!(
            matches!(
                facet.native_form,
                Some(ah_scenario_format::agent_question::config_facet::NativeForm::Hooks { registration, .. })
                    if registration == form
            ),
            "{agent:?}: {facet:?}"
        );
    }
}
