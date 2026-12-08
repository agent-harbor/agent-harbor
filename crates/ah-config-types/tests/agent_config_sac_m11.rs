// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M11 (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`):
//! the promoted keys' schema, validation and merge through the real
//! configuration loading path (`config-core`'s `load_all`, schema and layer
//! validation included, then `Resolved::agent_config`).
//!
//! No mocks. The one stand-in is the consent answer: a `HashSet` of
//! consented queries rather than `ah_local_db::HookConsentStore`, because
//! this crate may not depend on the database crate (as in
//! `agent_config_sac_m1.rs`).

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_config_types::agent_config::{ConsentQuery, NoConsent, SandboxNetwork, SecurityState};
use ah_config_types::policy_floor::{KeyClass, SecurityCriticalKey, SessionPolicy, classify_key};
use config_core::paths::Paths;
use config_core::{Resolved, load_all};

struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m11-tests");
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
                "SAC-M11 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct Layers {
    _temp: tempfile::TempDir,
    paths: Paths,
}

impl Layers {
    fn new(user: &str, repo: &str) -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let paths = Paths {
            system: write(temp.path(), "system/config.toml", ""),
            user: write(temp.path(), "user/config.toml", user),
            repo: Some(write(temp.path(), "repo/.agents/config.toml", repo)),
            repo_user: None,
            cli_config: None,
        };
        Self { _temp: temp, paths }
    }

    fn load(&self) -> Resolved {
        load_all(&self.paths, None).expect("the layers load")
    }
}

fn write(root: &Path, relative: &str, body: &str) -> PathBuf {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, body).expect("write");
    path
}

/// Every promoted key loads from a user file through the schema and the
/// layer validation, and resolves to the value written.
#[test]
fn sac_m11_promoted_keys_load_and_resolve() {
    let mut log = TestLog::new("sac_m11_promoted_keys_load_and_resolve");
    let layers = Layers::new(
        r#"
[agent-config]
checkpointing = false
context-window = 128000
max-turns = 9
headless-timeout = "45m"
session-retention-days = 7
prompt-history = false
session-titles = true
ask-user = false
output-style = "learning"
disabled-tools = ["web-fetch", "mcp:github"]
subagent-delegation = false
web-search = true
web-fetch = false
shell = "/bin/bash"
shell-timeout-secs = 60
additional-directories = ["~/shared"]
dangerous-command-guard = true

[agent-config.compaction]
auto = false
threshold = 0.8

[agent-config.context]
read-other-agents = false

[agent-config.output-styles.terse]
description = "Short"
prompt = "Be brief."

[agent-config.tool-environment]
inherit = "none"
exclude = ["SECRET_*"]

[agent-config.agent-sandbox]
enabled = true
network = "on"

[agent-config.lsp]
enabled = false

[agent-config.lsp.servers.gopls]
command = ["gopls"]
languages = { ".go" = "go" }

[agent-config.agents.claude]
fallback-models = ["sonnet"]
secondary-model = "haiku"
keymap = { submit = "enter" }

[agent-config.ui]
vim-mode = true
screen = "inline"
transcript-detail = "low"
"#,
        "",
    );
    let resolved = layers.load();
    log.record("layer errors", &resolved.layer_errors);
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("resolution", &config);
    assert!(config.faults.is_empty(), "{:?}", config.faults);
    assert_eq!(config.checkpointing.as_ref().map(|v| v.value), Some(false));
    assert_eq!(
        config.compaction_threshold.as_ref().map(|v| v.value),
        Some(0.8)
    );
    assert_eq!(config.max_turns.as_ref().map(|v| v.value), Some(9));
    assert_eq!(
        config.headless_timeout.as_ref().map(|v| v.value.as_str()),
        Some("45m")
    );
    assert_eq!(config.output_styles.len(), 1);
    assert_eq!(
        config.disabled_tools.as_ref().map(|v| v.value.len()),
        Some(2)
    );
    assert_eq!(
        config.shell.as_ref().map(|v| v.value.as_str()),
        Some("/bin/bash")
    );
    assert_eq!(config.additional_directories.len(), 1);
    assert_eq!(
        config.agent_sandbox.network.as_ref().map(|v| v.value),
        Some(SandboxNetwork::On)
    );
    assert!(config.lsp.servers.contains_key("gopls"));
    assert_eq!(config.lsp.enabled.as_ref().map(|v| v.value), Some(false));
    let claude = config.agents.get("claude").expect("claude settings");
    assert!(claude.fallback_models.is_some() && claude.secondary_model.is_some());
    assert!(claude.keymap.is_some(), "the user layer's keymap is read");
    assert_eq!(config.ui.vim_mode.as_ref().map(|v| v.value), Some(true));
    assert_eq!(
        config.context.read_other_agents.as_ref().map(|v| v.value),
        Some(false)
    );
}

