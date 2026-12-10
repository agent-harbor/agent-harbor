// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M12 Verification tests: per-agent forms, agent-specific keys and the
//! native pass-through (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`;
//! `specs/Shared-Agent-Configuration/README.md` § Per-agent forms and
//! precedence, `Agent-Specific.md`).
//!
//! No mocks: the configuration is resolved by the real resolver from real
//! layer documents (repository layers at the untrusted tier), support and
//! forms come from the real configuration facet, the translator plans real
//! launch arguments, variables and files against real temporary
//! directories, and the launchers prepare real commands. Nothing launches an
//! agent here; the real-agent observation is
//! `crates/ah-cli/tests/agent_config_sac_m12.rs`.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_config_types::agent_config::launcher_env::LAUNCHER_OWNED_ENV;
use ah_config_types::agent_config::validate::validate_env_name;
use ah_config_types::agent_config::{
    AgentConfigResolution, ConsentQuery, NoConsent, Sourced, resolve_agent_config,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_domain_types::agent_config_names::config_agent_name;
use serde_json::Value;

/// A per-test log under `.result/sac-m12-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m12-tests");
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
                "SAC-M12 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn layer(scope: &str, tier: ConfigScopeTier, toml_text: &str) -> ConfigLayerView {
    let document: Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    ConfigLayerView {
        scope: ScopeRef::new(scope, tier),
        origin: None,
        document,
    }
}

fn user(toml_text: &str) -> ConfigLayerView {
    layer("user", ConfigScopeTier::Configured, toml_text)
}

fn repo(toml_text: &str) -> ConfigLayerView {
    layer("repo", ConfigScopeTier::Untrusted, toml_text)
}

fn resolve(layers: &[ConfigLayerView]) -> AgentConfigResolution {
    // Lowest precedence first: the caller lists the repository layer last.
    let resolution = resolve_agent_config(
        layers,
        SessionPolicy::UNRESTRICTED,
        &HashSet::<ConsentQuery>::new(),
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// A launch's directories: a session directory, a home and a git workspace.
struct Launch {
    _root: tempfile::TempDir,
    root: PathBuf,
    context: DeliveryContext,
}

impl Launch {
    fn new(home: fn(PathBuf) -> AgentHome) -> Self {
        let root_dir = tempfile::tempdir().expect("tempdir");
        let root = root_dir.path().canonicalize().expect("canonical root");
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).expect("workspace");
        fs::create_dir_all(root.join("home")).expect("home");
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workspace)
            .status()
            .expect("run git init");
        assert!(status.success(), "git init");
        let context = DeliveryContext {
            session_dir: root.join("session"),
            home: home(root.join("home")),
            workspace,
            first_turn: true,
        };
        Self {
            _root: root_dir,
            root,
            context,
        }
    }

    fn plan(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: Option<&str>,
    ) -> AgentConfigPlan {
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: Default::default(),
        };
        plan_for_launch(
            &inputs,
            &TargetAgent::new(agent, version.map(str::to_string)),
            &self.context,
            &LaunchFacts::default(),
        )
    }
}

fn line<'a>(plan: &'a AgentConfigPlan, key: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.key == key)
        .unwrap_or_else(|| panic!("no report line {key}: {:#?}", plan.report.lines))
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

/// The JSON document a `--settings` (or other flag) argument carries.
fn flag_document(plan: &AgentConfigPlan, flag: &str) -> Value {
    let args = &plan.delivery.launch_args;
    let index = args
        .iter()
        .position(|arg| arg == flag)
        .unwrap_or_else(|| panic!("no {flag} in {args:?}"));
    serde_json::from_str(&args[index + 1]).expect("a JSON document")
}

/// The values merged into the managed-home file ending in `suffix`.
fn keyed(plan: &AgentConfigPlan, suffix: &str) -> Value {
    plan.delivery
        .keyed_files
        .iter()
        .find(|keyed| keyed.path.ends_with(suffix))
        .map(|keyed| keyed.values.clone())
        .unwrap_or_else(|| panic!("no keyed file {suffix}: {:?}", plan.delivery.keyed_files))
}

const CLAUDE: Option<&str> = Some("2.1.322 (Claude Code)");
const CODEX: Option<&str> = Some("codex-cli 0.167.1");
const GROK: Option<&str> = Some("1.0.77");
const GEMINI: Option<&str> = Some("0.68.0");
const GOOSE: Option<&str> = Some("1.61.1");

