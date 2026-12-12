// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M6 Verification tests: permission rules and the approval mode
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Permissions.md`).
//!
//! Mocks, and why: each agent's executable is a fake (a shell script that
//! prints a fixed version), named through the launchers' own override
//! variables (`AH_<AGENT>_BINARY`). The launch argv test compares what each
//! launcher's real `prepare_launch` builds, and nothing is spawned except a
//! version probe; with the installed agents the argv would follow whichever
//! release the host has (a launcher chooses flags by version) and a probe
//! of ZCode may open its desktop application. Everything else is real: the
//! configuration is resolved by the real resolver, support and forms come
//! from the real configuration facet, and the translator renders the real
//! native rules. That the installed agents honour them is the SAC-M6
//! measurement (the plan's Implementation Details).
//!
//! Golden files live in `tests/golden/agent_config/permissions/`; run with
//! `AH_UPDATE_GOLDEN=1` to rewrite them after an intended change, and review
//! the diff. The launch argv goldens (`launch-argv/<agent>.golden`) were
//! captured from the launchers as they were before SAC-M6 changed any launch
//! code (`AH_SAC_M6_RECAPTURE_LAUNCH_ARGV=1`, not `AH_UPDATE_GOLDEN`), and
//! must not be recaptured to make a launch change pass: they are the
//! regression guard of "an absent `approval-mode` keeps today's launch flags
//! exactly".
//!
//! SAC-M11 removed two launch-mode defaults by the operator's ruling of
//! 2026-12-06 (a launch mode never sets a value): Grok's headless
//! `--max-turns 2` and Muse's `exec` `--no-foreign-personal-context`. Those
//! two lines were deleted from `grok.golden` and `muse.golden` by hand;
//! nothing else in the captured argv changed.
//!
//! The launch-environment clear (`Security: agent launch env clear`) replaced
//! Codex's `-c shell_environment_policy.inherit=all` with the base-allowlist
//! policy (`ah_agents::launch_env::codex_tool_env_policy_args`) in both modes.
//! `codex.golden` was edited by hand to match: the two `inherit=all` lines
//! became the policy's four (`include_only` and the `exclude` of Codex's own
//! ChatGPT bearer token, each after its `-c`), and the interactive launch
//! gained the same four; nothing else in the captured argv changed.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::permissions::launcher_approval;
use ah_agents::agent_config::permissions::{KIND, WEAKENING};
use ah_agents::agent_config::report::ReportResult;
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use ah_config_types::agent_config::{AgentConfigResolution, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;

/// A per-test log under `.result/sac-m6-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m6-tests");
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
                "SAC-M6 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/permissions")
}

fn check_golden(name: &str, actual: &str, log: &mut TestLog) {
    let path = golden_dir().join(name);
    if std::env::var_os("AH_UPDATE_GOLDEN").is_some() {
        fs::create_dir_all(path.parent().expect("a golden file has a directory"))
            .expect("create the golden directory");
        fs::write(&path, actual).expect("write the golden file");
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("golden file {}: {error}", path.display()));
    log.record(name, actual);
    assert_eq!(
        actual,
        expected,
        "the output differs from {}",
        path.display()
    );
}

// ---------------------------------------------------------------------------
// sac_m6_unattended_launch_unchanged_without_config
// ---------------------------------------------------------------------------

/// The variable that rewrites the launch argv goldens. `AH_UPDATE_GOLDEN`
/// does not: they are the regression guard of today's launches.
const RECAPTURE_LAUNCH_ARGV: &str = "AH_SAC_M6_RECAPTURE_LAUNCH_ARGV";

/// Every agent launched from a local executable: its `--agent` spelling, the
/// launcher's override variable, the fake's file name and the version it
/// prints (the installed version on the measuring host, so a launcher that
/// chooses flags by version takes today's branch).
const LAUNCHED: &[(AgentSoftware, &str, &str, &str)] = &[
    (
        AgentSoftware::Claude,
        "AH_CLAUDE_BINARY",
        "claude",
        "2.1.322 (Claude Code)",
    ),
    (
        AgentSoftware::Codex,
        "AH_CODEX_BINARY",
        "codex",
        "codex-cli 0.167.1",
    ),
    (
        AgentSoftware::Gemini,
        "AH_GEMINI_BINARY",
        "gemini",
        "0.68.0",
    ),
    (AgentSoftware::Qwen, "AH_QWEN_BINARY", "qwen", "0.21.4"),
    (
        AgentSoftware::Copilot,
        "AH_COPILOT_BINARY",
        "copilot",
        "1.0.105",
    ),
    (
        AgentSoftware::CursorCli,
        "AH_CURSOR_BINARY",
        "cursor-agent",
        "2026.11.10-731fb78",
    ),
    (
        AgentSoftware::Opencode,
        "AH_OPENCODE_BINARY",
        "opencode",
        "1.19.5",
    ),
    (
        AgentSoftware::Goose,
        "AH_GOOSE_BINARY",
        "goose",
        "goose 1.61.1",
    ),
    (
        AgentSoftware::Grok,
        "AH_GROK_BINARY",
        "grok",
        "grok 1.0.77 (50ca579fa996)",
    ),
    (AgentSoftware::Amp, "AH_AMP_BINARY", "amp", "0.0.1794369644"),
    (AgentSoftware::Muse, "AH_MUSE_BINARY", "muse", "muse 1.4.15"),
    (AgentSoftware::Zcode, "AH_ZCODE_BINARY", "zcode", "0.18.0"),
    (
        AgentSoftware::MinimaxCode,
        "AH_MCODE_BINARY",
        "mcode",
        "0.7.6",
    ),
    (
        AgentSoftware::AntiGravity,
        "AH_ANTIGRAVITY_BINARY",
        "agy",
        "1.5.5",
    ),
];

/// Variables of the test process that would change what a launcher builds
/// (credentials, endpoints and config-directory overrides read from the
/// environment). The test removes them so the argv is the launcher's alone.
const AMBIENT: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_API_KEY_FILE",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CONFIG_DIR",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CODEX_HOME",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "GEMINI_CLI_HOME",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_CONTENT",
    "GROK_HOME",
    "XAI_API_KEY",
    "CURSOR_API_KEY",
    "AMP_API_KEY",
    "META_API_KEY",
    "MINIMAX_API_KEY",
    "GOOSE_MODE",
    "COPILOT_ALLOW_ALL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "AH_CURSOR_TYPED_PROMPT",
];

/// The launch-environment variables that carry an approval posture
/// (`GOOSE_MODE`, Copilot's allow-all) or the rules (OpenCode's inline
/// configuration): recorded beside the argv.
const POSTURE_ENV: &[&str] = &["GOOSE_MODE", "COPILOT_ALLOW_ALL", "OPENCODE_CONFIG_CONTENT"];

/// Write a fake executable that prints `version` and exits 0.
fn fake_agent(dir: &Path, name: &str, version: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\necho '{version}'\nexit 0\n")).expect("write the fake");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it executable");
    path
}

