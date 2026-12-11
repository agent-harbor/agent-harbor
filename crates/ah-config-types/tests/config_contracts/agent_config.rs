// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::agent_config`, the `[agent-config]`
//! section of Shared Agent Configuration (`specs/Shared-Agent-Configuration/`):
//! the template grammar of `Commands.md` § Template language, the validation
//! of the agent table (`Agent-Specific.md` § The agent table and § Per-agent
//! keys, Goose), the per-agent forms of `README.md` § Per-agent forms and
//! precedence, and the emptiness of the per-layer `lsp` table (`LSP.md`
//! § Keys; `schema.rs`: a layer writes only what it changes).
//!
//! Layers are TOML documents, converted to JSON as the configuration loader
//! hands them to the validator (`validate::layer_faults`) and the resolver
//! (`resolve_agent_config`).

use ah_config_types::agent_config::validate::{TemplateFeatures, analyse_template, layer_faults};
use ah_config_types::agent_config::{AgentConfigSection, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;

/// A layer's document as the configuration loader hands it on: the TOML
/// file, converted to JSON.
fn document(toml_text: &str) -> serde_json::Value {
    let value: toml::Value = toml::from_str(toml_text).expect("the layer is valid TOML");
    serde_json::to_value(value).expect("a TOML document converts to JSON")
}

/// The configuration layer of scope `tag` at trust `tier` whose file holds
/// `toml_text`.
fn layer(tag: &str, tier: ConfigScopeTier, toml_text: &str) -> ConfigLayerView {
    ConfigLayerView {
        scope: ScopeRef::new(tag, tier),
        origin: Some(format!("{tag}.toml")),
        document: document(toml_text),
    }
}

/// Inside `!{…}` a `$` that is not one of the placeholders is the shell's and
/// passes through unchanged, so `$0` and `$10`, which the template's own text
/// refuses, are the shell's positional parameters inside a shell block
/// (`Commands.md` § Template language: "inside `!{…}`, `$ARGUMENTS`,
/// `$1`…`$9`, `$<name>` and `$$` are still placeholders, while any other `$`
/// is the shell's and passes through unchanged"). The template is valid, its
/// feature set is `shell` alone, and the block's command is kept verbatim.
#[test]
fn shell_parameters_beyond_the_placeholders_pass_through_a_shell_block() {
    let mut log =
        crate::TestLog::new("shell_parameters_beyond_the_placeholders_pass_through_a_shell_block");
    // The parameter opens a block, sits inside one, and is `$0`.
    for (template, command) in [
        ("!{$10}", "$10"),
        (
            "Tenth field: !{awk '{print $10}' data.txt}",
            "awk '{print $10}' data.txt",
        ),
        ("Invoked as: !{echo $0}", "echo $0"),
    ] {
        let analysis = analyse_template(template, &[]).expect("valid template");
        log.record(template, &analysis);
        assert_eq!(
            analysis.features,
            TemplateFeatures {
                shell: true,
                ..TemplateFeatures::default()
            },
            "{template}: the feature set is `shell` alone"
        );
        assert_eq!(
            analysis.max_position, 0,
            "{template}: no positional argument is read"
        );
        assert_eq!(
            analysis.shell_commands,
            [command],
            "{template}: the block's command is kept verbatim"
        );
    }
}

/// When a layer's agent table does not load because one agent's table holds
/// another agent's key (an error naming both, `Agent-Specific.md` § The
/// agent table), every other agent's table is still checked key by key
/// against that agent's own table (`agents::fits_agent_table`: "a value of
/// the wrong type or outside a key's values is reported at its own dotted
/// key"): Amp's valid keys are not reported, its mistyped value is.
#[test]
fn a_misplaced_key_leaves_another_agents_valid_keys_unreported() {
    let mut log =
        crate::TestLog::new("a_misplaced_key_leaves_another_agents_valid_keys_unreported");
    let body = r#"
[agent-config.agents.claude]
model-verbosity = "low"

[agent-config.agents.amp]
model = "gpt-5"
web-search = false
max-turns = "many"
"#;
    let mut faults = layer_faults(&document(body));
    faults.sort();
    log.record("faults", &faults);
    let keys: Vec<_> = faults.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "agent-config.agents.amp.max-turns",
            "agent-config.agents.claude.model-verbosity",
        ],
        "only the misplaced key and Amp's mistyped value fail the layer"
    );
    let misplaced = &faults[1].1;
    assert!(
        misplaced.contains("codex") && misplaced.contains("claude"),
        "the misplaced key's error names both agents: {misplaced}"
    );
}

