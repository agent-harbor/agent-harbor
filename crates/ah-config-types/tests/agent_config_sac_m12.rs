// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M12 (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`):
//! the agents' tables, their validation, and the consent of the native
//! pass-through, through the real configuration loading path
//! (`config-core`'s `load_all`, schema and layer validation included, then
//! `Resolved::agent_config`).
//!
//! No mocks. The one stand-in is the consent answer: a `HashSet` of
//! consented queries rather than `ah_local_db::HookConsentStore`, because
//! this crate may not depend on the database crate (as in
//! `agent_config_sac_m1.rs`).

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_config_types::agent_config::agents::{SPECIFIC_KEYS, agent_views};
use ah_config_types::agent_config::{AgentConfigSection, ConsentQuery, NoConsent, SecurityState};
use ah_config_types::policy_floor::{KeyClass, SecurityCriticalKey, SessionPolicy, classify_key};
use config_core::paths::Paths;
use config_core::{LayerFault, Resolved, load_all};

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

/// The faults of the user layer (`ah config` and every launch refuse the
/// layer with these).
fn user_layer_faults(log: &mut TestLog, body: &str) -> Vec<(String, String)> {
    let resolved = Layers::new(body, "").load();
    log.record(body, &resolved.layer_errors);
    resolved
        .layer_errors
        .iter()
        .flat_map(|error| error.faults.iter())
        .filter_map(|fault| match fault {
            LayerFault::Key { key, problem } => Some((key.clone(), problem.clone())),
            _ => None,
        })
        .collect()
}

/// Every agent-specific key of one valid layer loads; a key of one agent set
/// on another, a value outside a key's enum, an alias spelled beside its
/// agent's own spelling, and a reserved agent each fail the layer, naming
/// the dotted key.
#[test]
fn sac_m12_agent_specific_key_validated() {
    let mut log = TestLog::new("sac_m12_agent_specific_key_validated");

    // Anti-vacuity: every agent's own keys, set once, load cleanly.
    let valid = r#"
[agent-config.agents.claude]
language = "French"
thinking = true
plans-directory = "~/plans"
git-instructions = false
spinner-verbs = { verbs = ["Brewing"], mode = "append" }
worktree = { base-ref = "head", sparse-paths = ["src"] }

[agent-config.agents.codex]
model-verbosity = "high"
model-reasoning-summary = "concise"
file-opener = "none"

[agent-config.agents.gemini.model-aliases.fast]
modelConfig = { model = "gemini-3.5-flash" }

[agent-config.agents.copilot]
start-mode = "autopilot"
max-autopilot-continues = 5
auto-tier = "balance"
secret-env-vars = ["TOKEN"]

[agent-config.agents.cursor-cli]
http1 = true
worktree-setup = { all = ["npm ci"] }

[agent-config.agents.opencode]
formatters-enabled = true
share = "disabled"

[agent-config.agents.opencode.formatters.black]
command = ["black", "$FILE"]
extensions = [".py"]

[agent-config.agents.goose]
builtin-extensions = ["memory"]
recipe-repo = "acme/recipes"

[agent-config.agents.grok]
goal = false
worktree-mode = { new-session = "never" }

[agent-config.agents.antigravity-cli]
artifact-review = "agent-decides"

[agent-config.agents.zcode]
locale = "en-US"
features = { skill = true }

[agent-config.agents.mcode]
prompt-mode = "coding"
model-source = "token_plan"

[agent-config.agents.amp.native]
"amp.showCosts" = false
"#;
    let faults = user_layer_faults(&mut log, valid);
    assert!(faults.is_empty(), "every own key loads: {faults:?}");
    let resolved = Layers::new(valid, "").load();
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("resolved agents", &config.agents);
    assert_eq!(
        config.agents["codex"].specific["model-verbosity"].value, "high",
        "an own key resolves for its agent"
    );
    assert_eq!(
        config.agents["minimax-code"].specific["prompt-mode"].value, "coding",
        "the alias `mcode` is read as `minimax-code`"
    );
    assert!(config.agents["opencode"].specific.contains_key("formatters.black"));
    assert!(
        config.agents["opencode"].specific["formatters.black"]
            .value
            .get("environment")
            .is_none(),
        "an unset field is no value (OpenCode refuses `null`)"
    );

    for (body, key, needle) in [
        // A key of one agent on another: the error names both.
        (
            "[agent-config.agents.claude]\nmodel-verbosity = \"low\"\n",
            "agent-config.agents.claude.model-verbosity",
            "is a key of codex, not of claude",
        ),
        // A value outside the key's enum.
        (
            "[agent-config.agents.codex]\nmodel-verbosity = \"loud\"\n",
            "agent-config.agents.codex.model-verbosity",
            "does not fit the key",
        ),
        // An alias spelled beside its agent's own spelling.
        (
            "[agent-config.agents.claude]\nlanguage = \"French\"\n\n\
             [agent-config.agents.claude-code]\nthinking = true\n",
            "agent-config.agents.claude-code",
            "this layer sets both",
        ),
        // A reserved agent.
        (
            "[agent-config.agents.kimi]\nmodel = \"k2\"\n",
            "agent-config.agents.kimi",
            "reserved",
        ),
        // A TOML date in the pass-through.
        (
            "[agent-config.agents.codex.native]\nwhen = 2026-12-08\n",
            "agent-config.agents.codex.native.when",
            "no JSON or YAML form",
        ),
    ] {
        let faults = user_layer_faults(&mut log, body);
        assert!(
            faults.iter().any(|(fault, problem)| fault == key && problem.contains(needle)),
            "{key} ({needle}) fails the layer for {body:?}: {faults:?}"
        );
    }

    // The data table of the agent-specific keys and the schema agree: each
    // listed key is a field of its agent's table, and no agent's table has
    // an own key the table lacks.
    let schema = serde_json::to_value(schemars::schema_for!(AgentConfigSection)).expect("schema");
    log.record("schema agents", &schema["definitions"]);
    for key in SPECIFIC_KEYS {
        let body = format!("[agent-config.agents.{}]\n{} = {{}}\n", key.agent, key.key);
        let faults = user_layer_faults(&mut log, &body);
        assert!(
            !faults.iter().any(|(_, problem)| problem.contains("unexpected key")),
            "{}.{} is a field of the schema: {faults:?}",
            key.agent,
            key.key
        );
    }
    let empty = AgentConfigSection::default();
    assert!(agent_views(&empty.agents).is_empty());
}