/// The two launches `ah <agent>` makes with no `[agent-config]`: the
/// interactive TUI and a non-interactive prompt, both with the launcher's
/// default `unrestricted` posture (`ah agent start` sets it for every
/// launch).
fn launch_configs(home: &Path, workspace: &Path) -> Vec<(&'static str, AgentLaunchConfig)> {
    let base = || {
        AgentLaunchConfig::new(home)
            .working_dir(workspace)
            .copy_credentials(false)
            .unrestricted(true)
            .api_server("http://127.0.0.1:9/v1")
            .api_key("sk-sac-m6-test")
    };
    vec![
        ("interactive", base().interactive(true)),
        ("prompt", base().interactive(false).prompt("say ok")),
    ]
}

/// The command as text: the program and each argument on its own line, the
/// test's own directories replaced by `<home>`, `<workspace>` and `<bin>`,
/// then the posture variables the command sets.
fn render_command(command: &tokio::process::Command, roots: &[(&Path, &str)]) -> String {
    let scrub = |text: &str| {
        let text = roots.iter().fold(text.to_string(), |text, (root, label)| {
            text.replace(&root.display().to_string(), label)
        });
        scrub_uuids(&text)
    };
    let std = command.as_std();
    let mut out = format!("program {}\n", scrub(&std.get_program().to_string_lossy()));
    for arg in std.get_args() {
        out.push_str(&format!("arg {}\n", scrub(&arg.to_string_lossy())));
    }
    let mut envs: Vec<(String, Option<String>)> = std
        .get_envs()
        .filter_map(|(key, value)| {
            let key = key.to_string_lossy().into_owned();
            POSTURE_ENV
                .contains(&key.as_str())
                .then(|| (key, value.map(|value| scrub(&value.to_string_lossy()))))
        })
        .collect();
    envs.sort();
    for (key, value) in envs {
        match value {
            Some(value) => out.push_str(&format!("env {key}={value}\n")),
            None => out.push_str(&format!("env-removed {key}\n")),
        }
    }
    out
}

/// `text` with every UUID (a launch's prompt file name, a session id)
/// replaced by `<uuid>`.
fn scrub_uuids(text: &str) -> String {
    let bytes = text.as_bytes();
    let shape = [8, 4, 4, 4, 12];
    let is_uuid_at = |start: usize| {
        let mut at = start;
        for (index, len) in shape.iter().enumerate() {
            if index > 0 {
                if bytes.get(at) != Some(&b'-') {
                    return false;
                }
                at += 1;
            }
            for _ in 0..*len {
                match bytes.get(at) {
                    Some(byte) if byte.is_ascii_hexdigit() => at += 1,
                    _ => return false,
                }
            }
        }
        true
    };
    let mut out = String::new();
    let mut index = 0;
    while index < text.len() {
        if text.is_char_boundary(index) && is_uuid_at(index) {
            out.push_str("<uuid>");
            index += 36;
        } else {
            let c = text[index..].chars().next().expect("a character");
            out.push(c);
            index += c.len_utf8();
        }
    }
    out
}