/// `agents.goose.recipe-repo` is `owner/repo` (`Agent-Specific.md`
/// § Per-agent keys, Goose): a value without an owner or without a
/// repository name fails the layer at its own dotted key, while
/// `owner/repo` loads.
#[test]
fn goose_recipe_repo_needs_an_owner_and_a_repository() {
    let mut log = crate::TestLog::new("goose_recipe_repo_needs_an_owner_and_a_repository");
    let key = "agent-config.agents.goose.recipe-repo";
    for (repo, refused) in [
        ("acme/recipes", false),
        ("/recipes", true),
        ("acme/", true),
        ("acme", true),
        ("acme/recipes/more", true),
    ] {
        let body = format!("[agent-config.agents.goose]\nrecipe-repo = \"{repo}\"\n");
        let faults = layer_faults(&document(&body));
        log.record(repo, &faults);
        let keys: Vec<_> = faults.iter().map(|(fault, _)| fault.as_str()).collect();
        if refused {
            assert_eq!(keys, [key], "`recipe-repo = {repo:?}` fails the layer");
        } else {
            assert!(keys.is_empty(), "`recipe-repo = {repo:?}` loads: {keys:?}");
        }
    }
}

/// A per-agent form set in a lower layer beats the shared key set in a
/// higher one, for its agent only (`README.md` § Per-agent forms and
/// precedence, step 2: "a user-level `agents.codex.web-search = false` beats
/// a repository's `web-search = true` for Codex, and the repository value
/// still reaches every other agent"). Codex's projection records the form
/// that supplied the value and the shared value it shadows ("The launch
/// report names the form that supplied each delivered value").
#[test]
fn a_per_agent_form_beats_a_higher_shared_value_for_its_agent_only() {
    let mut log =
        crate::TestLog::new("a_per_agent_form_beats_a_higher_shared_value_for_its_agent_only");
    let layers = [
        layer(
            "user",
            ConfigScopeTier::Configured,
            "[agent-config.agents.codex]\nweb-search = false\n",
        ),
        layer(
            "repo",
            ConfigScopeTier::Untrusted,
            "[agent-config]\nweb-search = true\n",
        ),
    ];
    let config = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &NoConsent);
    log.record("faults", &config.faults);
    assert!(
        config.faults.is_empty(),
        "both layers load: {:?}",
        config.faults
    );

    let delivered: Vec<_> = ["codex", "claude"]
        .into_iter()
        .map(|agent| {
            let web_search = config.for_agent(agent).web_search;
            (
                agent,
                web_search.map(|value| (value.value, value.layer.scope.tag)),
            )
        })
        .collect();
    log.record("web-search as each agent receives it", &delivered);
    assert_eq!(
        delivered,
        [
            ("codex", Some((false, "user".to_string()))),
            ("claude", Some((true, "repo".to_string()))),
        ],
        "Codex gets its user-level form; every other agent the repository's shared value"
    );

    let codex = config.for_agent("codex");
    let notes: Vec<_> = codex
        .forms_applied
        .iter()
        .map(|note| {
            (
                note.key.as_str(),
                note.per_agent_key.as_str(),
                note.layer.scope.tag.as_str(),
                note.shadowed
                    .as_ref()
                    .map(|(value, layer)| (value.as_str(), layer.scope.tag.as_str())),
            )
        })
        .collect();
    log.record("forms applied for codex", &notes);
    assert_eq!(
        notes,
        [(
            "agent-config.web-search",
            "agent-config.agents.codex.web-search",
            "user",
            Some(("true", "repo")),
        )],
        "the form that supplied Codex's value, and the shared value it shadows"
    );
}

/// An `[agent-config.lsp]` table is empty only when it sets nothing
/// (`LspEntry::is_empty`: "Whether the table sets nothing"; `LSP.md` § Keys:
/// `enabled` and `servers.<name>`), and a section whose layer sets no `lsp`
/// is written back without one (`schema.rs`: every field is optional,
/// "because a layer writes only what it changes").
#[test]
fn an_lsp_table_is_empty_only_when_it_sets_nothing() {
    let mut log = crate::TestLog::new("an_lsp_table_is_empty_only_when_it_sets_nothing");
    for (body, empty) in [
        ("telemetry = false\n", true),
        ("telemetry = false\n[lsp]\n", true),
        ("telemetry = false\n[lsp]\nenabled = false\n", false),
        (
            "telemetry = false\n[lsp.servers.gopls]\ncommand = [\"gopls\"]\n\
             languages = { \".go\" = \"go\" }\n",
            false,
        ),
    ] {
        let section: AgentConfigSection = toml::from_str(body).expect("the section parses");
        log.record(body, &section.lsp);
        assert_eq!(
            section.lsp.is_empty(),
            empty,
            "{body:?}: the `lsp` table sets nothing"
        );
    }
    let section: AgentConfigSection =
        toml::from_str("telemetry = false\n").expect("the section parses");
    let written = serde_json::to_value(section).expect("the section serializes");
    log.record("written back", &written);
    assert_eq!(
        written,
        serde_json::json!({ "telemetry": false }),
        "a section that sets no `lsp` is written back without one"
    );
}