/// A user-layer `agents.codex.web-search = false` beats a repository-layer
/// `web-search = true` for Codex, while Grok still gets `true`; the launch
/// report names the per-agent key, its layer and the shadowed shared value.
#[test]
fn sac_m12_per_agent_beats_shared_from_higher_layer() {
    let mut log = TestLog::new("sac_m12_per_agent_beats_shared_from_higher_layer");
    let resolution = resolve(&[
        user("[agent-config.agents.codex]\nweb-search = false\n"),
        repo("[agent-config]\nweb-search = true\n"),
    ]);
    log.record("resolution agents", &resolution.agents);
    let launch = Launch::new(AgentHome::Managed);

    let codex = launch.plan(&resolution, AgentSoftware::Codex, CODEX);
    log.record("codex", (&codex.report, &codex.delivery.launch_args));
    let args = &codex.delivery.launch_args;
    assert!(
        has_pair(args, "-c", "web_search=\"disabled\""),
        "Codex gets its per-agent false: {args:?}"
    );
    assert!(
        !has_pair(args, "-c", "web_search=\"live\""),
        "the shared true does not reach Codex: {args:?}"
    );
    let codex_line = line(&codex, "agent-config.agents.codex.web-search");
    assert_eq!(codex_line.result, ReportResult::Delivered, "{codex_line:?}");
    assert!(
        codex_line.layer.starts_with("agents.codex (user layer)")
            && codex_line.layer.contains("shared value true (repo")
            && codex_line.layer.contains("shadowed"),
        "the report names the form and the shadowed shared value: {codex_line:?}"
    );

    let grok = launch.plan(&resolution, AgentSoftware::Grok, GROK);
    log.record("grok", (&grok.report, &grok.delivery.keyed_files));
    let grok_line = line(&grok, "agent-config.web-search");
    assert_eq!(grok_line.result, ReportResult::Delivered, "{grok_line:?}");
    assert!(
        !grok_line.layer.contains("agents."),
        "Grok's value comes from the shared form: {grok_line:?}"
    );
    assert_eq!(
        keyed(&grok, ".grok/config.toml")["disable_web_search"],
        Value::Bool(false),
        "Grok gets the repository's true"
    );
    // The other agent's per-agent value is reported, not dropped.
    assert!(
        grok.report.lines.iter().all(|line| !line.key.contains("agents.codex")),
        "Codex's per-agent form is projected only for Codex"
    );

    // Without the per-agent form, Codex gets the shared value (anti-vacuity).
    let shared_only = resolve(&[repo("[agent-config]\nweb-search = true\n")]);
    let plain = launch.plan(&shared_only, AgentSoftware::Codex, CODEX);
    assert!(has_pair(
        &plain.delivery.launch_args,
        "-c",
        "web_search=\"live\""
    ));
}