/// Each agent's launch with no `agent-config.permissions` (and no
/// `[agent-config]` at all) is byte-for-byte the launch Agent Harbor made
/// before SAC-M6: the argv of the interactive and the prompt launch, and the
/// variables that carry an approval posture.
#[tokio::test(flavor = "multi_thread")]
async fn sac_m6_unattended_launch_unchanged_without_config() {
    let mut log = TestLog::new("sac_m6_unattended_launch_unchanged_without_config");
    // In the build's own temporary directory, not under the shared `/tmp`:
    // the ZCode TUI refuses a `.env` search path another user can write.
    let root = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    // SAFETY (process environment): this test binary runs this test alone in
    // its process under nextest, and sets the variables before any launcher
    // reads them.
    for name in AMBIENT {
        unsafe { std::env::remove_var(name) };
    }
    let fake_home = root.path().join("caller-home");
    fs::create_dir_all(&fake_home).unwrap();
    unsafe { std::env::set_var("HOME", &fake_home) };
    for (_, variable, file, version) in LAUNCHED {
        let path = fake_agent(&bin, file, version);
        unsafe { std::env::set_var(variable, &path) };
    }

    let mut failures = Vec::new();
    for (agent, _, _, _) in LAUNCHED {
        let name = agent.cli_arg();
        let mut rendered = String::new();
        for (label, _) in launch_configs(Path::new("/"), Path::new("/")) {
            let home = root.path().join(format!("{name}-{label}-home"));
            let workspace = root.path().join(format!("{name}-{label}-workspace"));
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&workspace).unwrap();
            let mut config = launch_configs(&home, &workspace)
                .into_iter()
                .find(|(l, _)| *l == label)
                .map(|(_, config)| config)
                .expect("the launch exists");
            // The translator with no `[agent-config]` at all plans nothing
            // for the adapter: no arguments and no permission values.
            let empty = resolve_user("");
            let facts = LaunchFacts {
                launcher_approval: Some(launcher_approval(*agent, &config)),
                ..LaunchFacts::default()
            };
            let planned = Launch::new().plan_with(&empty, &TargetAgent::new(*agent, None), &facts);
            assert!(
                !planned.delivery.affects_launch(),
                "{name}: {:?}",
                planned.delivery
            );
            config.agent_config_args.extend(planned.launch_args().iter().cloned());
            config.agent_config_permissions = planned.permissions().cloned();
            let executor: Box<dyn AgentExecutor> =
                ah_agents::agent_by_name(name).expect("the launcher exists");
            let roots: [(&Path, &str); 4] = [
                (&home, "<home>"),
                (&workspace, "<workspace>"),
                (&bin, "<bin>"),
                (root.path(), "<root>"),
            ];
            rendered.push_str(&format!("== {label}\n"));
            match executor.prepare_launch(config).await {
                Ok(command) => rendered.push_str(&render_command(&command, &roots)),
                Err(error) => rendered.push_str(&format!("error {error}\n")),
            }
        }
        log.record(name, &rendered);
        let golden = format!("launch-argv/{name}.golden");
        // Rewritten only on purpose, never with the other goldens: these are
        // today's launches, captured before SAC-M6 changed any launch code.
        if std::env::var_os(RECAPTURE_LAUNCH_ARGV).is_some() {
            let path = golden_dir().join(&golden);
            fs::create_dir_all(path.parent().expect("a directory")).expect("create it");
            fs::write(&path, &rendered).expect("write the golden file");
            continue;
        }
        let expected = fs::read_to_string(golden_dir().join(&golden))
            .unwrap_or_else(|error| panic!("golden file {golden}: {error}"));
        if expected != rendered {
            failures.push(format!(
                "{name}:\n--- golden\n{expected}\n--- now\n{rendered}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "launches without agent-config.permissions changed:\n{}",
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------
// sac_m6_deny_rule_translated_per_agent
// ---------------------------------------------------------------------------

/// Resolve `[agent-config]` from one user-layer document.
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
        &ah_config_types::agent_config::NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// A git workspace (Codex's rules file is a rule-3 delivery), a managed home
/// and a session directory, all temporary.
struct Launch {
    root: tempfile::TempDir,
}

impl Launch {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(root.path().join("home")).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workspace)
            .status()
            .expect("run git init");
        assert!(status.success(), "git init");
        Self { root }
    }

    fn context(&self) -> DeliveryContext {
        DeliveryContext {
            session_dir: self.root.path().join("session"),
            home: AgentHome::Managed(self.root.path().join("home")),
            workspace: self.root.path().join("workspace"),
            first_turn: true,
        }
    }

    fn plan(&self, resolution: &AgentConfigResolution, target: &TargetAgent) -> AgentConfigPlan {
        self.plan_with(resolution, target, &LaunchFacts::default())
    }

    /// [`Self::plan`] with what the launch knows (its approval posture, an
    /// ACP stdio launch).
    fn plan_with(
        &self,
        resolution: &AgentConfigResolution,
        target: &TargetAgent,
        facts: &LaunchFacts,
    ) -> AgentConfigPlan {
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &ah_config_types::agent_config::NoConsent,
            hook_runtime: Default::default(),
        };
        plan_for_launch(&inputs, target, &self.context(), facts)
    }

    /// The plan as text: the permission lines, the launch arguments, the
    /// files (relative to the launch's root) and what the adapter merges.
    fn render(&self, plan: &AgentConfigPlan) -> String {
        let root = self.root.path().display().to_string();
        let mut out = String::new();
        for line in plan.report.lines.iter().filter(|line| line.kind == KIND) {
            out.push_str(&format!(
                "line {} | {} | {} | required={}\n",
                line.name,
                line.result.id(),
                line.detail,
                line.required
            ));
        }
        for arg in plan.launch_args() {
            out.push_str(&format!("arg {}\n", arg.replace(&root, "<root>")));
        }
        for file in &plan.delivery.files {
            out.push_str(&format!(
                "file {}\n{}",
                file.path.display().to_string().replace(&root, "<root>"),
                String::from_utf8_lossy(&file.contents)
            ));
        }
        if let Some(permissions) = plan.permissions() {
            for (member, text) in &permissions.settings {
                out.push_str(&format!("setting {member} {text}\n"));
            }
            out.push_str(&format!(
                "replaces-unattended-flag {}\n",
                permissions.replaces_unattended_flag
            ));
        }
        out
    }
}

/// Every launcher agent and the version its records were measured or seeded
/// at.
fn launcher_agents() -> Vec<(AgentSoftware, Option<&'static str>)> {
    ah_scenario_format::agent_question::config_facet_records::SEEDED_VERSIONS.to_vec()
}

/// `deny = ["shell(git push*)"]` appears in each agent's native rule form, or
/// as a weakening in the report: Claude Code's `--settings` `deny` list,
/// Gemini CLI's policy file (named with `--policy`), OpenCode's `permission`
/// object, Grok Build's `--deny`, a Codex prefix rule that misses `git pushx`
/// (a weakening), and a weakening for every agent whose rules are not
/// established. Under `strict` a weakening fails the launch and is not
/// delivered.
#[test]
fn sac_m6_deny_rule_translated_per_agent() {
    let mut log = TestLog::new("sac_m6_deny_rule_translated_per_agent");
    const DENY: &str = "shell(git push*)";
    let resolution = resolve_user("[agent-config.permissions]\ndeny = [\"shell(git push*)\"]\n");
    let strict =
        resolve_user("[agent-config.permissions]\ndeny = [\"shell(git push*)\"]\nstrict = true\n");

    let mut golden = String::new();
    for (agent, version) in launcher_agents() {
        let launch = Launch::new();
        let target = TargetAgent::new(agent, version.map(str::to_string));
        let planned = launch.plan(&resolution, &target);
        log.record(agent.cli_arg(), &planned.report);
        let line = planned
            .report
            .lines
            .iter()
            .find(|line| line.name == format!("deny {DENY}"))
            .unwrap_or_else(|| panic!("{}: the deny rule has no line", agent.cli_arg()));
        assert_eq!(line.key, "agent-config.permissions.deny");
        let rendered = launch.render(&planned);
        golden.push_str(&format!(
            "== {} {}\n{rendered}",
            agent.cli_arg(),
            version.unwrap_or("-")
        ));

        // Where the rule reaches the agent, its native form is in the plan;
        // where it does not, the line says it is a weakening.
        let native = match agent {
            AgentSoftware::Claude => Some(r#"setting permissions {"deny":["Bash(git push*)"]}"#),
            AgentSoftware::Gemini => Some("commandRegex = \"git push\""),
            AgentSoftware::Opencode => Some(r#"setting permission {"bash":{"git push*":"deny"}}"#),
            AgentSoftware::Grok => Some("arg --deny\narg Bash(git push*)"),
            AgentSoftware::Codex => {
                Some("prefix_rule(pattern=[\"git\", \"push\"], decision=\"forbidden\")")
            }
            _ => None,
        };
        match native {
            Some(form) => {
                assert!(line.result.reached_agent(), "{}: {line:?}", agent.cli_arg());
                // The launch applies a plan only when it affects the launch
                // (`DeliveryPlan::affects_launch`): Claude Code's `deny`
                // alone is neither a file nor an argument.
                assert!(
                    planned.delivery.affects_launch(),
                    "{}: a delivered rule changes the launch: {:?}",
                    agent.cli_arg(),
                    planned.delivery
                );
                assert!(
                    rendered.contains(form),
                    "{}: `{form}` is not in the plan:\n{rendered}",
                    agent.cli_arg()
                );
            }
            None => {
                assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
                assert!(line.detail.starts_with(WEAKENING), "{line:?}");
                assert!(
                    !planned.delivery.affects_launch(),
                    "{}: nothing is delivered",
                    agent.cli_arg()
                );
            }
        }
        // Codex's prefix rule misses `git pushx`: delivered as a weakening.
        if agent == AgentSoftware::Codex {
            assert_eq!(line.result, ReportResult::Partial, "{line:?}");
            assert!(line.detail.starts_with(WEAKENING), "{line:?}");
            assert!(line.detail.contains("git pushx"), "{line:?}");
        }
        assert!(
            planned.report.launch_failures().is_empty(),
            "not strict: {line:?}"
        );

        // Strict: a weakening fails the launch and is not delivered; an exact
        // rule is still delivered, marked required.
        let strict_plan = launch.plan(&strict, &target);
        let strict_line = strict_plan
            .report
            .lines
            .iter()
            .find(|line| line.name == format!("deny {DENY}"))
            .expect("the deny rule has a line");
        assert!(strict_line.required, "{strict_line:?}");
        if line.detail.starts_with(WEAKENING) {
            assert!(strict_line.fails_launch(), "{strict_line:?}");
            assert!(
                strict_plan.delivery.files.is_empty()
                    && strict_plan.permissions().is_none_or(|p| p.settings.is_empty()),
                "{}: a refused weakening is not delivered: {:?}",
                agent.cli_arg(),
                strict_plan.delivery
            );
        } else {
            assert!(!strict_line.fails_launch(), "{strict_line:?}");
        }
        golden.push_str(&format!(
            "strict: {} {}\n",
            strict_line.result.id(),
            if strict_line.fails_launch() {
                "fails the launch"
            } else {
                "launches"
            }
        ));
    }
    check_golden("deny-git-push.golden", &golden, &mut log);
}

/// The approval mode replaces the launcher's unattended flag only when it is
/// configured, and composes with the rules: Claude Code's `ask` becomes
/// `--permission-mode manual` in place of `--dangerously-skip-permissions`;
/// Gemini CLI's `auto` (no such mode) is unsupported and the launcher's
/// `yolo` stays; OpenCode's `ask` is the catch-all permission placed before
/// the rules; a Claude Code launch with a tool allow-list ignores the mode
/// and every `allow` rule.
#[test]
fn sac_m6_approval_mode_composes_with_the_unattended_flag() {
    let mut log = TestLog::new("sac_m6_approval_mode_composes_with_the_unattended_flag");
    let ask = resolve_user(
        "[agent-config.permissions]\napproval-mode = \"ask\"\nallow = [\"shell(git status)\"]\n\
         deny = [\"shell(git push*)\"]\n",
    );
    let auto = resolve_user("[agent-config.permissions]\napproval-mode = \"auto\"\n");
    let launch = Launch::new();

    let claude = launch.plan(
        &ask,
        &TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into())),
    );
    log.record("claude ask", &claude.report);
    assert_eq!(claude.launch_args(), ["--permission-mode", "manual"]);
    let permissions = claude.permissions().expect("permissions for the adapter");
    assert!(permissions.replaces_unattended_flag);
    assert_eq!(
        permissions.setting("permissions"),
        Some(r#"{"allow":["Bash(git status)"],"deny":["Bash(git push*)"]}"#)
    );
    let mode = claude
        .report
        .lines
        .iter()
        .find(|line| line.name == "approval-mode ask")
        .expect("the mode is reported");
    assert_eq!(mode.result, ReportResult::Delivered, "{mode:?}");
    assert!(
        mode.detail.contains("--dangerously-skip-permissions"),
        "{mode:?}"
    );

    let gemini = launch.plan(
        &auto,
        &TargetAgent::new(AgentSoftware::Gemini, Some("0.68.0".into())),
    );
    log.record("gemini auto", &gemini.report);
    // The mode's line by name: other emitters' lines (SAC-M3's default
    // `instructions.agents-md`) come first.
    let mode = permission_line(&gemini, "approval-mode auto");
    assert_eq!(mode.result, ReportResult::Unsupported, "{mode:?}");
    assert!(
        mode.detail.contains("`--approval-mode yolo` stays in effect"),
        "{mode:?}"
    );
    // Nothing replaces yolo (the plan may still carry SAC-M3's default
    // `agents-md` workspace settings, which do not touch the mode).
    assert!(
        !gemini.launch_args().iter().any(|arg| arg == "--approval-mode")
            && gemini.permissions().is_none_or(|p| !p.replaces_unattended_flag),
        "nothing replaces yolo: {:?}",
        gemini.delivery
    );

    let opencode = launch.plan(
        &ask,
        &TargetAgent::new(AgentSoftware::Opencode, Some("1.19.5".into())),
    );
    log.record("opencode ask", &opencode.report);
    let permissions = opencode.permissions().expect("permissions for the adapter");
    assert!(
        !permissions.replaces_unattended_flag,
        "OpenCode's launcher passes no flag"
    );
    assert_eq!(
        permissions.setting("permission"),
        Some(r#"{"*":"ask","bash":{"git status":"allow","git push*":"deny"}}"#)
    );

    // A tool allow-list launch: the list decides; deny still applies.
    let allow_list = LaunchFacts {
        launcher_approval: Some(launcher_approval(
            AgentSoftware::Claude,
            &AgentLaunchConfig::new("/tmp").allowed_tools(Some(vec!["Read".to_string()])),
        )),
        ..LaunchFacts::default()
    };
    let listed = launch.plan_with(
        &ask,
        &TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into())),
        &allow_list,
    );
    log.record("claude allow-list", &listed.report);
    for name in ["approval-mode ask", "allow shell(git status)"] {
        let line = listed.report.lines.iter().find(|line| line.name == name).expect(name);
        assert_eq!(line.result, ReportResult::Ignored, "{line:?}");
    }
    assert!(
        listed.launch_args().is_empty(),
        "no mode argument: {:?}",
        listed.launch_args()
    );
    assert_eq!(
        listed.permissions().and_then(|p| p.setting("permissions")),
        Some(r#"{"deny":["Bash(git push*)"]}"#)
    );
    assert!(!listed.permissions().expect("deny delivered").replaces_unattended_flag);
}

/// An `allow` rule is never delivered wider than requested: Codex's prefix
/// rule for `shell(git status)` would also allow `git status --short`, and
/// Claude Code's `Edit(<glob>)` path rule would also allow `Write`.
#[test]
fn sac_m6_allow_rule_never_wider() {
    let mut log = TestLog::new("sac_m6_allow_rule_never_wider");
    let resolution = resolve_user(
        "[agent-config.permissions]\nallow = [\"edit(src/**)\", \"read(src/**)\"]\n\
         deny = [\"write(**/.env)\"]\n",
    );
    let launch = Launch::new();
    let claude = launch.plan(
        &resolution,
        &TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into())),
    );
    log.record("claude", &claude.report);
    let find =
        |name: &str| claude.report.lines.iter().find(|line| line.name == name).expect(name).clone();
    let edit = find("allow edit(src/**)");
    assert_eq!(edit.result, ReportResult::Unsupported, "{edit:?}");
    assert!(edit.detail.contains("never wider"), "{edit:?}");
    assert_eq!(find("allow read(src/**)").result, ReportResult::Delivered);
    let write = find("deny write(**/.env)");
    assert_eq!(write.result, ReportResult::Partial, "{write:?}");
    assert!(
        !write.detail.starts_with(WEAKENING),
        "broader, not weaker: {write:?}"
    );
    assert_eq!(
        claude.permissions().and_then(|p| p.setting("permissions")),
        Some(r#"{"allow":["Read(src/**)"],"deny":["Edit(**/.env)"]}"#)
    );
}

/// OpenCode's approval mode is the catch-all `"*"` permission, which OpenCode
/// applies after each agent's own rules (the plan agent's edit `deny`, the
/// explore subagent's refused tools) with the last matching rule deciding.
/// So `never-ask` (`"*": "allow"`) would allow what those rules deny, wider
/// than "never ask": it is refused, and nothing reaches the agent. `ask`
/// (`"*": "ask"`) is delivered `partial`, naming that it turns those denials
/// into questions.
#[test]
fn sac_m6_opencode_catch_all_never_widens() {
    let mut log = TestLog::new("sac_m6_opencode_catch_all_never_widens");
    let launch = Launch::new();
    let target = TargetAgent::new(AgentSoftware::Opencode, Some("1.19.5".into()));

    let never_ask = resolve_user("[agent-config.permissions]\napproval-mode = \"never-ask\"\n");
    let planned = launch.plan(&never_ask, &target);
    log.record("never-ask", &planned.report);
    let mode = planned
        .report
        .lines
        .iter()
        .find(|line| line.name == "approval-mode never-ask")
        .expect("the mode is reported");
    assert_eq!(mode.result, ReportResult::Unsupported, "{mode:?}");
    assert!(mode.detail.contains("never wider"), "{mode:?}");
    assert!(
        planned.permissions().is_none() && !planned.delivery.affects_launch(),
        "no catch-all allow reaches OpenCode: {:?}",
        planned.delivery
    );

    let ask = resolve_user("[agent-config.permissions]\napproval-mode = \"ask\"\n");
    let planned = launch.plan(&ask, &target);
    log.record("ask", &planned.report);
    let mode = planned
        .report
        .lines
        .iter()
        .find(|line| line.name == "approval-mode ask")
        .expect("the mode is reported");
    assert_eq!(mode.result, ReportResult::Partial, "{mode:?}");
    assert!(mode.detail.contains("plan agent"), "{mode:?}");
    assert_eq!(
        planned.permissions().and_then(|p| p.setting("permission")),
        Some(r#"{"*":"ask"}"#)
    );
}

/// `--policy` replaces Gemini CLI's user policy directory, so a launch that
/// names the session's policy directory also names the user's own
/// `~/.gemini/policies` (of the launch's home, here a temporary managed
/// home) when it exists, and only then.
#[test]
fn sac_m6_gemini_policy_keeps_the_users_own_policies() {
    let mut log = TestLog::new("sac_m6_gemini_policy_keeps_the_users_own_policies");
    let deny = resolve_user("[agent-config.permissions]\ndeny = [\"shell(git push*)\"]\n");
    let target = TargetAgent::new(AgentSoftware::Gemini, Some("0.68.0".into()));
    let user_policies = |launch: &Launch| launch.root.path().join("home/.gemini/policies");

    let launch = Launch::new();
    let planned = launch.plan(&deny, &target);
    log.record("without user policies", planned.launch_args());
    let policies: Vec<&String> = planned
        .launch_args()
        .iter()
        .zip(planned.launch_args().iter().skip(1))
        .filter(|(flag, _)| *flag == "--policy")
        .map(|(_, value)| value)
        .collect();
    assert_eq!(policies.len(), 1, "{:?}", planned.launch_args());
    assert!(
        policies[0].ends_with("gemini-policies"),
        "{:?}",
        planned.launch_args()
    );

    let launch = Launch::new();
    fs::create_dir_all(user_policies(&launch)).unwrap();
    let planned = launch.plan(&deny, &target);
    log.record("with user policies", planned.launch_args());
    let expected = user_policies(&launch).display().to_string();
    assert!(
        planned
            .launch_args()
            .windows(2)
            .any(|pair| pair[0] == "--policy" && pair[1] == expected),
        "the user's own policies stay in effect: {:?}",
        planned.launch_args()
    );
}

/// An ACP stdio launch's command takes only the flags the facet records for
/// it (SAC-M7's `acp_launch_flags`): Grok Build's `grok agent` takes no
/// `--deny`, and no flag of Claude Code's ACP command is recorded, so a
/// `deny` carried by a flag is a weakening there and nothing is passed. A
/// form that rides no flag (OpenCode's variable) is still delivered.
#[test]
fn sac_m6_acp_launch_refuses_flags_its_command_lacks() {
    let mut log = TestLog::new("sac_m6_acp_launch_refuses_flags_its_command_lacks");
    let deny = resolve_user("[agent-config.permissions]\ndeny = [\"shell(git push*)\"]\n");
    let acp = LaunchFacts {
        acp_stdio: true,
        ..LaunchFacts::default()
    };
    let launch = Launch::new();
    for (agent, version) in [
        (AgentSoftware::Grok, "1.0.77"),
        (AgentSoftware::Claude, "2.1.322"),
    ] {
        let planned = launch.plan_with(&deny, &TargetAgent::new(agent, Some(version.into())), &acp);
        log.record(agent.cli_arg(), &planned.report);
        let line = planned
            .report
            .lines
            .iter()
            .find(|line| line.name == "deny shell(git push*)")
            .expect("the rule is reported");
        assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
        assert!(
            line.detail.starts_with(WEAKENING) && line.detail.contains("ACP stdio launch"),
            "{line:?}"
        );
        assert!(
            planned.launch_args().is_empty()
                && planned.permissions().is_none_or(|p| p.settings.is_empty()),
            "{}: nothing rides the ACP command line: {:?}",
            agent.cli_arg(),
            planned.delivery
        );
    }
    let planned = launch.plan_with(
        &deny,
        &TargetAgent::new(AgentSoftware::Opencode, Some("1.19.5".into())),
        &acp,
    );
    log.record("opencode", &planned.report);
    assert_eq!(
        planned.permissions().and_then(|p| p.setting("permission")),
        Some(r#"{"bash":{"git push*":"deny"}}"#)
    );
}

/// Variables that keep a plan from reading the host's own Gemini CLI and
/// OpenCode configuration outside the launch's temporary home and
/// workspace: the system settings files and OpenCode's managed directory
/// moved under the launch's root, and every other location variable
/// masked (an empty value reads as unset, `permissions::launch_var`).
/// Gemini CLI's system policies directory has no variable; the tests that
/// depend on it check that the host has none.
fn hermetic_env(launch: &Launch) -> Vec<(String, String)> {
    let root = launch.root.path();
    let moved = |name: &str, path: PathBuf| (name.to_string(), path.display().to_string());
    let mut env = vec![
        moved(
            "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
            root.join("system/settings.json"),
        ),
        moved(
            "GEMINI_CLI_SYSTEM_DEFAULTS_PATH",
            root.join("system/system-defaults.json"),
        ),
        moved("OPENCODE_TEST_MANAGED_CONFIG_DIR", root.join("managed")),
    ];
    for name in [
        "GEMINI_CLI_HOME",
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_PERMISSION",
        "OPENCODE_AUTH_CONTENT",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
        "OPENCODE_TEST_HOME",
    ] {
        env.push((name.to_string(), String::new()));
    }
    env
}

/// The values of a plan's `--policy` arguments, in order.
fn policy_args(plan: &AgentConfigPlan) -> Vec<String> {
    plan.launch_args()
        .windows(2)
        .filter(|pair| pair[0] == "--policy")
        .map(|pair| pair[1].clone())
        .collect()
}

/// A permission line of `plan` by its name.
fn permission_line<'a>(
    plan: &'a AgentConfigPlan,
    name: &str,
) -> &'a ah_agents::agent_config::report::ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.kind == KIND && line.name == name)
        .unwrap_or_else(|| panic!("no line `{name}`: {:#?}", plan.report.lines))
}

/// Gemini CLI ranks every `--policy` rule in the user tier by `4 +
/// priority/1000` and breaks a tie by load order (0.68.0
/// `policy/config.ts`, `policy/toml-loader.ts`, `policy/policy-engine.ts`),
/// so a user's own `allow` at priority 999 would beat a session `deny` at
/// 300 (measured; the plan's SAC-M6 Implementation Details). The session's
/// `deny` and `ask` rules take priority 999, `deny` first, in a file named
/// before the user's own policies; its `allow` rules take priority 0 in a
/// file named after them, so a user's own `deny` or `ask` beats them. Only
/// the admin tier outranks the session's `deny` and `ask` (a settings
/// `adminPolicyPaths` here: a weakening, so `strict` fails), and a project
/// policy with a `deny` ranks below a session `allow` (the allow is
/// refused).
#[test]
fn sac_m6_gemini_rules_outrank_the_users_own_policies() {
    let mut log = TestLog::new("sac_m6_gemini_rules_outrank_the_users_own_policies");
    // The host's own system policies would rank above every launch (admin
    // tier) and have no variable to move them; this host has none.
    let system_policies =
        Path::new(ah_agents::agent_config::permissions::GEMINI_SYSTEM_CONFIG_DIR).join("policies");
    assert!(
        !system_policies.exists(),
        "the host has Gemini CLI system policies at {}; this test needs a host without them",
        system_policies.display()
    );
    const RULES: &str = "[agent-config.permissions]\n\
        allow = [\"shell(git status)\"]\n\
        ask = [\"shell(rm *)\"]\n\
        deny = [\"shell(git push*)\"]\n";
    let rules = resolve_user(RULES);
    let strict = resolve_user(&format!("{RULES}strict = true\n"));
    let target = TargetAgent::new(AgentSoftware::Gemini, Some("0.68.0".into()));

    let launch = Launch::new();
    let home = launch.root.path().join("home");
    let user_policies = home.join(".gemini/policies");
    fs::create_dir_all(&user_policies).unwrap();
    // The user's own allow, at the highest priority a policy file may give.
    fs::write(
        user_policies.join("mine.toml"),
        "[[rule]]\ntoolName = \"run_shell_command\"\ncommandRegex = \"git push\"\n\
         decision = \"allow\"\npriority = 999\n",
    )
    .unwrap();
    let facts = LaunchFacts {
        env: hermetic_env(&launch),
        ..LaunchFacts::default()
    };
    let planned = launch.plan_with(&rules, &target, &facts);
    log.record("plan", launch.render(&planned));

    let session = launch.root.path().join("session");
    assert_eq!(
        policy_args(&planned),
        vec![
            session.join("gemini-policies").display().to_string(),
            user_policies.display().to_string(),
            session.join("gemini-allow-policies").display().to_string(),
        ],
        "the session's deny and ask file loads first, its allow file last"
    );
    let file = |plan: &AgentConfigPlan, dir: &str| {
        let path = session.join(dir).join("agent-harbor.toml");
        plan.delivery
            .files
            .iter()
            .find(|file| file.path == path)
            .map(|file| String::from_utf8_lossy(&file.contents).into_owned())
    };
    let narrowing = file(&planned, "gemini-policies").expect("the deny and ask file");
    let deny = narrowing
        .find("commandRegex = \"git push\"\ndecision = \"deny\"\npriority = 999\n")
        .unwrap_or_else(|| panic!("the deny at 999:\n{narrowing}"));
    let ask = narrowing
        .find("decision = \"ask_user\"\npriority = 999\n")
        .unwrap_or_else(|| panic!("the ask at 999:\n{narrowing}"));
    assert!(deny < ask, "deny wins the tie:\n{narrowing}");
    assert!(!narrowing.contains("\"allow\""), "{narrowing}");
    let allow = file(&planned, "gemini-allow-policies").expect("the allow file");
    assert!(
        allow.contains("decision = \"allow\"\npriority = 0\n"),
        "{allow}"
    );
    for name in [
        "deny shell(git push*)",
        "ask shell(rm *)",
        "allow shell(git status)",
    ] {
        let line = permission_line(&planned, name);
        assert!(line.result.reached_agent(), "{line:?}");
        assert!(!line.detail.starts_with(WEAKENING), "{line:?}");
    }

    // A settings `adminPolicyPaths` (admin tier) can outrank the deny and
    // the ask whatever their priority: each is a weakening, and `strict`
    // fails the launch.
    fs::write(
        home.join(".gemini/settings.json"),
        r#"{"adminPolicyPaths": ["~/admin-policies"]}"#,
    )
    .unwrap();
    let admin = launch.plan_with(&rules, &target, &facts);
    log.record("admin", launch.render(&admin));
    for name in ["deny shell(git push*)", "ask shell(rm *)"] {
        let line = permission_line(&admin, name);
        assert_eq!(line.result, ReportResult::Partial, "{line:?}");
        assert!(
            line.detail.starts_with(WEAKENING) && line.detail.contains("adminPolicyPaths"),
            "{line:?}"
        );
    }
    assert!(permission_line(&admin, "allow shell(git status)").result.reached_agent());
    let strict_admin = launch.plan_with(&strict, &target, &facts);
    assert!(
        permission_line(&strict_admin, "deny shell(git push*)").fails_launch(),
        "{:#?}",
        strict_admin.report.lines
    );
    fs::remove_file(home.join(".gemini/settings.json")).unwrap();

    // A project policy with a deny ranks below a session allow (workspace
    // tier): the allow is refused and no allow file is named.
    let project = launch.root.path().join("workspace/.gemini/policies");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("project.toml"),
        "[[rule]]\ntoolName = \"run_shell_command\"\ncommandRegex = \"git\"\n\
         decision = \"deny\"\npriority = 500\n",
    )
    .unwrap();
    let projected = launch.plan_with(&rules, &target, &facts);
    log.record("project", launch.render(&projected));
    let line = permission_line(&projected, "allow shell(git status)");
    assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
    assert!(line.detail.contains("never wider"), "{line:?}");
    assert!(file(&projected, "gemini-allow-policies").is_none());
    assert_eq!(
        policy_args(&projected).len(),
        2,
        "{:?}",
        projected.launch_args()
    );
    assert!(permission_line(&projected, "deny shell(git push*)").result.reached_agent());
    // The session ask at 999 would also turn the project deny into a
    // question: it is refused, a weakening, and left out of the file.
    let ask = permission_line(&projected, "ask shell(rm *)");
    assert_eq!(ask.result, ReportResult::Unsupported, "{ask:?}");
    assert!(
        ask.detail.starts_with(WEAKENING) && ask.detail.contains("never wider"),
        "{ask:?}"
    );
    let narrowing = file(&projected, "gemini-policies").expect("the deny file");
    assert!(!narrowing.contains("ask_user"), "{narrowing}");
}