/// What a schema cannot say is refused by the layer validation, naming the
/// dotted key.
#[test]
fn sac_m11_promoted_keys_are_validated() {
    let mut log = TestLog::new("sac_m11_promoted_keys_are_validated");
    for (body, key) in [
        (
            "[agent-config.compaction]\nthreshold = 1.5\n",
            "agent-config.compaction.threshold",
        ),
        (
            "[agent-config.compaction]\nthreshold = 0.0\n",
            "agent-config.compaction.threshold",
        ),
        ("[agent-config]\nmax-turns = 0\n", "agent-config.max-turns"),
        (
            "[agent-config]\nsession-retention-days = 0\n",
            "agent-config.session-retention-days",
        ),
        (
            "[agent-config]\nheadless-timeout = \"30 minutes\"\n",
            "agent-config.headless-timeout",
        ),
        (
            "[agent-config]\ndisabled-tools = [\"Bash\"]\n",
            "agent-config.disabled-tools.0",
        ),
        (
            "[agent-config]\nadditional-directories = [\"relative/dir\"]\n",
            "agent-config.additional-directories.0",
        ),
        (
            "[agent-config.tool-environment]\nexclude = [\"A B\"]\n",
            "agent-config.tool-environment.exclude.0",
        ),
        (
            "[agent-config.agent-sandbox]\nallowed-domains = [\"http://x\"]\n",
            "agent-config.agent-sandbox.allowed-domains.0",
        ),
        (
            "[agent-config.lsp.servers.ra]\ncommand = [\"ra\"]\n",
            "agent-config.lsp.servers.ra",
        ),
        (
            "[agent-config.lsp.servers.ra]\ncommand = [\"ra\"]\nlanguages = { rs = \"rust\" }\n",
            "agent-config.lsp.servers.ra.languages",
        ),
        (
            "[agent-config.lsp.servers.ra]\ncommand = [\"ra\"]\nlanguages = { \".rs\" = \"rust\" }\nenv = { OPENAI_BASE_URL = \"x\" }\n",
            "agent-config.lsp.servers.ra.env.OPENAI_BASE_URL",
        ),
        (
            "[agent-config.output-styles.terse]\ndescription = \"x\"\n",
            "agent-config.output-styles.terse",
        ),
        (
            "[agent-config.agents.claude]\nfallback-models = [\"a\", \"b\", \"c\", \"d\"]\n",
            "agent-config.agents.claude.fallback-models",
        ),
        (
            "[agent-config.ui]\neditor = [\"\"]\n",
            "agent-config.ui.editor",
        ),
    ] {
        let faults = ah_config_types::agent_config::validate::layer_faults(
            &serde_json::to_value(toml::from_str::<toml::Value>(body).unwrap()).unwrap(),
        );
        log.record(body, &faults);
        assert!(
            faults.iter().any(|(fault, _)| fault == key),
            "{key} is refused for {body:?}: {faults:?}"
        );
    }
    // The shared form of a per-agent key, and a misspelled key, fail the
    // schema itself.
    for body in [
        "[agent-config]\nfallback-models = [\"a\"]\n",
        "[agent-config]\nsecondary-model = \"a\"\n",
        "[agent-config.agent-sandbox]\nnetwork = \"partly\"\n",
    ] {
        let layers = Layers::new(body, "");
        let resolved = load_all(&layers.paths, None);
        let refused = match resolved {
            Ok(resolved) => !resolved.layer_errors.is_empty(),
            Err(_) => true,
        };
        assert!(refused, "{body:?} is refused by the schema");
    }
}