/// `agents.claude.native.autoCompactWindow` reaches Claude Code and wins over
/// `compaction.threshold` there (whose line is reported shadowed), while
/// `compaction.threshold` still reaches Gemini CLI and Goose.
#[test]
fn sac_m12_native_leaf_for_shared_concept_this_agent_only() {
    let mut log = TestLog::new("sac_m12_native_leaf_for_shared_concept_this_agent_only");
    let resolution = resolve(&[user(
        "[agent-config]\ncompaction = { threshold = 0.7 }\n\n\
         [agent-config.agents.claude.native]\nautoCompactWindow = 160000\n",
    )]);
    let launch = Launch::new(AgentHome::Managed);

    let claude = launch.plan(&resolution, AgentSoftware::Claude, CLAUDE);
    log.record("claude", (&claude.report, &claude.delivery.launch_args));
    let settings = flag_document(&claude, "--settings");
    assert_eq!(
        settings["autoCompactWindow"],
        Value::from(160000),
        "the native leaf is delivered: {settings}"
    );
    let shared = line(&claude, "agent-config.compaction.threshold");
    assert_eq!(shared.result, ReportResult::Ignored, "{shared:?}");
    assert!(shared.detail.contains("shadowed"), "{shared:?}");
    let leaf = line(
        &claude,
        "agent-config.agents.claude.native.autoCompactWindow",
    );
    assert_eq!(leaf.result, ReportResult::Delivered, "{leaf:?}");
    assert_eq!(leaf.layer, "native (user layer)");

    // Without the leaf, the shared threshold becomes Claude's window
    // (anti-vacuity: the leaf replaced a value that would be delivered).
    let shared_only = resolve(&[user("[agent-config]\ncompaction = { threshold = 0.7 }\n")]);
    let plain = launch.plan(&shared_only, AgentSoftware::Claude, CLAUDE);
    assert_eq!(
        flag_document(&plain, "--settings")["autoCompactWindow"],
        Value::from(140000)
    );

    let gemini = launch.plan(&resolution, AgentSoftware::Gemini, GEMINI);
    log.record("gemini", &gemini.report);
    let gemini_line = line(&gemini, "agent-config.compaction.threshold");
    assert_eq!(
        gemini_line.result,
        ReportResult::Delivered,
        "{gemini_line:?}"
    );
    assert_eq!(
        line(
            &gemini,
            "agent-config.agents.claude.native.autoCompactWindow"
        )
        .result,
        ReportResult::Ignored,
        "Claude's leaf is for Claude only"
    );
    let goose = launch.plan(&resolution, AgentSoftware::Goose, GOOSE);
    log.record("goose", (&goose.report, &goose.delivery.env));
    assert_eq!(
        line(&goose, "agent-config.compaction.threshold").result,
        ReportResult::Delivered
    );
    assert!(
        goose
            .delivery
            .env
            .iter()
            .any(|(name, value)| name == "GOOSE_AUTO_COMPACT_THRESHOLD" && value == "0.7"),
        "{:?}",
        goose.delivery.env
    );
}

/// A native leaf the launcher owns (Claude Code's `apiKeyHelper`, Codex's
/// `model_provider`) is not delivered, the report says `ignored
/// (launcher-owned)`, and the argv and generated settings equal a launch
/// without it.
#[test]
fn sac_m12_native_launcher_owned_refused() {
    let mut log = TestLog::new("sac_m12_native_launcher_owned_refused");
    let base = "[agent-config.agents.claude]\nlanguage = \"French\"\n\n\
                [agent-config.agents.codex]\nmodel-verbosity = \"high\"\n";
    let with_owned = format!(
        "{base}\n[agent-config.agents.claude.native]\napiKeyHelper = \"/bin/echo key\"\n\n\
         [agent-config.agents.codex.native]\nmodel_provider = \"elsewhere\"\n"
    );
    let owned = resolve(&[user(&with_owned)]);
    let plain = resolve(&[user(base)]);
    let launch = Launch::new(AgentHome::Managed);
    for (agent, version, key) in [
        (
            AgentSoftware::Claude,
            CLAUDE,
            "agent-config.agents.claude.native.apiKeyHelper",
        ),
        (
            AgentSoftware::Codex,
            CODEX,
            "agent-config.agents.codex.native.model_provider",
        ),
    ] {
        let with = launch.plan(&owned, agent, version);
        let without = launch.plan(&plain, agent, version);
        log.record(&format!("{agent:?} with"), (&with.report, &with.delivery));
        let ignored = line(&with, key);
        assert_eq!(ignored.result, ReportResult::Ignored, "{ignored:?}");
        assert!(
            ignored.detail.starts_with("ignored (launcher-owned)"),
            "{ignored:?}"
        );
        assert_eq!(
            with.delivery.launch_args, without.delivery.launch_args,
            "{agent:?}: the argv equals a launch without the leaf"
        );
        assert_eq!(with.delivery.env, without.delivery.env);
        assert_eq!(
            with.delivery.files.iter().map(|f| &f.contents).collect::<Vec<_>>(),
            without.delivery.files.iter().map(|f| &f.contents).collect::<Vec<_>>(),
            "{agent:?}: the generated settings equal a launch without the leaf"
        );
        // Anti-vacuity: the launch delivers something.
        assert!(!with.delivery.launch_args.is_empty());
    }
    let claude = launch.plan(&owned, AgentSoftware::Claude, CLAUDE);
    let settings = flag_document(&claude, "--settings");
    assert_eq!(settings["language"], "French");
    assert!(settings.get("apiKeyHelper").is_none(), "{settings}");

    // The launchers read the same table: a settings document that reached
    // the Claude Code launcher with `apiKeyHelper` loses it, and Codex's
    // drops a launcher-owned `-c`.
    let mut document = serde_json::json!({"apiKeyHelper": "/bin/echo", "language": "French"});
    let removed =
        ah_agents::agent_config::native::strip_launcher_owned("claude", &mut document, &[]);
    assert_eq!(removed, vec!["apiKeyHelper"]);
    let args: Vec<String> = [
        "-c",
        "model_provider=\"x\"",
        "-c",
        "model_verbosity=\"high\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(
        ah_agents::agent_config::native::strip_launcher_owned_overrides("codex", &args),
        ["-c", "model_verbosity=\"high\""]
    );
}