/// A delivered `ask` must not turn a native `deny` into a question
/// (`Permissions.md` § Translation, "Native rules outside the launch": deny,
/// then ask, then allow, whichever layer a rule comes from). Gemini CLI
/// ranks the session's `ask_user` at the top of the user tier, above the
/// user's own `deny` (a policy file's at any priority, or a settings
/// `tools.exclude` at 4.4); OpenCode lets a later layer's key override an
/// earlier one. In both the ask is refused, a weakening (`strict` fails),
/// while the deny is still delivered.
#[test]
fn sac_m6_ask_never_turns_a_native_deny_into_a_question() {
    let mut log = TestLog::new("sac_m6_ask_never_turns_a_native_deny_into_a_question");
    let system_policies =
        Path::new(ah_agents::agent_config::permissions::GEMINI_SYSTEM_CONFIG_DIR).join("policies");
    assert!(
        !system_policies.exists(),
        "the host has Gemini CLI system policies at {}; this test needs a host without them",
        system_policies.display()
    );
    const RULES: &str = "[agent-config.permissions]\n\
        ask = [\"shell(rm *)\"]\n\
        deny = [\"shell(git push*)\"]\n";
    let rules = resolve_user(RULES);
    let strict = resolve_user(&format!("{RULES}strict = true\n"));
    let gemini = TargetAgent::new(AgentSoftware::Gemini, Some("0.68.0".into()));
    let opencode = TargetAgent::new(AgentSoftware::Opencode, Some("1.19.5".into()));
    let refused = |plan: &AgentConfigPlan, what: &str| {
        let ask = permission_line(plan, "ask shell(rm *)");
        assert_eq!(ask.result, ReportResult::Unsupported, "{what}: {ask:?}");
        assert!(
            ask.detail.starts_with(WEAKENING) && ask.detail.contains("never wider"),
            "{what}: {ask:?}"
        );
        assert!(
            permission_line(plan, "deny shell(git push*)").result.reached_agent(),
            "{what}"
        );
    };

    let launch = Launch::new();
    let home = launch.root.path().join("home");
    let facts = LaunchFacts {
        env: hermetic_env(&launch),
        ..LaunchFacts::default()
    };
    // Without native rules both are delivered.
    for target in [&gemini, &opencode] {
        let clean = launch.plan_with(&rules, target, &facts);
        log.record("clean", launch.render(&clean));
        let ask = permission_line(&clean, "ask shell(rm *)");
        assert_eq!(ask.result, ReportResult::Delivered, "{ask:?}");
    }

    // Gemini CLI: the user's own deny at priority 0.
    let user_policies = home.join(".gemini/policies");
    fs::create_dir_all(&user_policies).unwrap();
    fs::write(
        user_policies.join("mine.toml"),
        "[[rule]]\ntoolName = \"run_shell_command\"\ncommandRegex = \"rm \"\n\
         decision = \"deny\"\npriority = 0\n",
    )
    .unwrap();
    let user_deny = launch.plan_with(&rules, &gemini, &facts);
    log.record("gemini user deny", launch.render(&user_deny));
    refused(&user_deny, "gemini user deny");
    let ask_file = launch.root.path().join("session/gemini-policies/agent-harbor.toml");
    let narrowing = user_deny
        .delivery
        .files
        .iter()
        .find(|file| file.path == ask_file)
        .map(|file| String::from_utf8_lossy(&file.contents).into_owned())
        .expect("the deny file");
    assert!(
        narrowing.contains("decision = \"deny\"") && !narrowing.contains("ask_user"),
        "{narrowing}"
    );
    let strict_user = launch.plan_with(&strict, &gemini, &facts);
    assert!(
        permission_line(&strict_user, "ask shell(rm *)").fails_launch(),
        "{:#?}",
        strict_user.report.lines
    );
    fs::remove_file(user_policies.join("mine.toml")).unwrap();

    // Gemini CLI: a settings `tools.exclude` (a deny at 4.4).
    fs::write(
        home.join(".gemini/settings.json"),
        r#"{"tools": {"exclude": ["run_shell_command"]}}"#,
    )
    .unwrap();
    let excluded = launch.plan_with(&rules, &gemini, &facts);
    log.record("gemini tools.exclude", launch.render(&excluded));
    refused(&excluded, "gemini tools.exclude");
    fs::remove_file(home.join(".gemini/settings.json")).unwrap();

    // OpenCode: the user's own deny in the global configuration.
    let config = home.join(".config/opencode/opencode.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, r#"{"permission": {"bash": {"rm *": "deny"}}}"#).unwrap();
    let native = launch.plan_with(&rules, &opencode, &facts);
    log.record("opencode native deny", launch.render(&native));
    refused(&native, "opencode native deny");
    assert_eq!(
        native.permissions().and_then(|p| p.setting("permission")),
        Some(r#"{"bash":{"git push*":"deny"}}"#),
        "the refused ask is not delivered"
    );
}

/// OpenCode 1.19.5 deep-merges each configuration layer's `permission` (a
/// key keeps its first layer's place) and the last matching rule decides,
/// so an `allow` in `OPENCODE_CONFIG_CONTENT` overrode the user's own
/// `deny`, even re-emitted after it, and a native `"*": "allow"` after the
/// user's `bash` overrode a delivered `deny` (measured; the plan's SAC-M6
/// Implementation Details). With a native `permission` in the launch's
/// OpenCode configuration (here the managed home's global
/// `opencode.json`), the `allow` is refused and not delivered, and the
/// `deny` is delivered as a weakening (`strict` fails); without one both
/// are delivered, the allow before the deny. An inherited
/// `OPENCODE_CONFIG_CONTENT` with a `permission` of its own is never
/// replaced: no rule is delivered.
#[test]
fn sac_m6_opencode_native_deny_beats_our_allow() {
    let mut log = TestLog::new("sac_m6_opencode_native_deny_beats_our_allow");
    const RULES: &str = "[agent-config.permissions]\n\
        allow = [\"shell(echo*)\"]\n\
        deny = [\"shell(git push*)\"]\n";
    let rules = resolve_user(RULES);
    let strict = resolve_user(&format!("{RULES}strict = true\n"));
    let target = TargetAgent::new(AgentSoftware::Opencode, Some("1.19.5".into()));
    let setting = |plan: &AgentConfigPlan| {
        plan.permissions().and_then(|p| p.setting("permission")).map(str::to_string)
    };

    // No native permission: both delivered, the allow placed before the
    // deny.
    let launch = Launch::new();
    let facts = LaunchFacts {
        env: hermetic_env(&launch),
        ..LaunchFacts::default()
    };
    let clean = launch.plan_with(&rules, &target, &facts);
    log.record("clean", launch.render(&clean));
    assert_eq!(
        setting(&clean).as_deref(),
        Some(r#"{"bash":{"echo*":"allow","git push*":"deny"}}"#)
    );
    assert_eq!(
        permission_line(&clean, "allow shell(echo*)").result,
        ReportResult::Delivered
    );

    // The user's own deny in the global configuration of the launch's home.
    let config = launch.root.path().join("home/.config/opencode/opencode.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        r#"{"permission": {"bash": {"echo marker*": "deny"}}}"#,
    )
    .unwrap();
    let native = launch.plan_with(&rules, &target, &facts);
    log.record("native", launch.render(&native));
    let allow = permission_line(&native, "allow shell(echo*)");
    assert_eq!(allow.result, ReportResult::Unsupported, "{allow:?}");
    assert!(
        allow.detail.contains("never wider")
            && allow.detail.contains(&*config.display().to_string()),
        "{allow:?}"
    );
    assert!(!allow.detail.starts_with(WEAKENING), "{allow:?}");
    assert_eq!(
        setting(&native).as_deref(),
        Some(r#"{"bash":{"git push*":"deny"}}"#),
        "the refused allow is not delivered"
    );
    let deny = permission_line(&native, "deny shell(git push*)");
    assert_eq!(deny.result, ReportResult::Partial, "{deny:?}");
    assert!(deny.detail.starts_with(WEAKENING), "{deny:?}");
    let strict_native = launch.plan_with(&strict, &target, &facts);
    log.record("strict native", launch.render(&strict_native));
    assert!(
        permission_line(&strict_native, "deny shell(git push*)").fails_launch(),
        "{:#?}",
        strict_native.report.lines
    );
    assert_eq!(setting(&strict_native), None, "nothing is delivered");
    fs::remove_file(&config).unwrap();

    // An inherited inline configuration with its own `permission`.
    let mut env = hermetic_env(&launch);
    env.push((
        "OPENCODE_CONFIG_CONTENT".to_string(),
        r#"{"permission":{"bash":{"rm*":"deny"}}}"#.to_string(),
    ));
    let inherited = launch.plan_with(
        &rules,
        &target,
        &LaunchFacts {
            env,
            ..LaunchFacts::default()
        },
    );
    log.record("inherited", launch.render(&inherited));
    assert_eq!(setting(&inherited), None);
    for name in ["allow shell(echo*)", "deny shell(git push*)"] {
        let line = permission_line(&inherited, name);
        assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
        assert!(line.detail.contains("OPENCODE_CONFIG_CONTENT"), "{line:?}");
    }
    assert!(
        permission_line(&inherited, "deny shell(git push*)")
            .detail
            .starts_with(WEAKENING)
    );
}

/// `--policy` replaces Gemini CLI's settings `policyPaths` (0.68.0
/// `config/config.ts`: `argv.policy ?? settings.policyPaths`), so a launch
/// with rules dropped a user's own `deny` kept there and ran what it denies
/// (measured; the plan's SAC-M6 Implementation Details). The user's own
/// settings' `policyPaths` are named again, resolved as Gemini resolves them
/// (`~` is the launch's home), between the session's `deny` file and its
/// `allow` file, and, as in Gemini, they hide `~/.gemini/policies`. A
/// workspace `.gemini/settings.json` with `policyPaths` applies only in a
/// trusted folder, which the planner cannot know: each `deny` is then a
/// weakening (`strict` fails) and each `allow` refused.
#[test]
fn sac_m6_gemini_keeps_the_users_policy_paths() {
    let mut log = TestLog::new("sac_m6_gemini_keeps_the_users_policy_paths");
    let system_policies =
        Path::new(ah_agents::agent_config::permissions::GEMINI_SYSTEM_CONFIG_DIR).join("policies");
    assert!(
        !system_policies.exists(),
        "the host has Gemini CLI system policies at {}; this test needs a host without them",
        system_policies.display()
    );
    const RULES: &str = "[agent-config.permissions]\n\
        allow = [\"shell(git status)\"]\n\
        deny = [\"shell(git push*)\"]\n";
    let rules = resolve_user(RULES);
    let strict = resolve_user(&format!("{RULES}strict = true\n"));
    let target = TargetAgent::new(AgentSoftware::Gemini, Some("0.68.0".into()));

    let launch = Launch::new();
    let root = launch.root.path();
    let home = root.join("home");
    // `~/.gemini/policies` exists but is hidden by the settings' list.
    fs::create_dir_all(home.join(".gemini/policies")).unwrap();
    let kept = root.join("kept-policies");
    fs::create_dir_all(&kept).unwrap();
    fs::write(
        kept.join("mine.toml"),
        "[[rule]]\ntoolName = \"run_shell_command\"\ncommandRegex = \"echo marker\"\n\
         decision = \"deny\"\npriority = 0\n",
    )
    .unwrap();
    fs::write(
        home.join(".gemini/settings.json"),
        format!(
            "// the user's own\n{{\"policyPaths\": [{}, \"~/second\"]}}\n",
            serde_json::to_string(&kept.display().to_string()).unwrap()
        ),
    )
    .unwrap();
    let facts = LaunchFacts {
        env: hermetic_env(&launch),
        ..LaunchFacts::default()
    };
    let planned = launch.plan_with(&rules, &target, &facts);
    log.record("plan", launch.render(&planned));
    let session = root.join("session");
    assert_eq!(
        policy_args(&planned),
        vec![
            session.join("gemini-policies").display().to_string(),
            kept.display().to_string(),
            format!("{}/second", home.display()),
            session.join("gemini-allow-policies").display().to_string(),
        ],
        "the user's own policyPaths are named again, in order, between the session's files"
    );
    for name in ["deny shell(git push*)", "allow shell(git status)"] {
        let line = permission_line(&planned, name);
        assert!(line.result.reached_agent(), "{line:?}");
        assert!(!line.detail.starts_with(WEAKENING), "{line:?}");
    }

    // A workspace settings `policyPaths`: whether Gemini reads it depends on
    // folder trust, so it cannot be named again.
    let workspace_settings = root.join("workspace/.gemini/settings.json");
    fs::create_dir_all(workspace_settings.parent().unwrap()).unwrap();
    fs::write(
        &workspace_settings,
        r#"{"policyPaths": ["project-policies"]}"#,
    )
    .unwrap();
    let trusted = launch.plan_with(&rules, &target, &facts);
    log.record("workspace policyPaths", launch.render(&trusted));
    let deny = permission_line(&trusted, "deny shell(git push*)");
    assert_eq!(deny.result, ReportResult::Partial, "{deny:?}");
    assert!(
        deny.detail.starts_with(WEAKENING) && deny.detail.contains("policyPaths"),
        "{deny:?}"
    );
    let allow = permission_line(&trusted, "allow shell(git status)");
    assert_eq!(allow.result, ReportResult::Unsupported, "{allow:?}");
    assert!(allow.detail.contains("never wider"), "{allow:?}");
    assert!(
        !policy_args(&trusted).iter().any(|path| path.ends_with("gemini-allow-policies")),
        "{:?}",
        trusted.launch_args()
    );
    let strict_trusted = launch.plan_with(&strict, &target, &facts);
    assert!(
        permission_line(&strict_trusted, "deny shell(git push*)").fails_launch(),
        "{:#?}",
        strict_trusted.report.lines
    );
}

/// SAC-M8 (Copilot CLI 1.0.105, measured on arch 2026-12-08): a `read`
/// deny of the measured shape `**/<file name>` reaches Copilot CLI as
/// `--deny-tool read(**/<file name>)` and holds under the launcher's
/// `--allow-all-tools`, so it is delivered exactly; a path glob of another
/// shape, a `write` path rule and a shell pattern were not measured, so each
/// is a weakening and is not passed.
#[test]
fn sac_m8_copilot_read_deny_is_a_deny_tool_argument() {
    let mut log = TestLog::new("sac_m8_copilot_read_deny_is_a_deny_tool_argument");
    let resolution = resolve_user(
        "[agent-config.permissions]\ndeny = [\"read(**/secret.txt)\", \"read(notes/*.txt)\", \
         \"read(**/a\\\\b.txt)\", \"write(**/secret.txt)\", \"shell(git push*)\"]\n",
    );
    let launch = Launch::new();
    let target = TargetAgent::new(AgentSoftware::Copilot, Some("1.0.105".to_string()));
    let planned = launch.plan(&resolution, &target);
    log.record("Copilot", &planned.report);

    let delivered = permission_line(&planned, "deny read(**/secret.txt)");
    assert_eq!(delivered.result, ReportResult::Delivered, "{delivered:?}");
    assert_eq!(
        planned.launch_args(),
        ["--deny-tool".to_string(), "read(**/secret.txt)".to_string()],
        "only the measured rule is passed"
    );
    for refused in [
        "deny read(notes/*.txt)",
        "deny read(**/a\\b.txt)",
        "deny write(**/secret.txt)",
        "deny shell(git push*)",
    ] {
        let line = permission_line(&planned, refused);
        assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
        assert!(line.detail.starts_with(WEAKENING), "{line:?}");
    }
}