/// The new security-critical keys are in the closed set, classified by
/// their dotted paths, and a repository layer's values are gated: `shell`,
/// `tool-environment`, each additional directory and each language server
/// need consent; `dangerous-command-guard = false` and a looser sandbox field
/// need consent while their stricter values apply.
#[test]
fn sac_m11_security_critical_keys_are_gated() {
    let mut log = TestLog::new("sac_m11_security_critical_keys_are_gated");
    for (path, key) in [
        (
            "agent-config.agent-sandbox",
            SecurityCriticalKey::AgentConfigAgentSandbox,
        ),
        (
            "agent-config.agent-sandbox.network",
            SecurityCriticalKey::AgentConfigAgentSandbox,
        ),
        (
            "agent-config.lsp.servers.gopls",
            SecurityCriticalKey::AgentConfigLspServers,
        ),
        (
            "agent-config.lsp.servers.gopls.command",
            SecurityCriticalKey::AgentConfigLspServers,
        ),
        ("agent-config.shell", SecurityCriticalKey::AgentConfigShell),
        (
            "agent-config.tool-environment",
            SecurityCriticalKey::AgentConfigToolEnvironment,
        ),
        (
            "agent-config.tool-environment.exclude",
            SecurityCriticalKey::AgentConfigToolEnvironment,
        ),
        (
            "agent-config.additional-directories",
            SecurityCriticalKey::AgentConfigAdditionalDirectories,
        ),
        (
            "agent-config.dangerous-command-guard",
            SecurityCriticalKey::AgentConfigDangerousCommandGuard,
        ),
    ] {
        assert_eq!(
            classify_key(path),
            KeyClass::SecurityCritical(key),
            "{path}"
        );
    }
    assert_eq!(
        classify_key("agent-config.lsp.enabled"),
        KeyClass::OrdinaryPreference
    );
    assert_eq!(
        classify_key("agent-config.shell-timeout-secs"),
        KeyClass::OrdinaryPreference
    );

    let repo = r#"
[agent-config]
shell = "/bin/zsh"
additional-directories = ["/opt/a"]
dangerous-command-guard = false

[agent-config.tool-environment]
inherit = "all"

[agent-config.lsp.servers.gopls]
command = ["gopls"]
languages = { ".go" = "go" }

[agent-config.agent-sandbox]
denied-domains = ["tracker.example"]
network = "on"
"#;
    let layers = Layers::new("[agent-config.agent-sandbox]\nnetwork = \"off\"\n", repo);
    let resolved = layers.load();
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("security", &config.security);
    let withheld: Vec<&str> = config.withheld().map(|value| value.item.as_str()).collect();
    for key in [
        "agent-config.shell",
        "agent-config.additional-directories",
        "agent-config.dangerous-command-guard",
        "agent-config.tool-environment",
        "agent-config.lsp.servers.gopls",
        "agent-config.agent-sandbox.network",
    ] {
        assert!(withheld.contains(&key), "{key} withheld: {withheld:?}");
    }
    assert_eq!(
        config.agent_sandbox.denied_domains.len(),
        1,
        "a denied domain narrows"
    );
    assert_eq!(
        config.agent_sandbox.network.as_ref().map(|v| v.value),
        Some(SandboxNetwork::Off)
    );
    // Consent to every withheld value admits them.
    let consent: HashSet<ConsentQuery> = config.consent_candidates.iter().cloned().collect();
    let consented = resolved.agent_config(SessionPolicy::UNRESTRICTED, &consent);
    assert!(
        consented.withheld().next().is_none(),
        "{:?}",
        consented.security
    );
    assert!(
        consented
            .security
            .iter()
            .filter(|value| value.item == "agent-config.shell")
            .all(|value| value.state == SecurityState::Consented)
    );
    // Under a third-party grant, consent cannot admit them.
    let granted = resolved.agent_config(SessionPolicy::THIRD_PARTY, &consent);
    assert!(
        granted.withheld().any(|value| value.item == "agent-config.shell"
            && matches!(value.state, SecurityState::RefusedByGrant { .. }))
    );
}