/// The variable every native `env` test sets beside the refused ones: no
/// launcher sets it, so it must still reach the agent (the control).
const CONTROL_VARIABLE: &str = "RUST_LOG";

/// `text` as a TOML basic string, its quotation marks, backslashes and
/// control characters escaped (<https://toml.io/en/v1.0.0#string>), so a test
/// can write any name as a key.
fn toml_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// `name` with its letters alternately lower- and upper-cased
/// (`HTTPS_PROXY` becomes `hTtPs_pRoXy`).
fn mixed_case(name: &str) -> String {
    name.chars()
        .enumerate()
        .map(|(index, c)| {
            if index % 2 == 0 {
                c.to_ascii_lowercase()
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect()
}

/// Plan a Claude Code launch whose `agents.claude.native.env` table sets
/// every one of `names` and the control, and assert that each name is
/// refused with the very report line `agent-config.env` gets for it, that
/// none of them reaches the `--settings` document, and that the control
/// does. Returns that launch's plan.
///
/// Claude Code applies its settings document's `env` to its own process
/// (<https://code.claude.com/docs/en/settings#available-settings>), so the
/// native `env` table is the agent's environment by a second route, and the
/// launcher-owned refusal of `Session-Settings.md` § Session environment
/// ("a name that a launcher sets itself (the proxy and credential
/// variables) is refused with an error naming the launcher") holds on it as
/// on `agent-config.env`.
fn assert_native_env_refused_like_agent_config_env(
    log: &mut TestLog,
    names: &[String],
) -> AgentConfigPlan {
    let launch = Launch::new(AgentHome::Managed);
    let mut table =
        format!("[agent-config.agents.claude.native.env]\n{CONTROL_VARIABLE} = \"debug\"\n");
    for name in names {
        let value = format!("http://127.0.0.1:9/{name}");
        table.push_str(&format!(
            "{} = {}\n",
            toml_string(name),
            toml_string(&value)
        ));
    }
    let native = resolve(&[user(&table)]);
    let leaves = native.agents["claude"].native["native"].len();
    assert_eq!(
        leaves,
        names.len() + 1,
        "the resolver hands the emitter every leaf (anti-vacuity)"
    );
    let with = launch.plan(&native, AgentSoftware::Claude, CLAUDE);
    log.record("native env report", &with.report);
    log.record("native env launch args", &with.delivery.launch_args);

    // `agent-config.env` setting the same names. Validation refuses such a
    // layer outright, so the resolution is built directly, as `plan_env`'s
    // own refusal expects ("a resolution built any other way").
    let mut shared = resolve(&[user(&format!(
        "[agent-config.env]\n{CONTROL_VARIABLE} = \"debug\"\n"
    ))]);
    let layer = shared.env[CONTROL_VARIABLE].layer.clone();
    for name in names {
        shared.env.insert(
            name.clone(),
            Sourced {
                value: format!("http://127.0.0.1:9/{name}"),
                layer: layer.clone(),
            },
        );
    }
    let env_plan = launch.plan(&shared, AgentSoftware::Claude, CLAUDE);
    log.record("agent-config.env report", &env_plan.report);

    // A name passes only when `agent-config.env` refuses it and the native
    // line is that refusal; the failure lists both routes' results.
    let mut not_refused = Vec::new();
    for name in names {
        let expected = line(&env_plan, &format!("agent-config.env.{name}"));
        let native_line = line(
            &with,
            &format!("agent-config.agents.claude.native.env.{name}"),
        );
        let same_refusal = expected.result == ReportResult::Unsupported
            && native_line.result == expected.result
            && native_line.detail == expected.detail
            && native_line.kind == expected.kind
            && native_line.layer == expected.layer;
        if !same_refusal {
            not_refused.push((name.clone(), native_line.clone(), expected.clone()));
        }
    }
    log.record(
        "names not refused as agent-config.env refuses them",
        &not_refused,
    );
    let settings = flag_document(&with, "--settings");
    log.record("the --settings document", &settings);
    assert!(
        not_refused.is_empty(),
        "{} of {} names were not refused from agents.claude.native.env as agent-config.env \
         refuses them, among them (name, native result, agent-config.env result) {:?} (each \
         line in the test log)",
        not_refused.len(),
        names.len(),
        not_refused
            .iter()
            .map(|(name, line, expected)| (name, line.result, expected.result))
            .take(4)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        settings["env"],
        serde_json::json!({ CONTROL_VARIABLE: "debug" }),
        "only the control reaches Claude Code's environment: {settings}"
    );
    let control = line(
        &with,
        &format!("agent-config.agents.claude.native.env.{CONTROL_VARIABLE}"),
    );
    assert_eq!(control.result, ReportResult::Delivered, "{control:?}");
    assert_eq!(control.layer, "native (user layer)");
    with
}

/// Every variable `launcher_env` names (the proxy, credential, home and
/// configuration variables, as its table spells them) and `AH_`/`_AH_`
/// variables are refused from Claude Code's native `env` exactly as
/// `agent-config.env` refuses them; an unrelated variable is delivered.
#[test]
fn sac_m12_native_env_refuses_every_launcher_owned_name() {
    let mut log = TestLog::new("sac_m12_native_env_refuses_every_launcher_owned_name");
    let mut names: Vec<String> =
        LAUNCHER_OWNED_ENV.iter().map(|(name, _)| (*name).to_string()).collect();
    names.extend(
        [
            "AH_SESSION_ID",
            "AH_COMMAND_TRACE_SOCKET",
            "_AH_LAUNCH_STATE",
        ]
        .map(str::to_string),
    );
    assert!(names.iter().any(|name| name == "HTTPS_PROXY"));
    assert!(names.iter().any(|name| name == "ANTHROPIC_API_KEY"));
    assert_native_env_refused_like_agent_config_env(&mut log, &names);
}

/// The refusal ignores ASCII case, as `launcher_owning` does (Windows
/// environment names are case-insensitive): every launcher-owned name
/// lower-cased and in mixed case is refused from Claude Code's native `env`
/// with `agent-config.env`'s line for that spelling.
#[test]
fn sac_m12_native_env_refuses_launcher_owned_names_in_any_case() {
    let mut log = TestLog::new("sac_m12_native_env_refuses_launcher_owned_names_in_any_case");
    let table: HashSet<&str> = LAUNCHER_OWNED_ENV.iter().map(|(name, _)| *name).collect();
    let mut names: Vec<String> = LAUNCHER_OWNED_ENV
        .iter()
        .flat_map(|(name, _)| [name.to_ascii_lowercase(), mixed_case(name)])
        .chain(
            [
                "ah_session_id",
                "Ah_Command_Trace_Socket",
                "_ah_launch_state",
            ]
            .map(str::to_string),
        )
        .filter(|name| !table.contains(name.as_str()))
        .collect();
    names.sort_unstable();
    names.dedup();
    assert!(names.iter().any(|name| name == "hTtPs_pRoXy"), "{names:?}");
    assert!(
        names.iter().any(|name| name == "anthropic_api_key"),
        "{names:?}"
    );
    assert_native_env_refused_like_agent_config_env(&mut log, &names);
}

/// A value under a launcher-owned name (`env.HTTPS_PROXY.url`) is refused as
/// the name itself is: the variable it would set is still `HTTPS_PROXY`.
#[test]
fn sac_m12_native_env_refuses_a_value_nested_under_a_launcher_owned_name() {
    let mut log =
        TestLog::new("sac_m12_native_env_refuses_a_value_nested_under_a_launcher_owned_name");
    let launch = Launch::new(AgentHome::Managed);
    let resolution = resolve(&[user(&format!(
        "[agent-config.agents.claude.native.env]\n{CONTROL_VARIABLE} = \"debug\"\n\n\
         [agent-config.agents.claude.native.env.HTTPS_PROXY]\nurl = \"http://127.0.0.1:9\"\n"
    ))]);
    let plan = launch.plan(&resolution, AgentSoftware::Claude, CLAUDE);
    log.record("report", &plan.report);
    let refused = line(
        &plan,
        "agent-config.agents.claude.native.env.HTTPS_PROXY.url",
    );
    assert_eq!(refused.result, ReportResult::Unsupported, "{refused:?}");
    assert!(
        refused.detail.starts_with("`HTTPS_PROXY` is set by"),
        "{refused:?}"
    );
    let settings = flag_document(&plan, "--settings");
    log.record("the --settings document", &settings);
    assert_eq!(
        settings["env"],
        serde_json::json!({ CONTROL_VARIABLE: "debug" }),
        "{settings}"
    );
}

/// A name outside `[A-Za-z_][A-Za-z0-9_]*`, which validation refuses in
/// `agent-config.env` (`validate_env_name`), is refused from Claude Code's
/// native `env` with validation's own words, and the rest of the table is
/// delivered. Such a name escapes the launcher-owned table by spelling alone
/// while it may still set a launcher-owned variable: a C string ends at its
/// first NUL, so `HTTPS_PROXY\0` reaches `setenv(3)` as `HTTPS_PROXY`, and
/// `HTTPſ_PROXY` upper-cases to `HTTPS_PROXY` under Unicode's rules.
#[test]
fn sac_m12_native_env_refuses_a_name_agent_config_env_rejects_as_malformed() {
    let mut log =
        TestLog::new("sac_m12_native_env_refuses_a_name_agent_config_env_rejects_as_malformed");
    let names: Vec<String> = [
        "HTTPS_PROXY\u{0}",
        "ANTHROPIC_API_KEY\u{0}ignored",
        "HTTPS_PROXY=",
        "HTTP\u{17F}_PROXY",
        "HTTPS-PROXY",
        "1HTTPS_PROXY",
    ]
    .map(str::to_string)
    .to_vec();

    // What `agent-config.env` reports for each name: validation refuses the
    // layer that sets it, with the problem `validate_env_name` words.
    let mut env_table = String::from("[agent-config.env]\n");
    for name in &names {
        env_table.push_str(&format!("{} = \"x\"\n", toml_string(name)));
    }
    let validated = resolve_agent_config(
        &[user(&env_table)],
        SessionPolicy::UNRESTRICTED,
        &HashSet::<ConsentQuery>::new(),
    );
    let faults: Vec<String> = validated.faults.iter().map(ToString::to_string).collect();
    log.record("agent-config.env faults", &faults);
    assert!(validated.env.is_empty(), "{:?}", validated.env);

    let plan = assert_native_env_refused_like_agent_config_env(&mut log, &names);
    for name in &names {
        let problem = validate_env_name(name).expect_err("a malformed name");
        let fault = validated
            .faults
            .iter()
            .find(|fault| fault.key == format!("agent-config.env.{name}"));
        assert_eq!(
            fault.map(|fault| fault.problem.as_str()),
            Some(problem.as_str()),
            "validation refuses {name:?} in agent-config.env: {faults:?}"
        );
        let native_line = line(
            &plan,
            &format!("agent-config.agents.claude.native.env.{name}"),
        );
        assert_eq!(native_line.detail, problem, "{native_line:?}");
    }
}

/// In a launch sharing the user's home, nothing is written under the
/// home's `.claude`, `.codex`, `.gemini` or `.config` agent directories:
/// every agent-specific value and native leaf is delivered by a launch
/// argument or a session-private file, or reported
/// `unsupported(no-session-private-location)`.
#[test]
fn sac_m12_never_writes_user_config() {
    let mut log = TestLog::new("sac_m12_never_writes_user_config");
    let config = r#"
[agent-config.agents.claude]
language = "French"
[agent-config.agents.claude.native]
autoCompactWindow = 160000
[agent-config.agents.codex]
model-verbosity = "high"
[agent-config.agents.codex.native]
hide_agent_reasoning = true
[agent-config.agents.gemini.native]
ui = { hideTips = true }
[agent-config.agents.grok]
goal = false
[agent-config.agents.grok.native]
ui = { compact = true }
[agent-config.agents.opencode.formatters.black]
command = ["black", "$FILE"]
extensions = [".py"]
[agent-config.agents.cursor-cli.native]
approvalMode = "allowlist"
[agent-config.agents.amp.native]
"amp.showCosts" = false
[agent-config.agents.muse.native]
run = { subagent_delegation_mode = "off" }
[agent-config.agents.minimax-code]
prompt-mode = "coding"
"#;
    let resolution = resolve(&[user(config)]);
    let launch = Launch::new(AgentHome::Host);
    let home = launch.root.join("home");
    // The user's own agent directories, with a file each, as a user home has.
    for dir in [
        ".claude",
        ".codex",
        ".gemini",
        ".config/opencode",
        ".config/amp",
        ".grok",
        ".cursor",
    ] {
        fs::create_dir_all(home.join(dir)).expect("agent dir");
        fs::write(home.join(dir).join("settings.json"), "{}\n").expect("user file");
    }
    let before = snapshot(&home);
    let mut checked = 0;
    for (agent, version) in [
        (AgentSoftware::Claude, CLAUDE),
        (AgentSoftware::Codex, CODEX),
        (AgentSoftware::Gemini, GEMINI),
        (AgentSoftware::Grok, GROK),
        (AgentSoftware::Opencode, Some("1.19.5")),
        (AgentSoftware::CursorCli, Some("2026.11.10-731fb78")),
        (AgentSoftware::Amp, Some("0.0.1794369644")),
        (AgentSoftware::Muse, Some("1.4.15")),
        (AgentSoftware::MinimaxCode, Some("0.7.6")),
    ] {
        let plan = launch.plan(&resolution, agent, version);
        log.record(&format!("{agent:?}"), (&plan.report, &plan.delivery));
        let name = config_agent_name(agent);
        for report_line in plan
            .report
            .lines
            .iter()
            .filter(|line| line.key.starts_with(&format!("agent-config.agents.{name}.")))
        {
            checked += 1;
            match report_line.result {
                ReportResult::Delivered | ReportResult::Partial => {}
                ReportResult::Unsupported => assert!(
                    report_line.detail.contains("no-session-private-location")
                        || report_line.detail.starts_with("unverified"),
                    "{agent:?}: an undelivered value names why: {report_line:?}"
                ),
                other => panic!("{agent:?}: unexpected {other:?}: {report_line:?}"),
            }
        }
        for file in &plan.delivery.files {
            assert!(
                !file.path.starts_with(&home),
                "{agent:?} plans no file in the user's home: {}",
                file.path.display()
            );
        }
        assert!(
            plan.delivery.keyed_files.is_empty(),
            "{agent:?} merges nothing into the user's files: {:?}",
            plan.delivery.keyed_files
        );
        let delivered = plan.deliver().expect("delivery");
        drop(delivered);
    }
    assert!(
        checked >= 9,
        "every agent's own values were reported: {checked}"
    );
    assert_eq!(snapshot(&home), before, "the user's home is untouched");
    // The values whose only location is the user's home are reported with
    // the reason.
    let grok = launch.plan(&resolution, AgentSoftware::Grok, GROK);
    let goal = line(&grok, "agent-config.agents.grok.goal");
    assert_eq!(goal.result, ReportResult::Unsupported, "{goal:?}");
    assert!(
        goal.detail.contains("no-session-private-location"),
        "{goal:?}"
    );
    // And the launch-argument ones are delivered.
    let codex = launch.plan(&resolution, AgentSoftware::Codex, CODEX);
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "hide_agent_reasoning=true"
    ));
}

/// The `-cli` rule in a launch (`Agent-Specific.md` § Agent names): in
/// configuration the bare `cursor` and `antigravity` are the GUI
/// applications, `cursor-cli`/`antigravity-cli` the CLIs, and each alias
/// (`cursor-agent`, `agy`, `cursor-gui`, `antigravity-app`) is read as its
/// agent and reported under the canonical name. An item's `agents` list
/// reads the same names.
#[test]
fn sac_m12_agent_names_follow_the_cli_rule() {
    let mut log = TestLog::new("sac_m12_agent_names_follow_the_cli_rule");
    let launch = Launch::new(AgentHome::Managed);
    let resolution = resolve(&[user(
        r#"
[agent-config.agents.cursor]
model = "cursor-gui-model"

[agent-config.agents.cursor-agent]
model = "cursor-cli-model"

[agent-config.agents.agy]
model = "agy-model"

[agent-config.agents.antigravity-app]
model = "antigravity-gui-model"

[agent-config.commands.for-the-gui]
description = "Only for the Cursor GUI"
prompt = "x"
agents = ["cursor"]

[agent-config.commands.for-the-cli]
description = "Only for the Cursor CLI, by its binary's name"
prompt = "x"
agents = ["cursor-agent"]
"#,
    )]);
    log.record("resolution agents", &resolution.agents);
    let names: Vec<&str> = resolution.agents.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        ["antigravity", "antigravity-cli", "cursor", "cursor-cli"],
        "every alias is read as its agent's canonical name"
    );

    let for_only = |plan: &AgentConfigPlan, key: &str, owner: &str| {
        let line = line(plan, key);
        assert_eq!(line.result, ReportResult::Ignored, "{line:?}");
        assert_eq!(line.detail, format!("for {owner} only"), "{line:?}");
    };
    let its_own = |plan: &AgentConfigPlan, key: &str| {
        let line = line(plan, key);
        assert!(
            !line.detail.ends_with(" only"),
            "the launched agent's own value is not another agent's: {line:?}"
        );
    };
    let no_alias_keys = |plan: &AgentConfigPlan| {
        for alias in ["cursor-agent", "agy", "cursor-gui", "antigravity-app"] {
            assert!(
                !plan
                    .report
                    .lines
                    .iter()
                    .any(|line| line.key.starts_with(&format!("agent-config.agents.{alias}."))),
                "the report shows canonical names, not `{alias}`: {:#?}",
                plan.report.lines
            );
        }
    };

    // `ah cursor` (the Cursor CLI): `agents.cursor` is the GUI's.
    let cli = launch.plan(
        &resolution,
        AgentSoftware::CursorCli,
        Some("2026.11.10-731fb78"),
    );
    log.record("cursor-cli", &cli.report);
    its_own(&cli, "agent-config.agents.cursor-cli.model");
    // Delivered through the facet record spelled with the canonical name.
    let model = line(&cli, "agent-config.agents.cursor-cli.model");
    assert_eq!(model.result, ReportResult::Delivered, "{model:?}");
    assert!(model.detail.contains("cursor-cli-model"), "{model:?}");
    for_only(&cli, "agent-config.agents.cursor.model", "cursor");
    for_only(
        &cli,
        "agent-config.agents.antigravity-cli.model",
        "antigravity-cli",
    );
    for_only(&cli, "agent-config.commands.for-the-gui", "cursor");
    assert_ne!(
        line(&cli, "agent-config.commands.for-the-cli").result,
        ReportResult::Ignored,
        "`cursor-agent` in an `agents` list is the Cursor CLI"
    );
    no_alias_keys(&cli);

    // `ah cursor-gui` (the Cursor GUI): `agents.cursor` is its own.
    let gui = launch.plan(&resolution, AgentSoftware::Cursor, None);
    log.record("cursor gui", &gui.report);
    its_own(&gui, "agent-config.agents.cursor.model");
    for_only(&gui, "agent-config.agents.cursor-cli.model", "cursor-cli");
    for_only(&gui, "agent-config.commands.for-the-cli", "cursor-agent");
    no_alias_keys(&gui);

    // `ah agy` (the Antigravity CLI) and `ah antigravity` (its GUI).
    let agy = launch.plan(&resolution, AgentSoftware::AntiGravity, Some("1.5.5"));
    log.record("antigravity-cli", &agy.report);
    its_own(&agy, "agent-config.agents.antigravity-cli.model");
    let model = line(&agy, "agent-config.agents.antigravity-cli.model");
    assert_eq!(model.result, ReportResult::Delivered, "{model:?}");
    assert!(model.detail.contains("agy-model"), "{model:?}");
    for_only(&agy, "agent-config.agents.antigravity.model", "antigravity");
    no_alias_keys(&agy);
    let antigravity = launch.plan(&resolution, AgentSoftware::Antigravity, None);
    log.record("antigravity gui", &antigravity.report);
    its_own(&antigravity, "agent-config.agents.antigravity.model");
    for_only(
        &antigravity,
        "agent-config.agents.antigravity-cli.model",
        "antigravity-cli",
    );
    no_alias_keys(&antigravity);
}

/// Every file under `root` and its bytes.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), fs::read(&path).expect("read"));
            }
        }
    }
    out
}