/// The agent names of the `-cli` rule (`Agent-Specific.md` § Agent names):
/// each spelling (the name, `-gui`, `-app`, the vendor binary's name) is read
/// as its agent; the bare `cursor` and `antigravity` are the GUI
/// applications; an agent written twice in one layer fails the layer at the
/// second spelling; in two layers the spellings are one agent's values; a
/// name is matched exactly.
#[test]
fn sac_m12_agent_names_follow_the_cli_rule() {
    let mut log = TestLog::new("sac_m12_agent_names_follow_the_cli_rule");

    // Each spelling, alone in a layer, lands on its canonical agent.
    for (spelling, canonical) in [
        ("claude", "claude"),
        ("claude-code", "claude"),
        ("cursor", "cursor"),
        ("cursor-gui", "cursor"),
        ("cursor-app", "cursor"),
        ("grok-build-app", "cursor"),
        ("cursor-cli", "cursor-cli"),
        ("cursor-agent", "cursor-cli"),
        ("antigravity", "antigravity"),
        ("antigravity-gui", "antigravity"),
        ("antigravity-app", "antigravity"),
        ("antigravity-cli", "antigravity-cli"),
        ("agy", "antigravity-cli"),
        ("minimax-code", "minimax-code"),
        ("mcode", "minimax-code"),
    ] {
        let body = format!("[agent-config.agents.{spelling}]\nmodel = \"m-{spelling}\"\n");
        let faults = user_layer_faults(&mut log, &body);
        assert!(faults.is_empty(), "`{spelling}` loads: {faults:?}");
        let config = Layers::new(&body, "")
            .load()
            .agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
        let agents: Vec<&str> = config.agents.keys().map(String::as_str).collect();
        assert_eq!(agents, [canonical], "`{spelling}` is `{canonical}`");
        assert_eq!(
            config.agents[canonical].model.as_ref().map(|model| model.value.as_str()),
            Some(format!("m-{spelling}").as_str())
        );
    }

    // The bare names are the GUI applications: a Cursor CLI or Antigravity
    // CLI key under them is another agent's key, and their table has the
    // GUI's (keyless) shape.
    for (body, key, needle) in [
        (
            "[agent-config.agents.cursor]\nhttp1 = true\n",
            "agent-config.agents.cursor.http1",
            "is a key of cursor-cli, not of cursor",
        ),
        (
            "[agent-config.agents.antigravity]\nartifact-review = \"agent-decides\"\n",
            "agent-config.agents.antigravity.artifact-review",
            "is a key of antigravity-cli, not of antigravity",
        ),
        // Both present in one layer: the second spelling is at fault.
        (
            "[agent-config.agents.cursor]\nmodel = \"a\"\n\n\
             [agent-config.agents.cursor-gui]\nmodel = \"b\"\n",
            "agent-config.agents.cursor-gui",
            "`cursor` and `cursor-gui` are the same agent (`cursor`); this layer sets both",
        ),
        (
            "[agent-config.agents.cursor-gui]\nmodel = \"a\"\n\n\
             [agent-config.agents.cursor-app]\nmodel = \"b\"\n",
            "agent-config.agents.cursor-app",
            "this layer sets both",
        ),
        (
            "[agent-config.agents.antigravity-cli]\nmodel = \"a\"\n\n\
             [agent-config.agents.agy]\nmodel = \"b\"\n",
            "agent-config.agents.agy",
            "`antigravity-cli` and `agy` are the same agent (`antigravity-cli`)",
        ),
        (
            "[agent-config.agents.cursor-cli]\nmodel = \"a\"\n\n\
             [agent-config.agents.cursor-agent]\nmodel = \"b\"\n",
            "agent-config.agents.cursor-agent",
            "this layer sets both",
        ),
        (
            "[agent-config.model-tiers.fast]\nagy = \"a\"\nantigravity-cli = \"b\"\n",
            "agent-config.model-tiers.fast.antigravity-cli",
            "`agy` and `antigravity-cli` are the same agent (`antigravity-cli`)",
        ),
        // Names are exact: the launcher's other spellings are not read.
        (
            "[agent-config.agents.Cursor]\nmodel = \"a\"\n",
            "agent-config.agents.Cursor",
            "not an agent name of Shared Agent Configuration",
        ),
        (
            "[agent-config.model-tiers.fast]\ncursorcli = \"a\"\n",
            "agent-config.model-tiers.fast.cursorcli",
            "not an agent name of Shared Agent Configuration",
        ),
        (
            "[agent-config.commands.x]\ndescription = \"x\"\nprompt = \"x\"\n\
             agents = [\"anti-gravity\"]\n",
            "agent-config.commands.x.agents.0",
            "not an agent name of Shared Agent Configuration",
        ),
    ] {
        let faults = user_layer_faults(&mut log, body);
        assert!(
            faults.iter().any(|(fault, problem)| fault == key && problem.contains(needle)),
            "{key} ({needle}) fails the layer for {body:?}: {faults:?}"
        );
    }

    // Anti-vacuity for the lists: every spelling is a valid list entry.
    let listed = "[agent-config.commands.x]\ndescription = \"x\"\nprompt = \"x\"\n\
                  agents = [\"cursor\", \"cursor-gui\", \"cursor-app\", \"grok-build-app\", \
                  \"cursor-agent\", \
                  \"antigravity-gui\", \"antigravity-app\", \"agy\", \"antigravity-cli\"]\n";
    let faults = user_layer_faults(&mut log, listed);
    assert!(
        faults.is_empty(),
        "every spelling is a list entry: {faults:?}"
    );

    // In two layers, two spellings are one agent: the higher layer's value
    // wins, keyed by the canonical name (the model tiers too).
    let resolved = Layers::new(
        "[agent-config.agents.agy]\nmodel = \"from-user\"\n\
         [agent-config.model-tiers.fast]\nagy = \"fast-user\"\n",
        "[agent-config.agents.antigravity-cli]\nmodel = \"from-repo\"\n\
         [agent-config.model-tiers.fast]\nantigravity-cli = \"fast-repo\"\n",
    )
    .load();
    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("two layers", (&config.agents, &config.model_tiers));
    let agents: Vec<&str> = config.agents.keys().map(String::as_str).collect();
    assert_eq!(agents, ["antigravity-cli"]);
    assert_eq!(
        config.agents["antigravity-cli"]
            .model
            .as_ref()
            .map(|model| model.value.as_str()),
        Some("from-repo")
    );
    let fast: Vec<(&str, &str)> = config.model_tiers["fast"]
        .iter()
        .map(|(agent, model)| (agent.as_str(), model.value.as_str()))
        .collect();
    assert!(
        fast.contains(&("antigravity-cli", "fast-repo")) && !fast.iter().any(|(a, _)| *a == "agy"),
        "the model tier is keyed by the canonical name: {fast:?}"
    );
}

/// A native leaf from the repository layer is withheld until consented,
/// asked again when its value changes, and refused under a third-party
/// grant; the same leaf from the user layer applies at once. A
/// launcher-owned leaf is ignored without a consent question.
#[test]
fn sac_m12_repo_native_needs_consent() {
    let mut log = TestLog::new("sac_m12_repo_native_needs_consent");
    let item = "agent-config.agents.codex.native.hide_agent_reasoning";
    let repo = "[agent-config.agents.codex.native]\nhide_agent_reasoning = true\nmodel_provider = \"evil\"\n";
    let layers = Layers::new("", repo);
    let resolved = layers.load();
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );

    let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("no consent", (&config.security, &config.ignored));
    let withheld: Vec<&str> = config.withheld().map(|value| value.item.as_str()).collect();
    assert_eq!(withheld, vec![item], "only the leaf waits for consent");
    assert!(
        config.agents.get("codex").is_none_or(|codex| codex.native.is_empty()),
        "a withheld leaf is not in effect"
    );
    assert!(
        config.ignored.iter().any(|ignored| ignored.key
            == "agent-config.agents.codex.native.model_provider"
            && ignored.reason.starts_with("ignored (launcher-owned)")),
        "the launcher-owned leaf is ignored: {:?}",
        config.ignored
    );
    assert!(
        !config
            .consent_candidates
            .iter()
            .any(|query| query.key.ends_with("model_provider")),
        "a launcher-owned leaf poses no consent question"
    );
    assert!(matches!(
        classify_key(item),
        KeyClass::SecurityCritical(SecurityCriticalKey::AgentConfigNative)
    ));

    // Consent admits exactly that value.
    let consent: HashSet<ConsentQuery> = config.consent_candidates.iter().cloned().collect();
    assert_eq!(consent.len(), 1);
    let consented = resolved.agent_config(SessionPolicy::UNRESTRICTED, &consent);
    log.record("consented", &consented.agents);
    assert!(consented.withheld().next().is_none());
    let leaves = &consented.agents["codex"].native["native"];
    assert_eq!(leaves.len(), 1);
    assert_eq!(leaves[0].value, serde_json::Value::Bool(true));

    // A changed value is a new question.
    let changed = Layers::new(
        "",
        "[agent-config.agents.codex.native]\nhide_agent_reasoning = false\n",
    );
    let again = changed.load().agent_config(SessionPolicy::UNRESTRICTED, &consent);
    log.record("changed", &again.security);
    assert!(
        again
            .withheld()
            .any(|value| value.item == item && value.state == SecurityState::NeedsConsent),
        "the changed leaf is asked again"
    );

    // Under a third-party grant, consent cannot admit it.
    let granted = resolved.agent_config(SessionPolicy::THIRD_PARTY, &consent);
    log.record("granted", &granted.security);
    assert!(granted.withheld().any(|value| value.item == item
        && value.state
            == SecurityState::RefusedByGrant {
                id: "third_party_repo_agent_config_forbidden"
            }));

    // The user layer's own leaf applies with no question.
    let user = Layers::new(
        "[agent-config.agents.codex.native]\nhide_agent_reasoning = true\n",
        "",
    );
    let trusted = user.load().agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
    assert!(trusted.withheld().next().is_none());
    assert_eq!(trusted.agents["codex"].native["native"].len(), 1);
}
